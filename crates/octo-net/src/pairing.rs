//! Pairing a new node into a network.
//!
//! Host shows a code `relay_url#token`. `token` = base32(host_node_id(16) || secret(16)).
//! Both sides join the relay under the throwaway network id `BLAKE2s("octo-pair-net-v1"||secret)`.
//! Joiner sends Noise `XX` (`Noise_XX_25519_ChaChaPoly_BLAKE2s`, prologue
//! `"octo-pair-v1" || secret`) to the host; msg2 payload is the host's display name, msg3 payload
//! the joiner's. SAS = 6 digits from `BLAKE2s("octo-sas-v1" || handshake_hash) mod 10^6`. Both
//! users compare it; the joiner sends `confirm`, the host user accepts and sends `welcome`
//! (members + network key), the joiner adopts and saves it and sends `ack`; only then does the
//! host store the joiner, and it answers `done`. Either side sends `abort` whenever it stops.
//! A side that is away for a while (relay link down, a phone app in the background) is waited
//! for up to `PEER_GRACE`: its link reconnects to the same pairing and a sealed message the
//! relay could not deliver meanwhile is sent again (the receiver ignores copies it already read).
//! Frames: `[2][kind][bytes]`, kind 0x21 msg1, 0x22 msg2, 0x23 msg3, 0x24 transport (JSON),
//! 0x25 busy (plaintext: the code is taken), 0x26 heartbeat (plaintext; body `[1]`: "I was off
//! the relay, send again what I may have missed", older versions ignore the body).
use crate::error::{NetError, Result};
use crate::identity::{NodeId, NodeKey};
use crate::membership::{
    Change, Member, MemberState, Membership, NetworkKey, PrivateKey, Trust, valid_display_name,
};
use crate::relay_client::{
    ERR_BUSY, ERR_PEER_UNAVAILABLE, Event, LinkWaker, RelayClientConfig, RelayHandle,
};
use blake2::{Blake2s256, Digest};
use data_encoding::{BASE32_NOPAD, HEXLOWER};
use serde::{Deserialize, Serialize};
use snow::{Builder, HandshakeState, TransportState};
use std::collections::HashMap;
use std::fmt;
use std::time::Duration;
use tokio::time::Instant;
use zeroize::Zeroizing;

pub use crate::XX_PARAMS;
/// Validity of a pairing code.
pub const PAIR_TTL: Duration = Duration::from_secs(300);
/// Version byte of pairing frames. Version 1 had no `ack` (the host stored the joiner on send).
pub const PAIR_VERSION: u8 = 2;
const K_HS1: u8 = 0x21;
const K_HS2: u8 = 0x22;
const K_HS3: u8 = 0x23;
const K_DATA: u8 = 0x24;
const K_BUSY: u8 = 0x25;
const K_BEAT: u8 = 0x26;
/// Heartbeat body of a side that is back on the relay: the peer sends its unanswered message
/// again (it may have gone into a connection the relay no longer delivers to).
const BEAT_RESEND: u8 = 1;
const BUF: usize = crate::NOISE_MAX;
/// How long a relay connection attempt may take before pairing gives up.
const RELAY_WAIT: Duration = Duration::from_secs(10);
/// A host answers msg1 at once; no answer within this means it does not speak this version.
const REPLY_WAIT: Duration = Duration::from_secs(10);
/// How long the host waits for the joiner's `ack` after the welcome, on top of the grace.
const ACK_WAIT: Duration = Duration::from_secs(15);
/// How long the joiner waits for the host's `done` after its ack, on top of the grace. It
/// outlasts the host's wait for the ack (which started earlier, at the welcome) by a few beats,
/// so the joiner sees the host give up instead of timing out first.
const DONE_WAIT: Duration = Duration::from_secs(25);
/// Heartbeat after the handshake: a peer that sends none is away.
const BEAT: Duration = Duration::from_secs(2);
/// How long a pairing waits for a peer it does not hear from, or for its own relay link, before
/// it ends (a phone app sent to the background for a moment comes back within it).
pub const PEER_GRACE: Duration = Duration::from_secs(60);
/// Handshakes the host keeps in flight at once (several devices may try one code).
const MAX_ATTEMPTS: usize = 8;

/// Errors shown to the user (`describe`).
pub const REJECTED: &str = "Rejected on the other device";
pub const CODE_GONE: &str = "The code was used, expired or cancelled";
pub const CODE_EXPIRED: &str = "The code expired";
pub const TAKEN: &str = "Another device used this code first";
pub const UPDATE: &str = "Update Octo on both devices";
pub const TIMED_OUT: &str = "Pairing timed out";
pub const PEER_GONE: &str = "The other device disconnected";
pub const RELAY_LOST: &str = "Lost the connection to the relay";
pub const NOT_FINISHED: &str = "The other device did not finish pairing";
pub const IN_NETWORK: &str = "This device is already in a network";
pub const BAD_ANSWER: &str = "Invalid answer from the other device";

#[derive(Clone, PartialEq, Eq)]
pub struct PairingToken {
    pub host: NodeId,
    secret: Zeroizing<[u8; 16]>,
}

impl fmt::Debug for PairingToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PairingToken(host={}, secret=..)", self.host)
    }
}

impl PairingToken {
    pub fn generate(host: NodeId) -> Self {
        let mut secret = Zeroizing::new([0u8; 16]);
        rand::fill(&mut secret[..]);
        Self { host, secret }
    }

    fn network_id(&self) -> [u8; 32] {
        let mut h = Blake2s256::new();
        h.update(b"octo-pair-net-v1");
        h.update(*self.secret);
        h.finalize().into()
    }
}

impl fmt::Display for PairingToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let raw = Zeroizing::new([self.host.as_bytes().as_slice(), &*self.secret].concat());
        f.write_str(&BASE32_NOPAD.encode(&raw).to_ascii_lowercase())
    }
}

impl PairingToken {
    fn parse(s: &str) -> Result<Self> {
        let raw = Zeroizing::new(
            BASE32_NOPAD
                .decode(s.to_ascii_uppercase().as_bytes())
                .map_err(|_| NetError::Malformed)?,
        );
        if raw.len() != 32 {
            return Err(NetError::Malformed);
        }
        let host = NodeId::from_bytes(raw[..16].try_into().map_err(|_| NetError::Malformed)?);
        let secret = Zeroizing::new(raw[16..].try_into().map_err(|_| NetError::Malformed)?);
        Ok(Self { host, secret })
    }
}

#[derive(Clone)]
pub struct PairingCode {
    pub relay_url: String,
    pub token: PairingToken,
}

impl fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The relay key (if any) is a secret too.
        let url = crate::relay_client::split_relay_key(&self.relay_url)
            .map(|(u, k)| {
                if k.is_some() {
                    format!("{u}?key=..")
                } else {
                    u
                }
            })
            .unwrap_or_else(|_| "..".into());
        write!(f, "PairingCode({url}#..)")
    }
}

impl fmt::Display for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}#{}", self.relay_url, self.token)
    }
}

impl PairingCode {
    pub fn parse(s: &str) -> Result<Self> {
        let (url, tok) = s.trim().rsplit_once('#').ok_or(NetError::Malformed)?;
        if !(url.starts_with("ws://") || url.starts_with("wss://")) {
            return Err(NetError::Malformed);
        }
        Ok(Self {
            relay_url: url.to_owned(),
            token: PairingToken::parse(tok)?,
        })
    }
}

/// Noise XX state; `secret` goes into the prologue so only holders of the code can complete it.
pub fn xx_state(initiator: bool, key: &NodeKey, secret: &[u8; 16]) -> Result<HandshakeState> {
    let pro = [b"octo-pair-v1".as_slice(), secret].concat();
    let b = Builder::new(XX_PARAMS.parse()?)
        .local_private_key(key.secret())?
        .prologue(&pro)?;
    Ok(if initiator {
        b.build_initiator()?
    } else {
        b.build_responder()?
    })
}

/// 6-digit short authentication string from the Noise handshake hash.
pub fn sas_from_hash(h: &[u8]) -> String {
    let mut d = Blake2s256::new();
    d.update(b"octo-sas-v1");
    d.update(h);
    let r = d.finalize();
    let n = u32::from_be_bytes([r[0], r[1], r[2], r[3]]) % 1_000_000;
    format!("{n:06}")
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum PairMsg {
    Confirm,
    Abort,
    /// Joiner -> host: the network from the welcome is adopted and saved.
    Ack,
    /// Host -> joiner: the joiner is stored (sent only by hosts that set `done` in the welcome).
    Done,
    Welcome {
        host: Box<Member>,
        members: Vec<Member>,
        network_key: String,
        /// Present only when the host trusts the joiner fully.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        private_key: Option<WirePrivate>,
        /// The host's name for the network, if it set one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network_name: Option<String>,
        /// The host answers the ack with `done` (older hosts do not).
        #[serde(default)]
        done: bool,
    },
}

#[derive(Serialize, Deserialize)]
struct WirePrivate {
    epoch: u64,
    key: String,
}

fn fail(m: &str) -> NetError {
    NetError::Pairing(m.to_owned())
}

/// Short message for the user about why a pairing failed.
pub fn describe(e: &NetError) -> String {
    match e {
        NetError::Pairing(m) => m.clone(),
        NetError::Timeout => TIMED_OUT.into(),
        NetError::Relay(m) => format!("Relay unreachable: {m}"),
        NetError::Offline | NetError::Closed | NetError::Io(_) => RELAY_LOST.into(),
        _ => BAD_ANSWER.into(),
    }
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut f = vec![PAIR_VERSION, kind];
    f.extend_from_slice(body);
    f
}

fn seal(t: &mut TransportState, m: &PairMsg) -> Result<Vec<u8>> {
    let json = Zeroizing::new(serde_json::to_vec(m)?);
    if json.len() > BUF - 16 {
        return Err(NetError::TooLarge);
    }
    let mut out = vec![0u8; json.len() + 16];
    let n = t.write_message(&json, &mut out)?;
    Ok(frame(K_DATA, &out[..n]))
}

/// `None` when `body` does not open with the next nonce (a copy of a message already read; the
/// transport state is unchanged). A message that opens but is no pairing message is an error.
fn open(t: &mut TransportState, body: &[u8]) -> Result<Option<PairMsg>> {
    let mut pl = Zeroizing::new(vec![0u8; body.len()]);
    let Ok(n) = t.read_message(body, &mut pl) else {
        return Ok(None);
    };
    Ok(Some(serde_json::from_slice(&pl[..n])?))
}

fn relay_cfg(url: &str, key: &NodeKey, token: &PairingToken) -> RelayClientConfig {
    RelayClientConfig {
        url: url.to_owned(),
        key: key.clone(),
        network_id: token.network_id(),
        backoff_base: Duration::from_millis(250),
        backoff_max: Duration::from_secs(5),
    }
}

/// Connects to the relay of a code; fails at the first refused attempt (wrong key, nothing
/// listening) instead of retrying until the code expires.
async fn connect(
    url: &str,
    key: &NodeKey,
    token: &PairingToken,
    deadline: Instant,
) -> Result<RelayHandle> {
    let relay = RelayHandle::connect(relay_cfg(url, key, token));
    let st = relay.status();
    let until = deadline.min(Instant::now() + RELAY_WAIT);
    loop {
        if st.online() {
            return Ok(relay);
        }
        if let Some(e) = st.last_error() {
            return Err(NetError::Relay(e));
        }
        if Instant::now() >= until {
            return Err(NetError::Relay("relay did not answer in time".into()));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Next pairing frame from `peer` (or from anyone when `peer` is None) before `deadline`.
/// A pairing frame of another version is an error: the other device runs another Octo.
async fn next_frame(
    relay: &mut RelayHandle,
    peer: Option<NodeId>,
    deadline: Instant,
    fail_on_unavailable: bool,
) -> Result<(NodeId, u8, Vec<u8>)> {
    loop {
        let ev = tokio::time::timeout_at(deadline, relay.recv())
            .await
            .map_err(|_| NetError::Timeout)?
            .ok_or(NetError::Closed)?;
        match ev {
            Event::Frame { from, payload } if peer.is_none_or(|p| p == from) => {
                match payload.as_slice() {
                    [v, kind, body @ ..] if *v == PAIR_VERSION => {
                        return Ok((from, *kind, body.to_vec()));
                    }
                    [_, _, ..] => return Err(fail(UPDATE)),
                    _ => {}
                }
            }
            Event::RelayError(ERR_PEER_UNAVAILABLE) if fail_on_unavailable => {
                return Err(fail(CODE_GONE));
            }
            _ => {}
        }
    }
}

/// The encrypted channel between host and joiner after the handshake.
struct Chan {
    relay: RelayHandle,
    t: TransportState,
    peer: NodeId,
    deadline: Instant,
    /// Host: answer handshakes of other devices with `busy` (the code is taken).
    refuse_others: bool,
    /// When `busy` last went out: a "peer unavailable" right after it may be about that device.
    busy_at: Option<Instant>,
    next_beat: Instant,
    /// How long the peer may stay silent, or this side's relay link down, before the pairing
    /// ends.
    grace: Duration,
    /// When the peer was last heard (any frame from it; it beats every `BEAT`).
    heard_at: Instant,
    /// When this side's relay link went down; `None` while it is up.
    down_since: Option<Instant>,
    /// Times this side's relay link went down.
    drops: u32,
    /// The last sealed message until the peer answers with one: the relay drops frames for a
    /// peer that is away, so after a disruption it is sent again with every beat.
    unanswered: Option<Vec<u8>>,
    /// Since `unanswered` went out, it may have been lost: the peer was unreachable or busy,
    /// this side's link dropped, the peer sent a copy of a message already read, or the peer
    /// asked for it after it was off the relay.
    disrupted: bool,
    /// This side is back on the relay: beats ask the peer to send its unanswered message again
    /// until a frame from the peer arrives.
    ask_resend: bool,
    /// A "peer unavailable" after this instant ends the pairing with `PEER_GONE` (the peer gave
    /// up) instead of counting as a disruption.
    gone_after: Option<Instant>,
}

impl Chan {
    fn new(
        relay: RelayHandle,
        t: TransportState,
        peer: NodeId,
        deadline: Instant,
        refuse_others: bool,
    ) -> Self {
        let now = Instant::now();
        Self {
            relay,
            t,
            peer,
            deadline,
            refuse_others,
            busy_at: None,
            next_beat: now,
            grace: PEER_GRACE,
            heard_at: now,
            down_since: None,
            drops: 0,
            unanswered: None,
            disrupted: false,
            ask_resend: false,
            gone_after: None,
        }
    }

    /// Sends a message that expects an answer. While this side's link is down it is kept and
    /// goes out once the link is back. Not cancel-safe (the transport nonce advances): never in
    /// a select.
    async fn send(&mut self, m: &PairMsg) -> Result<()> {
        let f = seal(&mut self.t, m)?;
        self.unanswered = Some(f.clone());
        match self.relay.send(self.peer, f).await {
            Err(NetError::Offline) => {
                self.disrupted = true;
                Ok(())
            }
            r => r,
        }
    }

    /// Sends a message once, now; fails while this side's link is down.
    async fn send_now(&mut self, m: &PairMsg) -> Result<()> {
        let f = seal(&mut self.t, m)?;
        self.relay.send(self.peer, f).await
    }

    /// Waits up to the grace for this side's relay link.
    async fn wait_link(&mut self) -> Result<()> {
        if self.relay.is_online() {
            return Ok(());
        }
        let now = Instant::now();
        let left = self
            .deadline
            .min(now + self.grace)
            .saturating_duration_since(now);
        self.relay
            .wait_online(left)
            .await
            .map_err(|_| fail(RELAY_LOST))
    }

    fn link_down(&mut self, now: Instant) {
        if self.down_since.is_none() {
            self.down_since = Some(now);
            self.drops += 1;
            self.disrupted |= self.unanswered.is_some();
        }
    }

    /// The unanswered message may not have reached the peer: send it again from the next beat
    /// on (at once if this is news).
    fn may_be_lost(&mut self) {
        if self.unanswered.is_some() && !self.disrupted {
            self.disrupted = true;
            self.next_beat = Instant::now();
        }
    }

    /// Next message from the peer before `until` (`Timeout` then). Sends a heartbeat every
    /// `BEAT`. Waits up to the grace for a peer it does not hear from (`PEER_GONE` then) and for
    /// this side's own relay link (`RELAY_LOST`). Fails when the peer speaks another version or
    /// says the code is taken. Cancel-safe: only frames already sealed are sent while waiting.
    async fn recv(&mut self, until: Instant) -> Result<PairMsg> {
        loop {
            let now = Instant::now();
            if !self.relay.is_online() {
                self.link_down(now);
                let lost = self.down_since.unwrap_or(now) + self.grace;
                if now >= lost {
                    return Err(fail(RELAY_LOST));
                }
                if now >= until {
                    return Err(NetError::Timeout);
                }
                if let Err(NetError::Closed) = self.relay.wait_online(lost.min(until) - now).await {
                    return Err(fail(RELAY_LOST));
                }
                continue;
            }
            if self.down_since.take().is_some() {
                // Back on the relay: tell the peer at once, with what it may have missed, and
                // ask for what this side may have missed (it may have gone into the old
                // connection, which the relay kept until this one replaced it).
                self.next_beat = now;
                self.ask_resend = true;
            }
            if now >= self.heard_at + self.grace {
                return Err(fail(PEER_GONE));
            }
            if now >= until {
                return Err(NetError::Timeout);
            }
            if now >= self.next_beat {
                self.next_beat = now + BEAT;
                let body: &[u8] = if self.ask_resend { &[BEAT_RESEND] } else { &[] };
                let _ = self.relay.send(self.peer, frame(K_BEAT, body)).await;
                if let (true, Some(f)) = (self.disrupted, &self.unanswered) {
                    let _ = self.relay.send(self.peer, f.clone()).await;
                }
            }
            let wake = self.next_beat.min(until).min(self.heard_at + self.grace);
            let ev = match tokio::time::timeout_at(wake, self.relay.recv()).await {
                Err(_) => continue,
                Ok(None) => return Err(fail(RELAY_LOST)),
                Ok(Some(ev)) => ev,
            };
            match ev {
                Event::Frame { from, payload } => {
                    let [v, kind, body @ ..] = payload.as_slice() else {
                        continue;
                    };
                    if from != self.peer {
                        if self.refuse_others && matches!(*kind, K_HS1 | K_HS3) {
                            self.busy_at = Some(Instant::now());
                            let _ = self.relay.send(from, frame(K_BUSY, &[])).await;
                        }
                        continue;
                    }
                    self.heard_at = Instant::now();
                    self.ask_resend = false;
                    if *v != PAIR_VERSION {
                        return Err(fail(UPDATE));
                    }
                    match *kind {
                        K_DATA => match open(&mut self.t, body) {
                            Ok(Some(m)) => {
                                self.unanswered = None;
                                self.disrupted = false;
                                return Ok(m);
                            }
                            // A copy of a message already read (sent again after a disruption)
                            // does not open with the next nonce: ignored, the transport is
                            // unchanged. The peer sends copies only while it waits for an
                            // answer, so ours may be lost: send it again.
                            Ok(None) => self.may_be_lost(),
                            Err(_) => return Err(fail(BAD_ANSWER)),
                        },
                        K_BEAT if body.first() == Some(&BEAT_RESEND) => self.may_be_lost(),
                        K_BUSY => return Err(fail(TAKEN)),
                        _ => {}
                    }
                }
                Event::RelayError(ERR_PEER_UNAVAILABLE)
                    if self
                        .busy_at
                        .is_none_or(|t| t.elapsed() > Duration::from_secs(2)) =>
                {
                    if self.gone_after.is_some_and(|t| Instant::now() >= t) {
                        return Err(fail(PEER_GONE));
                    }
                    self.may_be_lost();
                }
                // The relay could not queue a frame for the peer: it may be ours.
                Event::RelayError(ERR_BUSY) => self.may_be_lost(),
                Event::Disconnected => self.link_down(Instant::now()),
                _ => {}
            }
        }
    }

    /// Tells the peer this side stopped (waiting briefly for a dropped relay link), then closes.
    async fn abort(mut self) {
        if !self.relay.is_online() {
            let _ = self.relay.wait_online(Duration::from_secs(3)).await;
        }
        let _ = self.send_now(&PairMsg::Abort).await;
        self.relay.shutdown().await;
    }

    async fn close(self) {
        self.relay.shutdown().await;
    }
}

// ---------------------------------------------------------------- host

pub struct PairHost {
    relay: Option<RelayHandle>,
    key: NodeKey,
    name: String,
    code: PairingCode,
    deadline: Instant,
}

pub struct HostPending {
    ch: Chan,
    host_key: NodeKey,
    host_name: String,
    peer_pub: [u8; 32],
    peer_name: String,
    sas: String,
    network_name: Option<String>,
    /// The joiner's user approved the numbers.
    confirmed: bool,
}

/// A name that passes `valid_display_name` on the other side.
fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control())
        .take(crate::membership::MAX_NAME_CHARS)
        .collect()
}

impl PairHost {
    /// Registers a one-time code on the relay and waits until the relay link is up.
    pub async fn start(relay_url: &str, key: &NodeKey, name: &str, ttl: Duration) -> Result<Self> {
        let token = PairingToken::generate(key.node_id());
        let relay = connect(relay_url, key, &token, Instant::now() + ttl).await?;
        Ok(Self {
            relay: Some(relay),
            key: key.clone(),
            name: clean_name(name),
            code: PairingCode {
                relay_url: relay_url.to_owned(),
                token,
            },
            deadline: Instant::now() + ttl,
        })
    }

    pub fn code(&self) -> PairingCode {
        self.code.clone()
    }

    /// Waits for a joiner that completes the handshake with the right code (msg2 carries the
    /// host's display name). A failed handshake does not consume the code; the first one to
    /// complete does (this consumes `relay`), and later joiners are told it is taken.
    pub async fn wait_peer(&mut self) -> Result<HostPending> {
        let mut relay = self.relay.take().ok_or_else(|| fail(CODE_GONE))?;
        let mut attempts: HashMap<NodeId, HandshakeState> = HashMap::new();
        let mut buf = vec![0u8; BUF];
        loop {
            let (from, kind, body) = next_frame(&mut relay, None, self.deadline, false)
                .await
                .map_err(|e| {
                    if matches!(e, NetError::Timeout) {
                        fail(CODE_EXPIRED)
                    } else {
                        e
                    }
                })?;
            match kind {
                K_HS1 => {
                    if attempts.len() >= MAX_ATTEMPTS && !attempts.contains_key(&from) {
                        continue;
                    }
                    let mut hs = xx_state(false, &self.key, &self.code.token.secret)?;
                    if hs.read_message(&body, &mut buf).is_err() {
                        continue;
                    }
                    let n = hs.write_message(self.name.as_bytes(), &mut buf)?;
                    let _ = relay.send(from, frame(K_HS2, &buf[..n])).await;
                    attempts.insert(from, hs);
                }
                K_HS3 => {
                    let Some(mut hs) = attempts.remove(&from) else {
                        continue;
                    };
                    let n = match hs.read_message(&body, &mut buf) {
                        Ok(n) => n,
                        Err(_) => continue,
                    };
                    let Ok(peer_name) = String::from_utf8(buf[..n].to_vec()) else {
                        continue;
                    };
                    let Some(Ok(peer_pub)) = hs.get_remote_static().map(<[u8; 32]>::try_from)
                    else {
                        continue;
                    };
                    if NodeId::from_pubkey(&peer_pub) != from || !valid_display_name(&peer_name) {
                        continue;
                    }
                    let sas = sas_from_hash(hs.get_handshake_hash());
                    // Everyone else still mid-handshake hears at once that the code is taken.
                    for other in attempts.keys() {
                        let _ = relay.send(*other, frame(K_BUSY, &[])).await;
                    }
                    let mut ch =
                        Chan::new(relay, hs.into_transport_mode()?, from, self.deadline, true);
                    if !attempts.is_empty() {
                        ch.busy_at = Some(Instant::now());
                    }
                    return Ok(HostPending {
                        ch,
                        host_key: self.key.clone(),
                        host_name: self.name.clone(),
                        peer_pub,
                        peer_name,
                        sas,
                        network_name: None,
                        confirmed: false,
                    });
                }
                _ => {}
            }
        }
    }
}

impl HostPending {
    pub fn sas(&self) -> &str {
        &self.sas
    }
    pub fn peer_name(&self) -> &str {
        &self.peer_name
    }
    pub fn peer_node_id(&self) -> NodeId {
        self.ch.peer
    }

    /// The network name to hand to the joiner with the welcome.
    pub fn set_network_name(&mut self, name: Option<String>) {
        self.network_name = name;
    }

    /// How long the joiner may be away, or this side's relay link down (default `PEER_GRACE`).
    pub fn set_grace(&mut self, grace: Duration) {
        self.ch.grace = grace;
    }

    /// Wakes this pairing's relay link (the app is back in front).
    pub fn waker(&self) -> LinkWaker {
        self.ch.relay.waker()
    }

    /// Runs while the host user decides: notes the joiner's confirm and returns why the
    /// pairing ended without the host (joiner rejected or vanished, relay lost, code expired).
    /// Cancel-safe: drop it when the user decides.
    pub async fn watch(&mut self) -> NetError {
        loop {
            match self.ch.recv(self.ch.deadline).await {
                Ok(PairMsg::Confirm) => self.confirmed = true,
                Ok(PairMsg::Abort) => return fail(REJECTED),
                Ok(_) => {}
                Err(e) => return e,
            }
        }
    }

    /// Host user rejected: tell the joiner at once.
    pub async fn reject(self) {
        self.ch.abort().await;
    }

    /// Host user accepted. Waits for the joiner's confirm (if not in yet), sends the welcome and
    /// returns the new member once the joiner acknowledged that it saved the network. The
    /// caller stores the member; on any error nothing is to be stored and the joiner is told.
    pub async fn accept(mut self, trust: Trust, membership: &Membership) -> Result<Member> {
        match self.exchange(trust, membership).await {
            Ok(m) => {
                self.ch.close().await;
                Ok(m)
            }
            Err(e) => {
                self.ch.abort().await;
                Err(e)
            }
        }
    }

    async fn exchange(&mut self, trust: Trust, membership: &Membership) -> Result<Member> {
        while !self.confirmed {
            match self.ch.recv(self.ch.deadline).await? {
                PairMsg::Confirm => self.confirmed = true,
                PairMsg::Abort => return Err(fail(REJECTED)),
                _ => {}
            }
        }
        let mut member = Member::new(self.peer_pub, &self.peer_name);
        member.trust = trust;
        let private_key = match (trust, membership.private_key()) {
            (Trust::Full, Some(k)) => Some(WirePrivate {
                epoch: membership.private_epoch(),
                key: HEXLOWER.encode(k.as_bytes()),
            }),
            _ => None,
        };
        let welcome = PairMsg::Welcome {
            host: Box::new(Member::new(self.host_key.public(), &self.host_name)),
            members: membership
                .members()
                .iter()
                .filter(|m| m.node_id != member.node_id)
                .cloned()
                .map(|mut m| {
                    m.agents = false;
                    m
                })
                .collect(),
            network_key: HEXLOWER.encode(membership.network_key().as_bytes()),
            private_key,
            network_name: self.network_name.clone(),
            done: true,
        };
        self.ch.send(&welcome).await?;
        let until = self
            .ch
            .deadline
            .min(Instant::now() + self.ch.grace + ACK_WAIT);
        loop {
            match self.ch.recv(until).await {
                // The joiner keeps the network only once `done` reaches it: when that cannot
                // go out now, the joiner undoes it, so the host must not store it either.
                Ok(PairMsg::Ack) => {
                    return match self.ch.send_now(&PairMsg::Done).await {
                        Ok(()) => Ok(member),
                        Err(_) => Err(fail(NOT_FINISHED)),
                    };
                }
                Ok(PairMsg::Abort) | Err(NetError::Timeout) => return Err(fail(NOT_FINISHED)),
                Ok(_) => {}
                Err(e) => return Err(e),
            }
        }
    }

    /// `reject` or `accept`, storing the member in `membership` on success.
    pub async fn finish(
        self,
        accept: bool,
        trust: Trust,
        membership: &mut Membership,
    ) -> Result<Member> {
        if !accept {
            self.reject().await;
            return Err(fail("Rejected"));
        }
        let member = self.accept(trust, membership).await?;
        membership.put(member.clone())?;
        Ok(member)
    }
}

// ---------------------------------------------------------------- joiner

pub struct JoinPending {
    ch: Chan,
    host_pub: [u8; 32],
    host_name: String,
    own: NodeId,
    sas: String,
}

/// Joiner side: connects, runs the handshake and returns once the SAS is available.
pub async fn join(
    code: &PairingCode,
    key: &NodeKey,
    name: &str,
    ttl: Duration,
) -> Result<JoinPending> {
    if !valid_display_name(name) {
        return Err(NetError::Malformed);
    }
    let deadline = Instant::now() + ttl;
    let host = code.token.host;
    let mut relay = connect(&code.relay_url, key, &code.token, deadline).await?;
    let mut hs = xx_state(true, key, &code.token.secret)?;
    let mut buf = vec![0u8; BUF];
    let n = hs.write_message(&[], &mut buf)?;
    relay.send(host, frame(K_HS1, &buf[..n])).await?;
    // A host on the relay answers at once; silence means it ignores this frame version.
    let until = deadline.min(Instant::now() + REPLY_WAIT);
    let body = loop {
        let (_, kind, body) = next_frame(&mut relay, Some(host), until, true)
            .await
            .map_err(|e| {
                if matches!(e, NetError::Timeout) {
                    fail(UPDATE)
                } else {
                    e
                }
            })?;
        match kind {
            K_HS2 => break body,
            K_BUSY => return Err(fail(TAKEN)),
            _ => {}
        }
    };
    let n = hs
        .read_message(&body, &mut buf)
        .map_err(|_| NetError::Pairing("handshake failed (wrong code?)".into()))?;
    // Verify the host's static key against the code before revealing anything in msg3.
    let host_pub: [u8; 32] = hs
        .get_remote_static()
        .and_then(|k| k.try_into().ok())
        .ok_or(NetError::Malformed)?;
    if NodeId::from_pubkey(&host_pub) != host {
        return Err(NetError::Pairing("host key does not match code".into()));
    }
    let host_name = match String::from_utf8(buf[..n].to_vec()) {
        Ok(s) if valid_display_name(&s) => s,
        _ => return Err(fail(BAD_ANSWER)),
    };
    let host_name = if host_name.trim().is_empty() {
        host.to_string()
    } else {
        host_name
    };
    let n = hs.write_message(name.as_bytes(), &mut buf)?;
    relay.send(host, frame(K_HS3, &buf[..n])).await?;
    let sas = sas_from_hash(hs.get_handshake_hash());
    Ok(JoinPending {
        ch: Chan::new(relay, hs.into_transport_mode()?, host, deadline, false),
        host_pub,
        host_name,
        own: key.node_id(),
        sas,
    })
}

/// The joiner holds the host's welcome, adopted into the membership it was given; `ack` once
/// that is saved for good, `abort` otherwise. The host stores the joiner only on the ack.
pub struct Welcomed {
    ch: Chan,
    network_name: Option<String>,
    /// The host answers the ack with `done`.
    done: bool,
}

impl Welcomed {
    /// The host's name for the network, if it sent a valid one.
    pub fn network_name(&self) -> Option<&str> {
        self.network_name.as_deref()
    }

    /// Sends the ack. With a host that answers `done`, waits for it: a host that is gone while
    /// this side's link stayed up never stored this device (it gave up), so this fails and the
    /// caller undoes the network. After a drop of this side's link that cannot be told apart
    /// from a lost `done`, so the network is kept. The host is gone when it is not heard for the
    /// grace, or reported unavailable once its own wait for the ack is surely over; before
    /// that, "unavailable" may be a host that is away for a moment, so the ack is sent again.
    /// The wait outlasts the host's wait for the ack (it is not cut by the code's deadline,
    /// which bounds the host's), so it never ends while the host may still give up.
    pub async fn ack(mut self) -> Result<()> {
        if !self.done {
            let r = self.ch.send_now(&PairMsg::Ack).await;
            self.ch.close().await;
            return r;
        }
        if let Err(e) = self.ch.wait_link().await {
            self.ch.close().await;
            return Err(e);
        }
        if let Err(e) = self.ch.send(&PairMsg::Ack).await {
            self.ch.close().await;
            return Err(e);
        }
        let drops = self.ch.drops;
        let now = Instant::now();
        self.ch.gone_after = Some(self.ch.deadline.min(now + self.ch.grace + ACK_WAIT));
        let until = now + self.ch.grace + DONE_WAIT;
        let r = loop {
            match self.ch.recv(until).await {
                Ok(PairMsg::Done) => break Ok(()),
                Ok(PairMsg::Abort) => break Err(fail(NOT_FINISHED)),
                Ok(_) => {}
                Err(NetError::Timeout) => break Ok(()),
                Err(_) if self.ch.drops == drops => break Err(fail(NOT_FINISHED)),
                Err(_) => break Ok(()),
            }
        };
        self.ch.close().await;
        r
    }

    pub async fn abort(self) {
        self.ch.abort().await;
    }
}

impl JoinPending {
    pub fn sas(&self) -> &str {
        &self.sas
    }

    /// The host's display name (from msg2).
    pub fn host_name(&self) -> &str {
        &self.host_name
    }

    /// How long the host may be away, or this side's relay link down (default `PEER_GRACE`).
    pub fn set_grace(&mut self, grace: Duration) {
        self.ch.grace = grace;
    }

    /// Wakes this pairing's relay link (the app is back in front).
    pub fn waker(&self) -> LinkWaker {
        self.ch.relay.waker()
    }

    /// Runs while the joiner user decides; returns why the pairing ended without them (host
    /// rejected or vanished, code taken by another device, relay lost, timeout). Cancel-safe.
    pub async fn watch(&mut self) -> NetError {
        loop {
            match self.ch.recv(self.ch.deadline).await {
                Ok(PairMsg::Abort) => return fail(REJECTED),
                Ok(_) => {}
                Err(e) => return e,
            }
        }
    }

    /// Joiner user rejected: tell the host at once.
    pub async fn reject(self) {
        self.ch.abort().await;
    }

    /// Joiner user accepted: sends confirm, waits for the welcome and adopts it into
    /// `membership`. Refuses (and aborts) if this node already belongs to a network with members.
    pub async fn accept(mut self, membership: &mut Membership) -> Result<Welcomed> {
        if !membership.members().is_empty() {
            self.ch.abort().await;
            return Err(fail(IN_NETWORK));
        }
        match self.exchange(membership).await {
            Ok((network_name, done)) => Ok(Welcomed {
                ch: self.ch,
                network_name,
                done,
            }),
            Err(e) => {
                self.ch.abort().await;
                Err(e)
            }
        }
    }

    /// Returns the network name and whether the host answers the ack with `done`.
    async fn exchange(&mut self, membership: &mut Membership) -> Result<(Option<String>, bool)> {
        self.ch.send(&PairMsg::Confirm).await?;
        loop {
            match self.ch.recv(self.ch.deadline).await? {
                PairMsg::Welcome {
                    host,
                    members,
                    network_key,
                    private_key,
                    network_name,
                    done,
                } => {
                    return self
                        .adopt(membership, *host, members, network_key, private_key)
                        .map(|()| {
                            let name = network_name
                                .filter(|n| !n.trim().is_empty() && valid_display_name(n));
                            (name, done)
                        })
                        .map_err(|e| match e {
                            NetError::Io(_) | NetError::Pairing(_) => e,
                            _ => fail(BAD_ANSWER),
                        });
                }
                PairMsg::Abort => return Err(fail(REJECTED)),
                _ => {}
            }
        }
    }

    fn adopt(
        &self,
        membership: &mut Membership,
        mut host: Member,
        mut members: Vec<Member>,
        network_key: String,
        private_key: Option<WirePrivate>,
    ) -> Result<()> {
        host.validate()?;
        host.agents = false;
        for m in &mut members {
            m.agents = false;
        }
        if host.pubkey != self.host_pub {
            return Err(fail(BAD_ANSWER));
        }
        let key = decode32(&network_key)?;
        for m in &members {
            m.validate()?;
        }
        members.retain(|m| m.node_id != self.own && m.node_id != host.node_id);
        // Trust labels are the host's opinion: take them only when the host handed us the
        // private key (it trusts us, so we treat it as full); otherwise everyone is public.
        let private = match private_key {
            Some(p) => Some((p.epoch, PrivateKey::from_bytes(decode32(&p.key)?))),
            None => None,
        };
        if private.is_some() {
            host.trust = Trust::Full;
        } else {
            host.trust = Trust::Public;
            for m in &mut members {
                m.trust = Trust::Public;
            }
        }
        // How the host let this device in (a guest without the key); any later decision wins.
        let own = Change {
            node_id: self.own,
            state: if private.is_some() {
                MemberState::Full
            } else {
                MemberState::Public
            },
            ts: 0,
            by: host.node_id,
        };
        members.push(host);
        membership.adopt(NetworkKey::from_bytes(key), members, private, own)?;
        Ok(())
    }

    /// `reject` or `accept` + `ack`. Returns the host's name for the network, if any.
    pub async fn finish(self, accept: bool, membership: &mut Membership) -> Result<Option<String>> {
        if !accept {
            self.reject().await;
            return Err(fail("Rejected"));
        }
        let w = self.accept(membership).await?;
        let name = w.network_name.clone();
        w.ack().await?;
        Ok(name)
    }
}

fn decode32(s: &str) -> Result<[u8; 32]> {
    HEXLOWER
        .decode(s.as_bytes())
        .map_err(|_| NetError::Malformed)?
        .try_into()
        .map_err(|_| NetError::Malformed)
}

// ---------------------------------------------------------------- control messages (IK sessions)

/// Plaintext for the host to send (over an established IK session) to every other member.
pub fn announcement(m: &Member) -> Result<Vec<u8>> {
    announcement_with(m, None)
}

/// Like [`announcement`], with the decision that added the member (it lets a member that was
/// removed earlier come back). Older nodes ignore the extra field.
pub fn announcement_with(m: &Member, change: Option<&Change>) -> Result<Vec<u8>> {
    let mut m = m.clone();
    m.agents = false; // local opinion, never announced
    let mut v = serde_json::json!({"t": "member_added", "member": m});
    if let Some(c) = change {
        v["change"] = serde_json::to_value(c)?;
    }
    Ok(serde_json::to_vec(&v)?)
}

/// Plaintext handing the private key of `epoch` to a full-trust member.
pub fn private_key_message(epoch: u64, key: &[u8; 32]) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(
        &serde_json::json!({"t": "private_key", "epoch": epoch, "key": HEXLOWER.encode(key)}),
    )?)
}

/// One decision about a member, sent by the device that made it to the full members.
pub fn state_message(c: &Change) -> Result<Vec<u8>> {
    let mut v = serde_json::to_value(c)?;
    v["t"] = "member_state".into();
    Ok(serde_json::to_vec(&v)?)
}

/// Decisions per message in a `member_log` (each about 150 bytes; a session frame holds 65000).
const LOG_CHUNK: usize = 200;

/// Every decision this node has, sent to a full member when a session opens (catch-up), split
/// into messages that fit a session frame.
pub fn log_messages(changes: &[Change]) -> Result<Vec<Vec<u8>>> {
    changes
        .chunks(LOG_CHUNK)
        .map(|c| {
            Ok(serde_json::to_vec(
                &serde_json::json!({"t": "member_log", "changes": c}),
            )?)
        })
        .collect()
}

/// This device's own display name, set at `ts` (its clock, Unix ms). Sent to every member;
/// it can only ever rename the sender's own entry.
pub fn name_message(name: &str, ts: u64) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(
        &serde_json::json!({"t": "member_name", "name": name, "ts": ts}),
    )?)
}

/// Tells a removed node that `by` removed it.
pub fn removed_message(by: &NodeId) -> Result<Vec<u8>> {
    Ok(serde_json::to_vec(
        &serde_json::json!({"t": "removed", "by": by}),
    )?)
}

#[derive(Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Control {
    MemberAdded {
        member: Member,
        #[serde(default)]
        change: Option<Change>,
    },
    PrivateKey {
        epoch: u64,
        key: String,
    },
    MemberState(Change),
    MemberLog {
        changes: Vec<Change>,
    },
    Removed {
        by: NodeId,
    },
    MemberName {
        name: String,
        ts: u64,
    },
}

/// What a control message changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Applied {
    /// Members whose state changed, in order.
    pub changed: Vec<(NodeId, MemberState)>,
    /// A full member told this node that `by` removed it from the network.
    pub removed_by: Option<NodeId>,
    /// The sender renamed itself.
    pub renamed: bool,
    /// A full member changed this device's own state (`Membership::own_state`).
    pub own_changed: bool,
}

/// Applies a control message received over an IK session from `from`: `member_added` or
/// `private_key`. Only full-trust members may send either.
pub fn apply_control(membership: &mut Membership, from: &NodeId, plaintext: &[u8]) -> Result<()> {
    handle_control(membership, from, plaintext).map(|_| ())
}

/// Applies a control message from member `from` and reports what changed. Messages from
/// members that are not full here change nothing; an unknown message is an error (and ignored
/// by the caller, which is how older nodes treat newer messages).
pub fn handle_control(
    membership: &mut Membership,
    from: &NodeId,
    plaintext: &[u8],
) -> Result<Applied> {
    let trust = membership.trust_of(from).ok_or(NetError::NotMember)?;
    let mut out = Applied::default();
    match serde_json::from_slice::<Control>(plaintext)? {
        Control::MemberAdded { member, change } => {
            // A member this device already has: only the decision it carries can matter (a
            // re-pairing), taken like a `member_state`. Name, key and the rest stay.
            let known = membership.get(&member.node_id).is_some();
            match change
                .as_ref()
                .filter(|c| known && c.node_id == member.node_id && c.state != MemberState::Removed)
            {
                Some(c) => {
                    if membership.apply_change(from, c)? {
                        out.changed.push((c.node_id, c.state));
                    }
                }
                None => apply_announcement_with(membership, from, member, change.as_ref())?,
            }
        }
        Control::PrivateKey { epoch, key } => {
            if trust != Trust::Full {
                return Err(NetError::NotMember);
            }
            let key = PrivateKey::from_bytes(decode32(&key)?);
            membership.adopt_private(epoch, &key)?;
        }
        Control::MemberState(c) => apply_record(membership, from, &c, &mut out)?,
        Control::MemberLog { changes } => {
            for c in changes {
                apply_record(membership, from, &c, &mut out)?;
            }
        }
        Control::Removed { by } => {
            if trust == Trust::Full {
                out.removed_by = Some(by);
            }
        }
        Control::MemberName { name, ts } => {
            out.renamed = membership.apply_name(from, &name, ts)?;
        }
    }
    Ok(out)
}

/// One decision from `from`: about this device it is its own state, else about a member.
fn apply_record(
    membership: &mut Membership,
    from: &NodeId,
    c: &Change,
    out: &mut Applied,
) -> Result<()> {
    if membership.is_me(&c.node_id) {
        out.own_changed |= membership.apply_own(from, c)?;
    } else if membership.apply_change(from, c)? {
        out.changed.push((c.node_id, c.state));
    }
    Ok(())
}

/// Applies a parsed announcement from `from`. Only a full-trust member may announce, and an
/// announcement never overwrites a member we already have (so it cannot change trust or keys).
pub fn apply_announcement(
    membership: &mut Membership,
    from: &NodeId,
    member: Member,
) -> Result<()> {
    apply_announcement_with(membership, from, member, None)
}

fn apply_announcement_with(
    membership: &mut Membership,
    from: &NodeId,
    mut member: Member,
    change: Option<&Change>,
) -> Result<()> {
    member.agents = false;
    membership.add_announced(from, member, change)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::{Relay, router};

    /// The joiner must check the host's static key against the code *before* sending msg3.
    #[tokio::test]
    async fn join_does_not_send_msg3_to_a_host_with_the_wrong_static_key() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = router(Relay::new(Default::default()).unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        let url = format!("ws://{addr}/relay");
        // Relay identity H is what the code names; the Noise static key is someone else's.
        let (kh, kx, kj) = (
            NodeKey::generate(),
            NodeKey::generate(),
            NodeKey::generate(),
        );
        let token = PairingToken::generate(kh.node_id());
        let mut fake = RelayHandle::connect(relay_cfg(&url, &kh, &token));
        fake.wait_online(Duration::from_secs(5)).await.unwrap();
        let code = PairingCode {
            relay_url: url,
            token: token.clone(),
        };
        let joiner =
            tokio::spawn(async move { join(&code, &kj, "j", Duration::from_secs(2)).await });
        let deadline = Instant::now() + Duration::from_secs(5);
        let (from, kind, body) = next_frame(&mut fake, None, deadline, false).await.unwrap();
        assert_eq!(kind, K_HS1);
        let mut hs = xx_state(false, &kx, &token.secret).unwrap();
        let mut buf = vec![0u8; BUF];
        hs.read_message(&body, &mut buf).unwrap();
        let n = hs.write_message(&[], &mut buf).unwrap();
        fake.send(from, frame(K_HS2, &buf[..n])).await.unwrap();
        let quiet = Instant::now() + Duration::from_millis(500);
        assert!(matches!(
            next_frame(&mut fake, None, quiet, false).await,
            Err(NetError::Timeout)
        ));
        assert!(joiner.await.unwrap().is_err());
    }

    async fn relay_url() -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let app = router(Relay::new(Default::default()).unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(l, app).await;
        });
        format!("ws://{addr}/relay")
    }

    /// A joiner speaking the old frame version ends the invite with a clear error.
    #[tokio::test]
    async fn old_protocol_joiner_fails_the_invite_clearly() {
        let url = relay_url().await;
        let (kh, kj) = (NodeKey::generate(), NodeKey::generate());
        let mut host = PairHost::start(&url, &kh, "h", PAIR_TTL).await.unwrap();
        let token = host.code().token;
        let old = RelayHandle::connect(relay_cfg(&url, &kj, &token));
        old.wait_online(Duration::from_secs(5)).await.unwrap();
        let mut hs = xx_state(true, &kj, &token.secret).unwrap();
        let mut buf = vec![0u8; BUF];
        let n = hs.write_message(&[], &mut buf).unwrap();
        old.send(kh.node_id(), [&[1u8, K_HS1][..], &buf[..n]].concat())
            .await
            .unwrap();
        let e = tokio::time::timeout(Duration::from_secs(3), host.wait_peer())
            .await
            .unwrap()
            .err()
            .unwrap();
        assert_eq!(describe(&e), UPDATE);
    }

    /// A host that ignores this frame version (an older Octo) gives the joiner the same error.
    #[tokio::test]
    async fn silent_old_host_fails_the_join_clearly() {
        let url = relay_url().await;
        let (kh, kj) = (NodeKey::generate(), NodeKey::generate());
        let token = PairingToken::generate(kh.node_id());
        let silent = RelayHandle::connect(relay_cfg(&url, &kh, &token));
        silent.wait_online(Duration::from_secs(5)).await.unwrap();
        let code = PairingCode {
            relay_url: url,
            token,
        };
        let e = join(&code, &kj, "j", Duration::from_secs(1))
            .await
            .err()
            .unwrap();
        assert_eq!(describe(&e), UPDATE);
        drop(silent);
    }

    /// The host gives up on the ack at most `ACK_WAIT` after the grace, counted from the
    /// welcome; the joiner's wait for `done` starts later (at its ack) and must outlast it by a
    /// few beats, so it sees the host's abort or its absence instead of timing out first and
    /// keeping a network the host never stored.
    #[test]
    fn joiner_waits_for_done_longer_than_the_host_waits_for_the_ack() {
        assert!(
            DONE_WAIT >= ACK_WAIT + 3 * BEAT,
            "{DONE_WAIT:?} vs {ACK_WAIT:?}"
        );
    }

    /// Transports of a completed XX handshake between `a` (initiator) and `b`.
    fn transports(a: &NodeKey, b: &NodeKey) -> (TransportState, TransportState) {
        let secret = [7u8; 16];
        let mut i = xx_state(true, a, &secret).unwrap();
        let mut r = xx_state(false, b, &secret).unwrap();
        let (mut m, mut p) = (vec![0u8; BUF], vec![0u8; BUF]);
        let n = i.write_message(&[], &mut m).unwrap();
        r.read_message(&m[..n], &mut p).unwrap();
        let n = r.write_message(&[], &mut m).unwrap();
        i.read_message(&m[..n], &mut p).unwrap();
        let n = i.write_message(&[], &mut m).unwrap();
        r.read_message(&m[..n], &mut p).unwrap();
        (
            i.into_transport_mode().unwrap(),
            r.into_transport_mode().unwrap(),
        )
    }

    /// A sealed message that opens but is not a pairing message ends the pairing as an invalid
    /// answer (only a copy that does not open is ignored).
    #[tokio::test]
    async fn a_sealed_message_that_is_not_json_is_a_bad_answer() {
        let url = relay_url().await;
        let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
        let token = PairingToken::generate(ka.node_id());
        let ra = RelayHandle::connect(relay_cfg(&url, &ka, &token));
        let rb = RelayHandle::connect(relay_cfg(&url, &kb, &token));
        ra.wait_online(Duration::from_secs(5)).await.unwrap();
        rb.wait_online(Duration::from_secs(5)).await.unwrap();
        let (mut ta, tb) = transports(&ka, &kb);
        let mut ch = Chan::new(
            rb,
            tb,
            ka.node_id(),
            Instant::now() + Duration::from_secs(30),
            false,
        );
        let mut out = vec![0u8; 64];
        let n = ta.write_message(b"not json", &mut out).unwrap();
        ra.send(kb.node_id(), frame(K_DATA, &out[..n]))
            .await
            .unwrap();
        let e = ch
            .recv(Instant::now() + Duration::from_secs(3))
            .await
            .err()
            .unwrap();
        assert_eq!(describe(&e), BAD_ANSWER);
    }
}
