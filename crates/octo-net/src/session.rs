//! Per-peer Noise `IK` sessions (`Noise_IK_25519_ChaChaPoly_BLAKE2s`) carried in relay payloads.
//!
//! Frame: `[version=1][kind][noise bytes]`, kind 1 = handshake msg1, 2 = msg2, 3 = transport.
//! The IK prologue is `"octo-ik-v1" || network_id`, so sessions never cross networks.
//! msg1 carries a big-endian u64 millisecond timestamp that must strictly increase per peer
//! (WireGuard-style) so a replayed msg1 cannot replace a live session; the last timestamp per
//! peer can be persisted (`with_store`) so this survives restarts.
//! Data frames use a stateless transport: `[1][3][nonce u64 BE][ciphertext]`, with a sender-side
//! strictly increasing counter and a 2048-bit sliding replay window on receive, so dropped or
//! reordered frames never desynchronise the session.
use crate::error::{NetError, Result};
use crate::identity::{NodeId, NodeKey};
use crate::membership::Membership;
use snow::{Builder, HandshakeState, StatelessTransportState};
use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const IK_PARAMS: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
pub const WIRE_VERSION: u8 = 1;
const K_HS1: u8 = 1;
const K_HS2: u8 = 2;
const K_DATA: u8 = 3;
/// Largest plaintext per `encrypt` call; keeps the frame under the relay payload cap.
pub const MAX_PLAINTEXT: usize = 65_000;
use crate::NOISE_MAX;
/// An unanswered outgoing handshake older than this is treated as absent, so a lost msg1
/// cannot wedge the simultaneous-connect tie-break. Until then a retry (`dial`) resends the
/// same msg1, so an answer that is merely slow (a round trip up to this long) still matches.
const INIT_TTL: Duration = Duration::from_secs(10);
/// Age past which the smaller id, holding an unanswered outgoing handshake, answers the peer's
/// msg1 by sending its own pending msg1 again: ours may have been lost (the relay refuses a
/// frame for a peer that is not on it yet), and the peer is evidently reachable now. Only an
/// efficiency knob: the tie-break itself holds for the whole `INIT_TTL`, so a slow relay never
/// makes both sides answer.
const CROSS_WINDOW: Duration = Duration::from_secs(2);

/// Consecutive AEAD failures from an established peer before we re-handshake.
pub const MAX_AEAD_FAILURES: u32 = 16;
const WINDOW_BITS: u64 = 2048;
const WINDOW_WORDS: usize = (WINDOW_BITS / 64) as usize;

/// WireGuard-style sliding replay window.
struct ReplayWindow {
    started: bool,
    top: u64,
    bits: [u64; WINDOW_WORDS],
}

impl ReplayWindow {
    fn new() -> Self {
        Self {
            started: false,
            top: 0,
            bits: [0; WINDOW_WORDS],
        }
    }

    fn slot(n: u64) -> (usize, u64) {
        let i = n % WINDOW_BITS;
        ((i / 64) as usize, 1u64 << (i % 64))
    }

    fn check(&self, n: u64) -> bool {
        if !self.started || n > self.top {
            return true;
        }
        if self.top - n >= WINDOW_BITS {
            return false;
        }
        let (w, m) = Self::slot(n);
        self.bits[w] & m == 0
    }

    /// Marks `n` as seen; call only after authentication succeeded.
    fn mark(&mut self, n: u64) {
        if !self.started {
            self.started = true;
            self.top = n;
            self.bits = [0; WINDOW_WORDS];
        } else if n > self.top {
            let gap = n - self.top;
            if gap >= WINDOW_BITS {
                self.bits = [0; WINDOW_WORDS];
            } else {
                for k in 1..=gap {
                    let (w, m) = Self::slot(self.top + k);
                    self.bits[w] &= !m;
                }
            }
            self.top = n;
        }
        let (w, m) = Self::slot(n);
        self.bits[w] |= m;
    }
}

struct Ready {
    t: StatelessTransportState,
    send: u64,
    recv: ReplayWindow,
    failures: u32,
    /// A frame was skipped (lost on the way) since the last `take_gap`.
    gap: bool,
}

/// An outgoing handshake waiting for its msg2.
struct Init {
    hs: HandshakeState,
    at: Instant,
    /// The msg1 frame, resent as is by `dial` while the handshake is pending.
    msg1: Vec<u8>,
    /// The peer's static key it was made for: a changed key needs a fresh handshake.
    remote: Vec<u8>,
}

enum Slot {
    Init(Box<Init>),
    Ready(Box<Ready>),
}

fn ready(hs: HandshakeState) -> Result<Slot> {
    Ok(Slot::Ready(Box::new(Ready {
        t: hs.into_stateless_transport_mode()?,
        send: 0,
        recv: ReplayWindow::new(),
        failures: 0,
        gap: false,
    })))
}

#[derive(Debug)]
pub enum Handled {
    /// We were the responder: send this frame back; the session is established.
    Reply(Vec<u8>),
    /// We were the initiator and the session is now established.
    Established,
    Data(Vec<u8>),
    /// Simultaneous connect: we are the initiator by tie-break; the incoming msg1 was ignored.
    Ignored,
    /// Too many consecutive AEAD failures: the session was reset; send this msg1 to re-handshake.
    Rehandshake(Vec<u8>),
    /// Simultaneous connect: we keep the initiator role, but our earlier msg1 may have been
    /// lost; send this copy of it again (the pending handshake is kept).
    Redial(Vec<u8>),
}

pub struct Sessions {
    key: NodeKey,
    slots: HashMap<NodeId, Slot>,
    last_ts_in: HashMap<NodeId, u64>,
    last_ts_out: u64,
    store: Option<PathBuf>,
    init_ttl: Duration,
}

fn prologue(m: &Membership) -> Vec<u8> {
    [b"octo-ik-v1".as_slice(), &m.network_id()].concat()
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut f = Vec::with_capacity(body.len() + 2);
    f.push(WIRE_VERSION);
    f.push(kind);
    f.extend_from_slice(body);
    f
}

impl Sessions {
    pub fn new(key: NodeKey) -> Self {
        Self {
            key,
            slots: HashMap::new(),
            last_ts_in: HashMap::new(),
            last_ts_out: 0,
            store: None,
            init_ttl: INIT_TTL,
        }
    }

    /// Overrides how long an unanswered outgoing handshake counts as pending.
    pub fn set_init_ttl(&mut self, ttl: Duration) {
        self.init_ttl = ttl;
    }

    /// The pending outgoing handshake to `peer`, if it is younger than the init TTL.
    fn pending(&self, peer: &NodeId) -> Option<&Init> {
        match self.slots.get(peer) {
            Some(Slot::Init(i)) if i.at.elapsed() < self.init_ttl => Some(i),
            _ => None,
        }
    }

    fn init_pending(&self, peer: &NodeId) -> bool {
        self.pending(peer).is_some()
    }

    /// A pending outgoing handshake recent enough that its msg1 is likely still on the way.
    fn init_recent(&self, peer: &NodeId) -> bool {
        let window = self.init_ttl.min(CROSS_WINDOW);
        self.pending(peer).is_some_and(|i| i.at.elapsed() < window)
    }

    /// Records the authenticated msg1 timestamp of `from` (persisted first: on a failed write
    /// the previous value stays).
    fn note_ts(&mut self, from: NodeId, ts: u64) -> Result<()> {
        let prev = self.last_ts_in.insert(from, ts);
        if let Err(e) = self.persist() {
            match prev {
                Some(p) => self.last_ts_in.insert(from, p),
                None => self.last_ts_in.remove(&from),
            };
            return Err(e);
        }
        Ok(())
    }

    /// Like `new`, but persists the per-peer msg1 timestamps in `path` (JSON, 0600) so a
    /// replayed msg1 is rejected after a restart.
    pub fn with_store(key: NodeKey, path: &std::path::Path) -> Result<Self> {
        let mut s = Self::new(key);
        match std::fs::read(path) {
            Ok(b) => {
                let m: HashMap<String, u64> = serde_json::from_slice(&b)?;
                for (k, v) in m {
                    s.last_ts_in.insert(NodeId::parse(&k)?, v);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        s.store = Some(path.to_owned());
        Ok(s)
    }

    fn persist(&self) -> Result<()> {
        let Some(path) = &self.store else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let m: HashMap<String, u64> = self
            .last_ts_in
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect();
        let json = serde_json::to_vec(&m)?;
        let tmp = path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut f = crate::identity::create_private(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    pub fn is_established(&self, peer: &NodeId) -> bool {
        matches!(self.slots.get(peer), Some(Slot::Ready(_)))
    }

    /// Forget the session (e.g. after a decrypt error).
    pub fn reset(&mut self, peer: &NodeId) {
        self.slots.remove(peer);
    }

    /// Drops everything kept about `peer` (session and replay timestamp), e.g. when it was
    /// removed from the network.
    pub fn forget(&mut self, peer: &NodeId) -> Result<()> {
        self.slots.remove(peer);
        if self.last_ts_in.remove(peer).is_some() {
            self.persist()?;
        }
        Ok(())
    }

    /// Dials a member: while a handshake to it is pending (younger than the init TTL, made for
    /// its current key) returns that msg1 again, otherwise starts a fresh one (`connect`).
    /// Retries go through here: a fresh msg1 would drop the pending ephemeral, and the answer
    /// to the earlier msg1, if it is only slow, could then never complete the session.
    pub fn dial(&mut self, m: &Membership, peer: NodeId) -> Result<Vec<u8>> {
        let key = m.session_key(&peer).ok_or(NetError::NotMember)?;
        if let Some(i) = self.pending(&peer)
            && i.remote == key.as_slice()
        {
            return Ok(i.msg1.clone());
        }
        self.connect(m, peer)
    }

    /// Starts a fresh handshake to a member (or a removed member, to tell it), replacing any
    /// pending one; returns the frame. For new keys (a failed session); retries use `dial`.
    pub fn connect(&mut self, m: &Membership, peer: NodeId) -> Result<Vec<u8>> {
        let pubkey = m.session_key(&peer).ok_or(NetError::NotMember)?;
        let pro = prologue(m);
        let mut hs = Builder::new(IK_PARAMS.parse()?)
            .local_private_key(self.key.secret())?
            .remote_public_key(&pubkey)?
            .prologue(&pro)?
            .build_initiator()?;
        self.last_ts_out = now_ms().max(self.last_ts_out + 1);
        let mut buf = vec![0u8; NOISE_MAX];
        let n = hs.write_message(&self.last_ts_out.to_be_bytes(), &mut buf)?;
        let msg1 = frame(K_HS1, &buf[..n]);
        let init = Init {
            hs,
            at: Instant::now(),
            msg1: msg1.clone(),
            remote: pubkey.to_vec(),
        };
        self.slots.insert(peer, Slot::Init(Box::new(init)));
        Ok(msg1)
    }

    /// Processes a frame received from `from` (the relay-reported sender; untrusted until
    /// the handshake / AEAD check passes).
    pub fn handle(&mut self, m: &Membership, from: NodeId, data: &[u8]) -> Result<Handled> {
        let [ver, kind, body @ ..] = data else {
            return Err(NetError::Malformed);
        };
        if *ver != WIRE_VERSION {
            return Err(NetError::Version(*ver));
        }
        match *kind {
            K_HS1 => self.on_hs1(m, from, body),
            K_HS2 => self.on_hs2(from, body),
            K_DATA => self.on_data(m, from, body),
            _ => Err(NetError::Malformed),
        }
    }

    fn on_hs1(&mut self, m: &Membership, from: NodeId, body: &[u8]) -> Result<Handled> {
        let pubkey = m.session_key(&from).ok_or(NetError::NotMember)?;
        let pro = prologue(m);
        let mut hs = Builder::new(IK_PARAMS.parse()?)
            .local_private_key(self.key.secret())?
            .prologue(&pro)?
            .build_responder()?;
        let mut pl = vec![0u8; body.len()];
        let n = hs.read_message(body, &mut pl)?;
        let ts = u64::from_be_bytes(pl[..n].try_into().map_err(|_| NetError::Malformed)?);
        // The static key that actually authenticated must be the member we think `from` is.
        if hs.get_remote_static() != Some(pubkey.as_slice()) {
            return Err(NetError::NotMember);
        }
        let fresh = self.last_ts_in.get(&from).is_none_or(|last| ts > *last);
        // Simultaneous connect: while its handshake is pending, the smaller node id stays the
        // initiator and the other one yields: it never answers, so this is safe for a copy too
        // (the peer's retry resends the msg1 we ignored: it still waits for ours). If ours is
        // old enough to have been lost, the peer is reachable now: send ours again. A fresh
        // msg1 authenticated, so its timestamp is recorded: once nothing is pending here a
        // relay cannot replay it (the peer's next fresh msg1 carries a larger timestamp).
        if self.init_pending(&from) && self.key.node_id() < from {
            if fresh {
                self.note_ts(from, ts)?;
            }
            if self.init_recent(&from) {
                return Ok(Handled::Ignored);
            }
            return Ok(Handled::Redial(self.dial(m, from)?));
        }
        if !fresh {
            return Err(NetError::Replay);
        }
        let mut out = vec![0u8; NOISE_MAX];
        let n = hs.write_message(&[], &mut out)?;
        self.note_ts(from, ts)?;
        self.slots.insert(from, ready(hs)?);
        Ok(Handled::Reply(frame(K_HS2, &out[..n])))
    }

    /// A msg2 that does not answer the pending handshake (none, expired, or one we replaced)
    /// is rejected and leaves the slot alone: a stray msg2 must not tear down a session.
    fn on_hs2(&mut self, from: NodeId, body: &[u8]) -> Result<Handled> {
        if !self.init_pending(&from) {
            return Err(NetError::NoSession);
        }
        let Some(Slot::Init(i)) = self.slots.get_mut(&from) else {
            return Err(NetError::NoSession);
        };
        // A bad msg2 must not destroy the pending handshake: remove the slot only on success.
        let mut pl = vec![0u8; body.len()];
        i.hs.read_message(body, &mut pl)?;
        let Some(Slot::Init(i)) = self.slots.remove(&from) else {
            return Err(NetError::NoSession);
        };
        self.slots.insert(from, ready(i.hs)?);
        Ok(Handled::Established)
    }

    fn on_data(&mut self, m: &Membership, from: NodeId, body: &[u8]) -> Result<Handled> {
        let Some(Slot::Ready(r)) = self.slots.get_mut(&from) else {
            return Err(NetError::NoSession);
        };
        let (nb, ct) = body.split_first_chunk::<8>().ok_or(NetError::Malformed)?;
        let nonce = u64::from_be_bytes(*nb);
        if nonce == u64::MAX || !r.recv.check(nonce) {
            return Err(NetError::Replay);
        }
        let mut pl = vec![0u8; ct.len()];
        match r.t.read_message(nonce, ct, &mut pl) {
            Ok(n) => {
                // Frames arrive in order (one relay connection each way), so a nonce past the
                // next expected one means frames in between were lost.
                let next = if r.recv.started { r.recv.top + 1 } else { 0 };
                r.gap |= nonce > next;
                r.recv.mark(nonce);
                r.failures = 0;
                pl.truncate(n);
                Ok(Handled::Data(pl))
            }
            Err(e) => {
                r.failures += 1;
                if r.failures >= MAX_AEAD_FAILURES {
                    self.slots.remove(&from);
                    return Ok(Handled::Rehandshake(self.connect(m, from)?));
                }
                Err(e.into())
            }
        }
    }

    /// The number of a data frame, which counts the sender's frames of a session from 0.
    pub fn number(frame: &[u8]) -> Option<u64> {
        match frame {
            [WIRE_VERSION, K_DATA, n @ ..] => n.first_chunk().map(|n| u64::from_be_bytes(*n)),
            _ => None,
        }
    }

    /// The number of the next data frame from `peer` when none is lost; `None` without a session.
    pub fn expects(&self, peer: &NodeId) -> Option<u64> {
        match self.slots.get(peer) {
            Some(Slot::Ready(r)) if r.recv.started => Some(r.recv.top + 1),
            Some(Slot::Ready(_)) => Some(0),
            _ => None,
        }
    }

    /// Whether a data frame is really from `peer` and new; nothing changes in the session.
    pub fn authentic(&self, peer: &NodeId, frame: &[u8]) -> bool {
        let (Some(n), Some(Slot::Ready(r))) = (Self::number(frame), self.slots.get(peer)) else {
            return false;
        };
        let ct = frame.get(10..).unwrap_or_default();
        let mut pl = vec![0; ct.len()];
        n != u64::MAX && r.recv.check(n) && r.t.read_message(n, ct, &mut pl).is_ok()
    }

    /// Whether a handshake to `peer` waits for its answer.
    pub fn is_dialing(&self, peer: &NodeId) -> bool {
        self.init_pending(peer)
    }

    /// Whether frames from `peer` were lost since the last call. The session itself carries on;
    /// anything built on it that needs every frame (the stream multiplexer) must restart.
    pub fn take_gap(&mut self, peer: &NodeId) -> bool {
        match self.slots.get_mut(peer) {
            Some(Slot::Ready(r)) => std::mem::take(&mut r.gap),
            _ => false,
        }
    }

    pub fn encrypt(&mut self, peer: NodeId, plaintext: &[u8]) -> Result<Vec<u8>> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(NetError::TooLarge);
        }
        let Some(Slot::Ready(r)) = self.slots.get_mut(&peer) else {
            return Err(NetError::NoSession);
        };
        if r.send == u64::MAX {
            return Err(NetError::Closed);
        }
        let mut out = vec![0u8; plaintext.len() + 16];
        let n = r.t.write_message(r.send, plaintext, &mut out)?;
        let mut body = Vec::with_capacity(n + 8);
        body.extend_from_slice(&r.send.to_be_bytes());
        body.extend_from_slice(&out[..n]);
        r.send += 1;
        Ok(frame(K_DATA, &body))
    }
}
