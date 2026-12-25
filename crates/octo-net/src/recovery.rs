//! Recovery over the relay (network v2): a device that knows only the recovery phrase gets into
//! its network through any member that is online.
//!
//! Every member that holds a member certificate listens on the recovery address
//! `BLAKE2s("octo-recover-net-v1" || recovery key)` (a relay network id, with the listen flag).
//! The recovering device (seeker) joins that address with its own node key and sends `ping` to
//! any listener; each answers `pong`, and the seeker tries them one at a time: Noise `XX`
//! (prologue `"octo-recover-v1" || recovery key`), msg2 payload `{net, net_sig, cert, name}`
//! from the listener. The seeker goes on only if `net_sig` is the recovery key's signature
//! naming `net` (made with the words, so a device that held only the master key cannot name
//! another network) and `cert` certifies the listener's static key as a member of `net` under
//! the certificate key of its phrase; its msg3 payload is its admission for `net`, for its own
//! static key. The listener admits it (`Membership::admit`) and answers, sealed,
//! `welcome {members, network_key}` or `refused`. A device that is already in by the same
//! admission (its answer was lost) gets the welcome again. A refusal or silence of one listener
//! does not end the search: the others are tried until the deadline.
//!
//! The listener is only a way in: a removed device that held the master key can still sign
//! certificates (until the phrase is replaced). The seeker sends it nothing but the admission,
//! checks that the network key belongs to the named network, and keeps the listener as a guest
//! that decides nothing; the members' own decision logs say the rest once it is in.
//! Frames: `[1][kind][bytes]`, kind 0x30 ping (to any), 0x31 pong, 0x32 msg1, 0x33 msg2,
//! 0x34 msg3, 0x35 transport (JSON).
use crate::admission::{Admission, verify_cert, verify_net};
use crate::error::{NetError, Result};
use crate::identity::{NodeId, NodeKey};
use crate::membership::{
    Change, MAX_AHEAD_MS, Member, MemberState, Membership, NetworkKey, network_id_of,
    valid_display_name,
};
use crate::relay_client::{
    ERR_NO_LISTENER, ERR_PEER_UNAVAILABLE, Event, RelayClientConfig, RelayHandle,
};
use crate::{NOISE_MAX, XX_PARAMS};
use blake2::{Blake2s256, Digest};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use snow::{Builder, HandshakeState, TransportState};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::time::Instant;
use zeroize::Zeroizing;

const VERSION: u8 = 1;
const K_PING: u8 = 0x30;
const K_PONG: u8 = 0x31;
const K_HS1: u8 = 0x32;
const K_HS2: u8 = 0x33;
const K_HS3: u8 = 0x34;
const K_DATA: u8 = 0x35;
/// How long the seeker gathers `pong`s after a `ping`.
const GATHER: Duration = Duration::from_millis(500);
/// How long the seeker waits for each answer of a listener it is trying.
const STEP_WAIT: Duration = Duration::from_secs(5);
/// Pause before the next `ping` when nobody (new) answered.
const RETRY: Duration = Duration::from_millis(500);
/// Attempts per listener that does not answer in time.
const MAX_TRIES: u8 = 3;
/// How long a listener keeps a handshake it got no msg3 for.
const PENDING_TTL: Duration = Duration::from_secs(30);
/// Handshakes a listener keeps in flight at once.
const MAX_PENDING: usize = 8;
/// Why a recovery was refused (shown to the user).
pub const REFUSED: &str = "The network did not take this recovery phrase";

/// The relay address members listen on for devices recovering with the phrase of `recovery`.
pub fn recover_net_id(recovery: &[u8; 32]) -> [u8; 32] {
    let mut d = Blake2s256::new();
    d.update(b"octo-recover-net-v1");
    d.update(recovery);
    d.finalize().into()
}

fn xx(initiator: bool, key: &NodeKey, recovery: &[u8; 32]) -> Result<HandshakeState> {
    let pro = [b"octo-recover-v1".as_slice(), recovery].concat();
    let b = Builder::new(XX_PARAMS.parse()?)
        .local_private_key(key.secret())?
        .prologue(&pro)?;
    Ok(if initiator {
        b.build_initiator()?
    } else {
        b.build_responder()?
    })
}

fn frame(kind: u8, body: &[u8]) -> Vec<u8> {
    let mut f = vec![VERSION, kind];
    f.extend_from_slice(body);
    f
}

/// The listener's msg2 payload.
#[derive(Serialize, Deserialize)]
struct Hello {
    /// Network id (hex).
    net: String,
    /// The recovery key's signature naming `net` (hex).
    net_sig: String,
    /// Member certificate of the listener's key for `net` (hex).
    cert: String,
    name: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Reply {
    Welcome {
        members: Vec<Member>,
        network_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network_name: Option<String>,
        /// When and by whom the phrase in force here was made (the recovery key's decision).
        phrase_ts: u64,
        phrase_by: NodeId,
    },
    Refused,
}

fn unhex<const N: usize>(s: &str) -> Result<[u8; N]> {
    HEXLOWER
        .decode(s.as_bytes())
        .map_err(|_| NetError::Malformed)?
        .try_into()
        .map_err(|_| NetError::Malformed)
}

fn remote_static(hs: &HandshakeState) -> Result<[u8; 32]> {
    hs.get_remote_static()
        .and_then(|k| k.try_into().ok())
        .ok_or(NetError::Malformed)
}

// ------------------------------------------------------------------------------- listener

/// What a listener made of one frame.
#[derive(Default)]
pub struct Heard {
    /// Frame to send back to the sender.
    pub reply: Option<Vec<u8>>,
    /// An admission it took (this device's membership changed): pass it on to the members.
    pub admitted: Option<Admission>,
}

/// A handshake waiting for its msg3, with when it started.
type Pending = (Box<HandshakeState>, Instant);

/// A member's side: answers devices that prove the phrase on the recovery address.
pub struct Listener {
    key: NodeKey,
    cert: [u8; 64],
    net_sig: [u8; 64],
    name: String,
    network_name: Option<String>,
    pending: HashMap<NodeId, Pending>,
}

impl Listener {
    /// `cert` certifies `key` as a member of the network it answers for; `net_sig` is the
    /// recovery key's signature naming that network (`admission::net_message`).
    pub fn new(key: NodeKey, cert: [u8; 64], net_sig: [u8; 64], name: &str) -> Self {
        Self {
            key,
            cert,
            net_sig,
            name: name.to_owned(),
            network_name: None,
            pending: HashMap::new(),
        }
    }

    /// The name of the network sent with a welcome.
    pub fn set_network_name(&mut self, name: Option<String>) {
        self.network_name = name;
    }

    /// Handles one frame from `from` on the recovery address. Anything it does not expect is
    /// ignored (no answer).
    pub fn recv(
        &mut self,
        membership: &mut Membership,
        from: NodeId,
        payload: &[u8],
        now_ms: u64,
    ) -> Heard {
        let now = Instant::now();
        self.pending
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < PENDING_TTL);
        let Some(recovery) = membership.recovery().map(|r| r.key) else {
            return Heard::default();
        };
        let [VERSION, kind, body @ ..] = payload else {
            return Heard::default();
        };
        let reply = match *kind {
            K_PING => Some(frame(K_PONG, &[])),
            K_HS1 => self.hello(membership, from, &recovery, body, now),
            K_HS3 => match self.pending.remove(&from) {
                Some((hs, _)) => return self.admit(membership, from, *hs, body, now_ms),
                None => None,
            },
            _ => None,
        };
        Heard {
            reply,
            admitted: None,
        }
    }

    fn hello(
        &mut self,
        membership: &Membership,
        from: NodeId,
        recovery: &[u8; 32],
        body: &[u8],
        now: Instant,
    ) -> Option<Vec<u8>> {
        let mut hs = xx(false, &self.key, recovery).ok()?;
        let mut buf = vec![0u8; NOISE_MAX];
        hs.read_message(body, &mut buf).ok()?;
        // Full: the oldest goes (a real device answers within a round trip, so filling the
        // slots keeps nobody out unless it never stops).
        if self.pending.len() >= MAX_PENDING
            && !self.pending.contains_key(&from)
            && let Some(old) = self
                .pending
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(k, _)| *k)
        {
            self.pending.remove(&old);
        }
        let hello = Hello {
            net: HEXLOWER.encode(&membership.network_id()),
            net_sig: HEXLOWER.encode(&self.net_sig),
            cert: HEXLOWER.encode(&self.cert),
            name: self.name.clone(),
        };
        let payload = serde_json::to_vec(&hello).ok()?;
        let n = hs.write_message(&payload, &mut buf).ok()?;
        self.pending.insert(from, (Box::new(hs), now));
        Some(frame(K_HS2, &buf[..n]))
    }

    fn admit(
        &mut self,
        membership: &mut Membership,
        from: NodeId,
        mut hs: HandshakeState,
        body: &[u8],
        now_ms: u64,
    ) -> Heard {
        let mut buf = Zeroizing::new(vec![0u8; NOISE_MAX]);
        let Ok(n) = hs.read_message(body, &mut buf) else {
            return Heard::default();
        };
        let (Ok(peer), Ok(a)) = (
            remote_static(&hs),
            serde_json::from_slice::<Admission>(&buf[..n]),
        ) else {
            return Heard::default();
        };
        let Ok(mut t) = hs.into_transport_mode() else {
            return Heard::default();
        };
        let mut admitted = None;
        let welcome = a.pubkey == peer
            && NodeId::from_pubkey(&peer) == from
            && match membership.admit(&a, now_ms) {
                Ok(true) => {
                    admitted = Some(a);
                    true
                }
                // Already in by this phrase (its answer was lost): tell it again.
                Ok(false) => Self::already_in(membership, &a),
                Err(_) => false,
            };
        let made = membership.recovery().map(|r| (r.ts, r.by));
        let reply = if let (true, Some((phrase_ts, phrase_by))) = (welcome, made) {
            let id = NodeId::from_pubkey(&peer);
            Reply::Welcome {
                members: membership
                    .members()
                    .iter()
                    .filter(|m| m.node_id != id)
                    .cloned()
                    .map(|mut m| {
                        m.agents = false;
                        m
                    })
                    .collect(),
                network_key: HEXLOWER.encode(membership.network_key().as_bytes()),
                network_name: self.network_name.clone(),
                phrase_ts,
                phrase_by,
            }
        } else {
            Reply::Refused
        };
        // A welcome too large for one message (hundreds of members) is a refusal, not silence.
        let reply = seal(&mut t, &reply).or_else(|_| seal(&mut t, &Reply::Refused));
        Heard {
            reply: reply.ok(),
            admitted,
        }
    }

    fn already_in(membership: &Membership, a: &Admission) -> bool {
        let Some(rec) = membership.recovery() else {
            return false;
        };
        let id = NodeId::from_pubkey(&a.pubkey);
        a.verify(&rec.key, &membership.network_id())
            && membership
                .get(&id)
                .is_some_and(|m| m.pubkey == a.pubkey && m.in_private() && m.manages)
            && membership
                .change_of(&id)
                .is_some_and(|c| c.state == MemberState::Full && c.by == id && c.ts == a.ts)
    }
}

fn seal(t: &mut TransportState, r: &Reply) -> Result<Vec<u8>> {
    let json = Zeroizing::new(serde_json::to_vec(r)?);
    if json.len() > NOISE_MAX - 16 {
        return Err(NetError::TooLarge);
    }
    let mut out = vec![0u8; json.len() + 16];
    let n = t.write_message(&json, &mut out)?;
    Ok(frame(K_DATA, &out[..n]))
}

// --------------------------------------------------------------------------------- seeker

/// The network a recovering device got into.
#[derive(Debug)]
pub struct Recovered {
    pub network_key: NetworkKey,
    /// The members as the listener listed them, and the listener itself as a guest.
    pub members: Vec<Member>,
    /// The member that let this device in.
    pub listener: NodeId,
    pub network_name: Option<String>,
    /// When and by whom the phrase in force was made, as the listener has it on record: the
    /// master key from the words is dated so, and no older key outranks it.
    pub phrase_made: (u64, NodeId),
    own: Change,
}

impl Recovered {
    pub fn network_id(&self) -> [u8; 32] {
        network_id_of(&self.network_key)
    }

    /// This device's own decision: full, dated and made by its admission.
    pub fn own_change(&self) -> &Change {
        &self.own
    }

    /// Makes it this device's network (the old one's state is gone).
    pub fn adopt(self, membership: &mut Membership) -> Result<()> {
        membership.adopt(self.network_key, self.members, self.own)
    }
}

enum Attempt {
    Done(Box<Recovered>),
    /// The listener refused the admission (it may be a removed device, or failed to save it):
    /// try the others.
    Refused,
    /// No answer in time: may be tried again.
    Silent,
    /// Not a certified member, or a broken answer: not tried again.
    Skip,
}

/// Finds a member on the recovery address of `recovery` and gets in. `cert_key` is the
/// certificate key of the phrase; `admission(net)` signs this device's admission for the
/// network a certified member answers for. Gives up after `wait` (`Timeout`).
pub async fn seek<F>(
    relay_url: &str,
    key: &NodeKey,
    recovery: &[u8; 32],
    cert_key: &[u8; 32],
    admission: F,
    wait: Duration,
) -> Result<Recovered>
where
    F: Fn(&[u8; 32]) -> Admission + Sync,
{
    let deadline = Instant::now() + wait;
    let mut relay = RelayHandle::connect(RelayClientConfig {
        url: relay_url.to_owned(),
        key: key.clone(),
        network_id: recover_net_id(recovery),
        backoff_base: Duration::from_millis(250),
        backoff_max: Duration::from_secs(2),
        listen: false,
    });
    let r = seek_on(&mut relay, key, recovery, cert_key, &admission, deadline).await;
    relay.shutdown().await;
    r
}

async fn seek_on(
    relay: &mut RelayHandle,
    key: &NodeKey,
    recovery: &[u8; 32],
    cert_key: &[u8; 32],
    admission: &(dyn Fn(&[u8; 32]) -> Admission + Sync),
    deadline: Instant,
) -> Result<Recovered> {
    // Attempts per listener so far; `MAX_TRIES` once it is not to be tried again.
    let mut tries: HashMap<NodeId, u8> = HashMap::new();
    let mut refused = false;
    loop {
        if Instant::now() >= deadline {
            return Err(if refused {
                NetError::Pairing(REFUSED.into())
            } else {
                NetError::Timeout
            });
        }
        let mut found = Vec::new();
        if relay.send(NodeId::ANY, frame(K_PING, &[])).await.is_ok() {
            let until = deadline.min(Instant::now() + GATHER);
            while let Ok(Some(ev)) = tokio::time::timeout_at(until, relay.recv()).await {
                match ev {
                    Event::Frame { from, payload }
                        if payload == [VERSION, K_PONG]
                            && tries.get(&from).is_none_or(|n| *n < MAX_TRIES)
                            && !found.contains(&from) =>
                    {
                        found.push(from);
                    }
                    Event::RelayError(ERR_NO_LISTENER) => break,
                    _ => {}
                }
            }
        }
        for peer in found {
            let n = tries.entry(peer).or_insert(0);
            match attempt(relay, key, recovery, cert_key, admission, peer, deadline).await {
                Attempt::Done(r) => return Ok(*r),
                Attempt::Silent => *n += 1,
                Attempt::Refused => {
                    refused = true;
                    *n = MAX_TRIES;
                }
                Attempt::Skip => *n = MAX_TRIES,
            }
        }
        tokio::time::sleep_until(deadline.min(Instant::now() + RETRY)).await;
    }
}

/// Next frame of `kind` from `peer` before `until`.
async fn next_from(
    relay: &mut RelayHandle,
    peer: NodeId,
    kind: u8,
    until: Instant,
) -> Option<Vec<u8>> {
    while let Ok(Some(ev)) = tokio::time::timeout_at(until, relay.recv()).await {
        match ev {
            Event::Frame { from, payload } if from == peer => {
                if let [VERSION, k, body @ ..] = payload.as_slice()
                    && *k == kind
                {
                    return Some(body.to_vec());
                }
            }
            // Only one listener is being talked to: it is gone.
            Event::RelayError(ERR_PEER_UNAVAILABLE) => return None,
            _ => {}
        }
    }
    None
}

async fn attempt(
    relay: &mut RelayHandle,
    key: &NodeKey,
    recovery: &[u8; 32],
    cert_key: &[u8; 32],
    admission: &(dyn Fn(&[u8; 32]) -> Admission + Sync),
    peer: NodeId,
    deadline: Instant,
) -> Attempt {
    match exchange(relay, key, recovery, cert_key, admission, peer, deadline).await {
        Ok(Some(r)) => Attempt::Done(Box::new(r)),
        Ok(None) => Attempt::Refused,
        Err(NetError::Timeout | NetError::Offline) => Attempt::Silent,
        Err(_) => Attempt::Skip,
    }
}

/// `None`: refused.
async fn exchange(
    relay: &mut RelayHandle,
    key: &NodeKey,
    recovery: &[u8; 32],
    cert_key: &[u8; 32],
    admission: &(dyn Fn(&[u8; 32]) -> Admission + Sync),
    peer: NodeId,
    deadline: Instant,
) -> Result<Option<Recovered>> {
    let mut hs = xx(true, key, recovery)?;
    let mut buf = Zeroizing::new(vec![0u8; NOISE_MAX]);
    let n = hs.write_message(&[], &mut buf)?;
    relay.send(peer, frame(K_HS1, &buf[..n])).await?;
    let until = deadline.min(Instant::now() + STEP_WAIT);
    let body = next_from(relay, peer, K_HS2, until)
        .await
        .ok_or(NetError::Timeout)?;
    let n = hs.read_message(&body, &mut buf)?;
    let peer_pub = remote_static(&hs)?;
    if NodeId::from_pubkey(&peer_pub) != peer {
        return Err(NetError::Malformed);
    }
    let hello: Hello = serde_json::from_slice(&buf[..n])?;
    let net: [u8; 32] = unhex(&hello.net)?;
    let net_sig: [u8; 64] = unhex(&hello.net_sig)?;
    let cert: [u8; 64] = unhex(&hello.cert)?;
    // Only a certified member of the network the phrase names hears anything from this device.
    if !verify_net(recovery, &net, &net_sig)
        || !verify_cert(cert_key, &net, &peer_pub, &cert)
        || !valid_display_name(&hello.name)
    {
        return Err(NetError::NotMember);
    }
    let a = admission(&net);
    let payload = serde_json::to_vec(&a)?;
    let n = hs.write_message(&payload, &mut buf)?;
    relay.send(peer, frame(K_HS3, &buf[..n])).await?;
    let mut t = hs.into_transport_mode()?;
    let until = deadline.min(Instant::now() + STEP_WAIT);
    let body = next_from(relay, peer, K_DATA, until)
        .await
        .ok_or(NetError::Timeout)?;
    let n = t.read_message(&body, &mut buf)?;
    let (members, network_key, network_name, phrase_made) = match serde_json::from_slice(&buf[..n])?
    {
        Reply::Welcome {
            members,
            network_key,
            network_name,
            phrase_ts,
            phrase_by,
        } => (members, network_key, network_name, (phrase_ts, phrase_by)),
        Reply::Refused => return Ok(None),
    };
    // Dated ahead of this clock, it would keep a later phrase from replacing it here.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0);
    if phrase_made.0 > now.saturating_add(MAX_AHEAD_MS) {
        return Err(NetError::Malformed);
    }
    let network_key = NetworkKey::from_bytes(unhex(&network_key)?);
    if network_id_of(&network_key) != net {
        return Err(NetError::Malformed);
    }
    let own = key.node_id();
    let mut seen = HashSet::from([own, peer]);
    let mut list = Vec::with_capacity(members.len() + 1);
    for mut m in members {
        m.validate()?;
        m.agents = false;
        if seen.insert(m.node_id) {
            list.push(m);
        }
    }
    // A guest until the members' decisions say otherwise: being reached gives it no say.
    list.push(Member::new(peer_pub, &hello.name));
    Ok(Some(Recovered {
        network_key,
        members: list,
        listener: peer,
        network_name: network_name.filter(|n| !n.trim().is_empty() && valid_display_name(n)),
        phrase_made,
        own: Change {
            node_id: own,
            state: MemberState::Full,
            stores: false,
            stores_ts: None,
            ts: a.ts,
            by: own,
        },
    }))
}
