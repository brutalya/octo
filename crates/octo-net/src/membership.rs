//! Network membership: the list of paired nodes plus the 32-byte network key.
use crate::access::{Action, Caller, PrivateAccess, authorize};
use crate::admission::Admission;
use crate::error::{NetError, Result};
use crate::identity::{NodeId, create_private};
use blake2::{Blake2s256, Digest};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const NETWORK_ID_DOMAIN: &[u8] = b"octo-net-id-v1";

/// How far ahead of this device's clock a dated decision from elsewhere may be (one day): the
/// recovery key, a recovery admission.
pub const MAX_AHEAD_MS: u64 = 24 * 60 * 60 * 1000;
/// Longest display name, in characters.
pub const MAX_NAME_CHARS: usize = 64;

/// A display name is at most 64 characters and has no control characters.
pub fn valid_display_name(s: &str) -> bool {
    s.chars().count() <= MAX_NAME_CHARS && !s.chars().any(char::is_control)
}

/// Shared secret of a network (used for 4b sync). Zeroized on drop; Debug is redacted.
#[derive(Clone)]
pub struct NetworkKey(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for NetworkKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NetworkKey(..)")
    }
}

impl NetworkKey {
    pub fn generate() -> Self {
        let mut k = Zeroizing::new([0u8; 32]);
        rand::fill(&mut k[..]);
        Self(k)
    }

    pub fn from_bytes(b: [u8; 32]) -> Self {
        Self(Zeroizing::new(b))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

/// Network-wide trust of a member. `Full` members may use the private space; `Public` members
/// only reach public data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    Full,
    #[default]
    Public,
}

/// `BLAKE2s("octo-net-id-v1" || network_key)`. One-way: the relay learns the id, not the key.
pub fn network_id_of(k: &NetworkKey) -> [u8; 32] {
    let mut h = Blake2s256::new();
    h.update(NETWORK_ID_DOMAIN);
    h.update(k.as_bytes());
    h.finalize().into()
}

/// A member of the network with its device properties (network v2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "MemberWire", into = "MemberWire")]
pub struct Member {
    pub node_id: NodeId,
    pub pubkey: [u8; 32],
    pub name: String,
    pub added_at: u64,
    /// Network-wide access to the Private space.
    pub private: PrivateAccess,
    /// Network-wide, apart from access: keeps sealed copies of the Private of the others.
    pub stores: bool,
    /// Network-wide: manages other devices (false: a managed device, it requests nothing).
    pub manages: bool,
    /// Local opinion of this node: may the member run CLI agents here. Never sent to or
    /// accepted from other nodes.
    pub agents: bool,
    /// When the member last renamed itself (its own clock, Unix ms; 0 = name from pairing).
    pub name_ts: u64,
}

/// A member as stored and sent. Records written before device properties carry only `trust`
/// (`full` = full Private access); records written now carry the properties and, for nodes
/// that only know `trust`, the trust they amount to.
///
/// Storage was an access level once: a device that stores without access is still written as
/// `private: "stores"`, which such nodes read; `stores` says it next to any access.
#[derive(Serialize, Deserialize)]
struct MemberWire {
    node_id: NodeId,
    #[serde(with = "hex32")]
    pubkey: [u8; 32],
    name: String,
    added_at: u64,
    #[serde(default)]
    trust: Trust,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    private: Option<WireLevel>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    stores: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manages: Option<bool>,
    #[serde(default)]
    agents: bool,
    #[serde(default)]
    name_ts: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireLevel {
    None,
    Stores,
    Full,
}

impl From<MemberWire> for Member {
    fn from(w: MemberWire) -> Self {
        let level = w.private.unwrap_or(match w.trust {
            Trust::Full => WireLevel::Full,
            Trust::Public => WireLevel::None,
        });
        Self {
            node_id: w.node_id,
            pubkey: w.pubkey,
            name: w.name,
            added_at: w.added_at,
            private: match level {
                WireLevel::Full => PrivateAccess::Full,
                WireLevel::None | WireLevel::Stores => PrivateAccess::None,
            },
            stores: w.stores || level == WireLevel::Stores,
            manages: w.manages.unwrap_or(true),
            agents: w.agents,
            name_ts: w.name_ts,
        }
    }
}

impl From<Member> for MemberWire {
    fn from(m: Member) -> Self {
        Self {
            trust: m.trust(),
            node_id: m.node_id,
            pubkey: m.pubkey,
            name: m.name,
            added_at: m.added_at,
            private: Some(match m.private {
                PrivateAccess::Full => WireLevel::Full,
                PrivateAccess::None if m.stores => WireLevel::Stores,
                PrivateAccess::None => WireLevel::None,
            }),
            stores: m.stores,
            manages: Some(m.manages),
            agents: m.agents,
            name_ts: m.name_ts,
        }
    }
}

impl Member {
    /// Whether this member holds and serves Private data (full Private access).
    pub fn in_private(&self) -> bool {
        self.private == PrivateAccess::Full
    }

    /// The trust level these properties amount to (what nodes before device properties and
    /// today's UI know): `full` only with full Private access.
    pub fn trust(&self) -> Trust {
        if self.private == PrivateAccess::Full {
            Trust::Full
        } else {
            Trust::Public
        }
    }

    /// Sets Private access from a trust level (`full` = full, `public` = none).
    pub fn set_trust(&mut self, trust: Trust) {
        self.private = access_for(trust.into());
    }

    /// This member as a caller here, with the local `agents` permission given.
    pub fn caller(&self, agents: bool) -> Caller {
        Caller {
            private: self.private,
            manages: self.manages,
            agents,
        }
    }

    pub fn new(pubkey: [u8; 32], name: &str) -> Self {
        let added_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            node_id: NodeId::from_pubkey(&pubkey),
            pubkey,
            name: name
                .chars()
                .filter(|c| !c.is_control())
                .take(MAX_NAME_CHARS)
                .collect(),
            added_at,
            private: PrivateAccess::None,
            stores: false,
            manages: true,
            agents: false,
            name_ts: 0,
        }
    }

    /// A member read from the wire is only valid if node_id really derives from pubkey.
    pub fn validate(&self) -> Result<()> {
        if NodeId::from_pubkey(&self.pubkey) != self.node_id || !valid_display_name(&self.name) {
            return Err(NetError::Malformed);
        }
        Ok(())
    }
}

mod hex32 {
    use data_encoding::HEXLOWER;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&HEXLOWER.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let s = String::deserialize(d)?;
        let v = HEXLOWER
            .decode(s.as_bytes())
            .map_err(serde::de::Error::custom)?;
        v.try_into()
            .map_err(|_| serde::de::Error::custom("expected 32 bytes"))
    }
}

/// A member's network-wide access, as last decided by a full member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemberState {
    Full,
    Public,
    Removed,
}

impl From<Trust> for MemberState {
    fn from(t: Trust) -> Self {
        match t {
            Trust::Full => Self::Full,
            Trust::Public => Self::Public,
        }
    }
}

/// What was decided about a member: its access (or removal), ordered by `(ts, by)`, and whether
/// it stores Private, ordered by its own time. The latest of each wins, so an older or replayed
/// decision changes nothing, and turning storage on or off never brings back an access taken
/// meanwhile.
///
/// A decision about access carries storage along at the same time, and so does one about the
/// storage of a device without access: `stores_ts` is left out then. Nodes up to 0.2.26 know
/// storage without access only (as a level) and pass on a decision without `stores` next to
/// `full`; of two copies with one time the one with `stores` wins.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub node_id: NodeId,
    pub state: MemberState,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stores: bool,
    /// When storage was decided, if not with the access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stores_ts: Option<u64>,
    /// Unix milliseconds on the device that made it.
    pub ts: u64,
    /// The device that made it.
    pub by: NodeId,
}

impl Change {
    fn order(&self) -> (u64, NodeId) {
        (self.ts, self.by)
    }

    fn storage_order(&self) -> (u64, bool) {
        (self.stores_ts.unwrap_or(self.ts), self.stores)
    }

    /// The later access and the later storage of the two.
    fn merged(&self, old: Option<&Change>) -> Change {
        let Some(old) = old else {
            return self.clone();
        };
        let access = if self.order() > old.order() {
            self
        } else {
            old
        };
        let (at, stores) = self.storage_order().max(old.storage_order());
        Change {
            node_id: access.node_id,
            state: access.state,
            stores,
            stores_ts: (at != access.ts).then_some(at),
            ts: access.ts,
            by: access.by,
        }
    }
}

/// The public recovery key of the network (network v2): derived from the recovery phrase, known
/// to every member so any of them can check a device that proves the phrase. `net_sig` is the
/// key's own signature naming this network (`admission::net_message`): a member answering a
/// recovering device shows it, so a device that was removed cannot pass a network it made up
/// as this one. `ts` and `by` are the master key's decision; a later one wins, on equal `ts`
/// the larger `by` (as text), the same order the master key follows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recovery {
    #[serde(with = "hex32")]
    pub key: [u8; 32],
    #[serde(with = "crate::admission::hex64")]
    pub net_sig: [u8; 64],
    pub ts: u64,
    pub by: NodeId,
}

impl Recovery {
    fn newer_than(&self, other: &Recovery) -> bool {
        (self.ts, self.by.to_string()) > (other.ts, other.by.to_string())
    }

    /// A real ed25519 public key (on the curve, not of small order) that named `network_id`.
    fn valid(&self, network_id: &[u8; 32]) -> bool {
        crate::admission::verify_net(&self.key, network_id, &self.net_sig)
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    network_key: String,
    members: Vec<Member>,
    /// Retired membership private key (before v2): read only to drop it from disk on load.
    #[serde(default, skip_serializing)]
    private_key: Option<serde::de::IgnoredAny>,
    /// Latest decision per member (network-wide trust).
    #[serde(default)]
    changes: Vec<Change>,
    /// Removed members (tombstones): their connects are answered with a `removed` notice.
    #[serde(default)]
    removed: Vec<Member>,
    /// Name of the device that removed this one from its last network.
    #[serde(default)]
    removed_by: Option<String>,
    /// This device's display name as last told to the members, and when it was set.
    #[serde(default)]
    own_name: Option<String>,
    #[serde(default)]
    own_name_ts: u64,
    /// The latest decision about this device itself, as a full member told it.
    #[serde(default)]
    own_state: Option<Change>,
    /// The network's public recovery key, once a recovery phrase was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<Recovery>,
    /// Admissions taken here, passed on to every member (see [`Membership::admissions`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    admissions: Vec<Admission>,
    /// This device's member certificate, as a full member issued it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cert: Option<Cert>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Cert(#[serde(with = "crate::admission::hex64")] [u8; 64]);

#[derive(Clone)]
pub struct Membership {
    path: Option<PathBuf>,
    key: NetworkKey,
    members: Vec<Member>,
    changes: Vec<Change>,
    removed: Vec<Member>,
    removed_by: Option<String>,
    own_name: Option<(String, u64)>,
    /// The latest decision about this device (a full member made it public, or full again).
    own_state: Option<Change>,
    recovery: Option<Recovery>,
    /// The latest admission taken per device (one entry per public key).
    admissions: Vec<Admission>,
    /// This device's member certificate (see [`Membership::set_cert`]).
    cert: Option<[u8; 64]>,
    /// This device's node id (not stored): decisions about it are its own state.
    me: Option<NodeId>,
}

fn decode_key(s: &str) -> Result<[u8; 32]> {
    HEXLOWER
        .decode(s.as_bytes())
        .map_err(|_| NetError::Malformed)?
        .try_into()
        .map_err(|_| NetError::Malformed)
}

/// Private access a decision grants (a removal leaves none).
fn access_for(state: MemberState) -> PrivateAccess {
    match state {
        MemberState::Full => PrivateAccess::Full,
        MemberState::Public | MemberState::Removed => PrivateAccess::None,
    }
}

impl Membership {
    fn fresh(path: Option<PathBuf>, key: NetworkKey) -> Self {
        Self {
            path,
            key,
            members: Vec::new(),
            changes: Vec::new(),
            removed: Vec::new(),
            removed_by: None,
            own_name: None,
            own_state: None,
            recovery: None,
            admissions: Vec::new(),
            cert: None,
            me: None,
        }
    }

    /// A guest that joined before device properties stored every member as public, so it would
    /// take decisions about itself from nobody. The device that let it in counts as full again,
    /// as a joiner stores it now. Only when no member is full. Returns whether it changed.
    fn repair_old_guest(&mut self) -> bool {
        let Some(by) = self
            .own_state
            .as_ref()
            .filter(|c| c.state == MemberState::Public)
            .map(|c| c.by)
        else {
            return false;
        };
        if self.members.iter().any(Member::in_private) {
            return false;
        }
        match self.members.iter_mut().find(|m| m.node_id == by) {
            Some(host) => {
                host.private = PrivateAccess::Full;
                true
            }
            None => false,
        }
    }

    /// In-memory store (tests, joiners before persistence is wired).
    pub fn ephemeral(key: NetworkKey) -> Self {
        Self::fresh(None, key)
    }

    /// Loads `path` (JSON, mode 0600) or creates a fresh single-node network.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(b) => {
                let b = Zeroizing::new(b);
                let s: Stored = serde_json::from_slice(&b)?;
                let k = decode_key(&s.network_key)?;
                for m in s.members.iter().chain(&s.removed) {
                    m.validate()?;
                }
                let legacy = serde_json::from_slice::<serde_json::Value>(&b)
                    .ok()
                    .and_then(|v| v.get("members")?.as_array().cloned())
                    .is_some_and(|a| a.iter().any(|m| m.get("private").is_none()));
                let mut m = Self {
                    path: Some(path.to_owned()),
                    key: NetworkKey::from_bytes(k),
                    members: s.members,
                    changes: s.changes,
                    removed: s.removed,
                    removed_by: s.removed_by,
                    own_name: s.own_name.map(|n| (n, s.own_name_ts)),
                    own_state: s.own_state,
                    recovery: s.recovery,
                    admissions: s.admissions,
                    cert: s.cert.map(|c| c.0),
                    me: None,
                };
                let repaired = legacy && m.repair_old_guest();
                if s.private_key.is_some() || repaired {
                    m.write(&m)?;
                }
                Ok(m)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let m = Self::fresh(Some(path.to_owned()), NetworkKey::generate());
                m.write(&m)?;
                Ok(m)
            }
            Err(e) => Err(e.into()),
        }
    }

    /// Persists `next` at this membership's path.
    fn write(&self, next: &Membership) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let stored = Stored {
            network_key: HEXLOWER.encode(next.key.as_bytes()),
            members: next.members.clone(),
            private_key: None,
            changes: next.changes.clone(),
            removed: next.removed.clone(),
            removed_by: next.removed_by.clone(),
            own_name: next.own_name.as_ref().map(|(n, _)| n.clone()),
            own_name_ts: next.own_name.as_ref().map_or(0, |(_, t)| *t),
            own_state: next.own_state.clone(),
            recovery: next.recovery.clone(),
            admissions: next.admissions.clone(),
            cert: next.cert.map(Cert),
        };
        let json = Zeroizing::new(serde_json::to_vec_pretty(&stored)?);
        // Write a private temp file, then rename over the target: atomic and never world-readable.
        let tmp = path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut f = create_private(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// Saves `next` first and only then makes it the live state: a failed save leaves memory
    /// untouched.
    fn commit(&mut self, mut next: Membership) -> Result<()> {
        next.path = self.path.clone();
        self.write(&next)?;
        *self = next;
        Ok(())
    }

    pub fn network_key(&self) -> &NetworkKey {
        &self.key
    }

    /// Changes a member's trust; false if there is no such member or nothing changed.
    pub fn set_trust(&mut self, id: &NodeId, trust: Trust) -> Result<bool> {
        let mut next = self.clone();
        let Some(m) = next.members.iter_mut().find(|m| &m.node_id == id) else {
            return Ok(false);
        };
        if m.trust() == trust {
            return Ok(false);
        }
        m.set_trust(trust);
        self.commit(next)?;
        Ok(true)
    }

    /// Changes the local `agents` permission; false if no such member or nothing changed.
    pub fn set_agents(&mut self, id: &NodeId, agents: bool) -> Result<bool> {
        let mut next = self.clone();
        let Some(m) = next.members.iter_mut().find(|m| &m.node_id == id) else {
            return Ok(false);
        };
        if m.agents == agents {
            return Ok(false);
        }
        m.agents = agents;
        self.commit(next)?;
        Ok(true)
    }

    pub fn trust_of(&self, id: &NodeId) -> Option<Trust> {
        self.get(id).map(Member::trust)
    }

    /// Whether member `id` is in Private (holds and serves Private data). A property of the
    /// member, for what this device sends to or takes from it; requests go through [`Self::may`].
    /// A guest (this device not in Private) serves and sends no Private to anyone (network v2
    /// rule 2), whatever access the network gives the member.
    pub fn in_private(&self, id: &NodeId) -> bool {
        !self.is_guest() && self.get(id).is_some_and(Member::in_private)
    }

    /// Members this device sends Private to and takes it from (share logs, keys, pulls,
    /// transfers): those in Private, none on a guest ([`Self::in_private`]).
    pub fn private_members(&self) -> impl Iterator<Item = &NodeId> {
        let guest = self.is_guest();
        self.members
            .iter()
            .filter(move |m| !guest && m.in_private())
            .map(|m| &m.node_id)
    }

    /// May member `id` tell this device what Private it holds (share logs and keys)? Taken by
    /// the member's properties also on a guest, so a device taken out of Private still hears
    /// that it left its units; serving and sending Private follow [`Self::may`].
    pub fn takes_private_ctl_from(&self, id: &NodeId) -> bool {
        self.get(id)
            .is_some_and(|m| authorize(m.caller(false), Action::ChangePrivate))
    }

    /// May member `id` do `action` (decided by [`authorize`]; agents count as not allowed,
    /// that permission is kept by each device for itself)? False for a non-member. On a guest
    /// no member reaches Private ([`Self::in_private`]); decisions still follow the member's
    /// properties.
    pub fn may(&self, id: &NodeId, action: Action) -> bool {
        if self.is_guest() && matches!(action, Action::ReadPrivate | Action::ChangePrivate) {
            return false;
        }
        self.get(id)
            .is_some_and(|m| authorize(m.caller(false), action))
    }

    pub fn network_id(&self) -> [u8; 32] {
        network_id_of(&self.key)
    }

    pub fn members(&self) -> &[Member] {
        &self.members
    }

    pub fn get(&self, id: &NodeId) -> Option<&Member> {
        self.members.iter().find(|m| &m.node_id == id)
    }

    /// Adds a member and persists. An existing node id is never overwritten: returns `false`.
    pub fn add(&mut self, m: Member) -> Result<bool> {
        if self.get(&m.node_id).is_some() {
            m.validate()?;
            return Ok(false);
        }
        self.put(m)?;
        Ok(true)
    }

    /// Adds or replaces by node id and persists (local decisions such as completing a pairing).
    /// A tombstone of that node is dropped: it is a member again.
    pub fn put(&mut self, m: Member) -> Result<()> {
        m.validate()?;
        let mut next = self.clone();
        next.members.retain(|x| x.node_id != m.node_id);
        next.removed.retain(|x| x.node_id != m.node_id);
        next.members.push(m);
        self.commit(next)
    }

    pub fn remove(&mut self, id: &NodeId) -> Result<bool> {
        if self.get(id).is_none() {
            return Ok(false);
        }
        let mut next = self.clone();
        next.members.retain(|m| &m.node_id != id);
        self.commit(next)?;
        Ok(true)
    }

    // ------------------------------------------------------------ network-wide trust

    /// Latest decisions, one per member.
    pub fn changes(&self) -> &[Change] {
        &self.changes
    }

    pub fn change_of(&self, id: &NodeId) -> Option<&Change> {
        self.changes.iter().find(|c| &c.node_id == id)
    }

    /// Removed members (tombstones).
    pub fn removed(&self) -> &[Member] {
        &self.removed
    }

    /// Whether `id` was removed from the network (and is not a member again).
    pub fn is_removed(&self, id: &NodeId) -> bool {
        self.removed.iter().any(|m| &m.node_id == id)
    }

    /// Static key an IK session with `id` must authenticate: a member's, or a removed member's
    /// (whose connect is answered only with a `removed` notice).
    pub fn session_key(&self, id: &NodeId) -> Option<[u8; 32]> {
        self.get(id)
            .or_else(|| self.removed.iter().find(|m| &m.node_id == id))
            .map(|m| m.pubkey)
    }

    /// A decision made on this device (`by` = this node) about the access of member `target` at
    /// `now_ms`; whether it stores Private stays (a removed device stores nothing). Its timestamp is later than the decision it replaces, whatever the clocks say. `None`
    /// when `target` is not a member.
    pub fn record_local(
        &mut self,
        by: NodeId,
        target: &NodeId,
        state: MemberState,
        now_ms: u64,
    ) -> Result<Option<Change>> {
        let Some(m) = self.get(target) else {
            return Ok(None);
        };
        let stores = m.stores && state != MemberState::Removed;
        self.record(by, target, state, stores, now_ms)
    }

    /// As [`Self::record_local`], for whether `target` stores Private; its access stays. With
    /// full access the decision on access stays the one on record, so that a later one this
    /// device has not heard of still wins. Without it there is nothing to give back, and the
    /// decision is a new one, which older nodes take too.
    pub fn record_storage(
        &mut self,
        by: NodeId,
        target: &NodeId,
        stores: bool,
        now_ms: u64,
    ) -> Result<Option<Change>> {
        let Some(m) = self.get(target) else {
            return Ok(None);
        };
        if !m.in_private() {
            return self.record(by, target, MemberState::Public, stores, now_ms);
        }
        let old = self.change_of(target);
        let after = old.map_or(0, |c| c.storage_order().0.max(c.ts).saturating_add(1));
        let change = Change {
            node_id: *target,
            state: MemberState::Full,
            stores,
            stores_ts: Some(now_ms.max(after)),
            ts: old.map_or(0, |c| c.ts),
            by: old.map_or(by, |c| c.by),
        };
        let mut next = self.clone();
        next.apply_state(&change);
        self.commit(next)?;
        Ok(Some(change))
    }

    /// Both at once: one decision about member `target`.
    pub fn record(
        &mut self,
        by: NodeId,
        target: &NodeId,
        state: MemberState,
        stores: bool,
        now_ms: u64,
    ) -> Result<Option<Change>> {
        if self.get(target).is_none() {
            return Ok(None);
        }
        let after = self
            .change_of(target)
            .map_or(0, |c| c.storage_order().0.max(c.ts).saturating_add(1));
        let change = Change {
            node_id: *target,
            state,
            stores,
            stores_ts: None,
            ts: now_ms.max(after),
            by,
        };
        let mut next = self.clone();
        next.apply_state(&change);
        self.commit(next)?;
        Ok(Some(change))
    }

    /// A decision received from member `from`. Taken only when `from` is a full member and the
    /// target is known here (member or removed; a removal is kept even for a device never seen
    /// here, so an older recovery admission of it heard later changes nothing). Access and
    /// storage count each on its own: only when newer than on record, and not when it raises
    /// the sender or its maker. Returns whether it changed a device seen here.
    pub fn apply_change(&mut self, from: &NodeId, c: &Change) -> Result<bool> {
        let id = &c.node_id;
        let seen = self.get(id).is_some() || self.is_removed(id);
        if !self.may(from, Action::Manage) || !(seen || c.state == MemberState::Removed) {
            return Ok(false);
        }
        let old = self.change_of(id);
        // Storage raises only a device without access; from full access to storage alone is a
        // demotion, which the demoted device may pass on. Its maker is told only by a decision
        // made with the access.
        let full = self.get(id).is_some_and(Member::in_private);
        let own = id == from || (c.stores_ts.is_none() && *id == c.by);
        let raises_access = c.state == MemberState::Full && (id == from || *id == c.by);
        let raises_storage = c.stores && !full && own;
        if c.stores_ts.is_none() && (raises_access || raises_storage) {
            return Ok(false); // one decision: refused as a whole
        }
        let access = !raises_access && old.is_none_or(|o| c.order() > o.order());
        let storage = !raises_storage && old.is_none_or(|o| c.storage_order() > o.storage_order());
        let next = match (access, storage) {
            (false, false) => return Ok(false),
            (true, true) => c.merged(old),
            (true, false) => Change {
                stores: old.is_some_and(|o| o.stores),
                stores_ts: Some(old.map_or(0, |o| o.storage_order().0)).filter(|t| *t != c.ts),
                ..c.clone()
            },
            (false, true) => {
                // Nothing on record: the access known here stays, as decided at no time.
                let state = match (seen, full) {
                    (_, true) => MemberState::Full,
                    (true, _) if self.is_removed(id) => MemberState::Removed,
                    _ => MemberState::Public,
                };
                Change {
                    state: old.map_or(state, |o| o.state),
                    ts: old.map_or(0, |o| o.ts),
                    by: old.map_or(*from, |o| o.by),
                    stores_ts: Some(c.storage_order().0),
                    ..c.clone()
                }
            }
        };
        let mut m = self.clone();
        m.apply_state(&next);
        self.commit(m)?;
        Ok(seen)
    }

    /// Records `c` and applies it to the member list (in memory only).
    fn apply_state(&mut self, c: &Change) {
        self.changes.retain(|x| x.node_id != c.node_id);
        self.changes.push(c.clone());
        let id = c.node_id;
        if c.state == MemberState::Removed {
            if let Some(pos) = self.members.iter().position(|m| m.node_id == id) {
                let m = self.members.remove(pos);
                self.removed.retain(|x| x.node_id != id);
                self.removed.push(m);
            }
            return;
        }
        if let Some(pos) = self.removed.iter().position(|m| m.node_id == id) {
            let m = self.removed.remove(pos);
            self.members.push(m);
        }
        if let Some(m) = self.members.iter_mut().find(|m| m.node_id == id) {
            m.private = access_for(c.state);
            m.stores = c.stores;
        }
    }

    /// Adds a member announced by full member `from`, with the decision that added it. A known
    /// member is never overwritten, and a node with a decision on record (e.g. removed) comes
    /// back only with a newer decision. Returns whether it was added.
    pub fn add_announced(&mut self, from: &NodeId, m: Member, c: Option<&Change>) -> Result<bool> {
        m.validate()?;
        if !self.may(from, Action::Manage) {
            return Err(NetError::NotMember);
        }
        if self.get(&m.node_id).is_some() || m.node_id == *from {
            return Ok(false);
        }
        let c = c.filter(|c| c.node_id == m.node_id && c.state != MemberState::Removed);
        // A device that let itself in (recovery) is believed only from its admission, checked
        // here against the phrase (`admit`): a member that took an admission of old words
        // (it missed a new phrase) cannot pass it on as a decision.
        if c.is_some_and(|c| c.by == c.node_id) {
            return Ok(false);
        }
        let old = self.change_of(&m.node_id);
        match (c, old.map(Change::order)) {
            (None, Some(_)) => return Ok(false),
            (Some(c), Some(old)) if c.order() <= old => return Ok(false),
            _ => {}
        }
        let c = c.map(|c| c.merged(old));
        let mut m = m;
        // Management is not the announcer's opinion: a new member manages.
        m.manages = true;
        let mut next = self.clone();
        next.removed.retain(|x| x.node_id != m.node_id);
        if let Some(c) = c {
            m.private = access_for(c.state);
            m.stores = c.stores;
            next.changes.retain(|x| x.node_id != c.node_id);
            next.changes.push(c);
        }
        next.members.push(m);
        self.commit(next)?;
        Ok(true)
    }

    /// Sets this device's node id, so decisions about it are taken as its own state.
    pub fn set_me(&mut self, id: NodeId) {
        self.me = Some(id);
    }

    /// Whether `id` is this device.
    pub fn is_me(&self, id: &NodeId) -> bool {
        self.me.as_ref() == Some(id)
    }

    /// The latest decision about this device, if a full member made one.
    pub fn own_state(&self) -> Option<&Change> {
        self.own_state.as_ref()
    }

    /// Whether this device stores the Private of the others (sealed), as last decided.
    pub fn stores_here(&self) -> bool {
        self.own_state.as_ref().is_some_and(|c| c.stores)
    }

    /// This device is a guest (`public`: no plaintext Private, though it may store it sealed)
    /// in the network as far as it knows: it decides nothing and may not add devices.
    pub fn is_guest(&self) -> bool {
        self.own_state
            .as_ref()
            .is_some_and(|c| c.state == MemberState::Public)
    }

    /// A decision about this device received from member `from` over its session. Taken only
    /// from a member that may manage (network v2 rule 5: a guest's decision changes nothing),
    /// as `full` or `public` (a removal comes as the `removed` notice), and only when newer
    /// than the one on record. Returns whether it was taken.
    pub fn apply_own(&mut self, from: &NodeId, c: &Change) -> Result<bool> {
        let own = c.merged(self.own_state.as_ref());
        let newer = self.own_state.as_ref() != Some(&own);
        if !self.may(from, Action::Manage)
            || !self.is_me(&c.node_id)
            || c.state == MemberState::Removed
            || !newer
        {
            return Ok(false);
        }
        let mut next = self.clone();
        next.own_state = Some(own);
        self.commit(next)?;
        Ok(true)
    }

    /// Name of the device that removed this one from its last network.
    pub fn removed_by(&self) -> Option<&str> {
        self.removed_by.as_deref()
    }

    pub fn set_removed_by(&mut self, name: Option<String>) -> Result<()> {
        let mut next = self.clone();
        next.removed_by = name;
        self.commit(next)
    }

    /// A copy that never writes to disk. Long protocol steps (pairing) run on it without holding
    /// the live membership, and their result is merged into the live one afterwards.
    pub fn detached(&self) -> Self {
        Self {
            path: None,
            ..self.clone()
        }
    }

    /// Takes network key and members from `other` (a pairing run on a detached
    /// copy), but only while this membership is still empty. Returns whether it did.
    pub fn adopt_from(&mut self, other: &Membership) -> Result<bool> {
        if !self.members.is_empty() {
            return Ok(false);
        }
        self.adopt_network(
            other.key.clone(),
            other.members.clone(),
            other.own_state.clone(),
        )?;
        Ok(true)
    }

    /// Leaves the network: no members and a new network key, persisted.
    pub fn reset(&mut self) -> Result<()> {
        let key = NetworkKey::generate();
        self.adopt_network(key, Vec::new(), None)
    }

    /// Replaces key and members (a joining node adopting the host's network); `own` is how
    /// the host let this device in.
    pub(crate) fn adopt(
        &mut self,
        key: NetworkKey,
        members: Vec<Member>,
        own: Change,
    ) -> Result<()> {
        self.adopt_network(key, members, Some(own))
    }

    /// A new network: the old one's decisions, tombstones and removal notice are gone (this
    /// device's own name stays).
    fn adopt_network(
        &mut self,
        key: NetworkKey,
        members: Vec<Member>,
        own_state: Option<Change>,
    ) -> Result<()> {
        self.commit(Self {
            path: None,
            key,
            members,
            changes: Vec::new(),
            removed: Vec::new(),
            removed_by: None,
            own_name: self.own_name.clone(),
            own_state,
            recovery: None,
            admissions: Vec::new(),
            cert: None,
            me: self.me,
        })
    }

    // ------------------------------------------------------------ recovery key

    /// The network's public recovery key, if a recovery phrase was made.
    pub fn recovery(&self) -> Option<&Recovery> {
        self.recovery.as_ref()
    }

    /// Takes the recovery key `r`. From this device itself (`from` is `None`: the key of the
    /// master key it holds) always, as the master key decides. From a member that may manage
    /// (guests take it too) only if later than the one on record; a device that holds the
    /// master key does not ask here. Only a valid key that named this network. Returns whether
    /// it changed.
    pub fn apply_recovery(&mut self, from: Option<&NodeId>, r: Recovery) -> Result<bool> {
        if !r.valid(&self.network_id()) || self.recovery.as_ref() == Some(&r) {
            return Ok(false);
        }
        if let Some(f) = from
            && (!self.may(f, Action::Manage)
                || self.recovery.as_ref().is_some_and(|h| !r.newer_than(h)))
        {
            return Ok(false);
        }
        let mut next = self.clone();
        next.recovery = Some(r);
        self.commit(next)?;
        Ok(true)
    }

    /// Lets in a device that proved the recovery phrase: `a` must be signed by the recovery
    /// key on record for this network. Any member takes it, guests too: the phrase is the
    /// authority, not the member that passes it on. The device becomes full and manages, as
    /// the decision `{full, a.ts, by: the device}`, so only an admission newer than the decision
    /// on record counts (a replay does not undo a later removal). An admission more than a day
    /// ahead of `now_ms` is refused: no removal made now could undo it. Returns whether it
    /// changed.
    pub fn admit(&mut self, a: &Admission, now_ms: u64) -> Result<bool> {
        if a.ts > now_ms.saturating_add(MAX_AHEAD_MS) {
            return Ok(false);
        }
        let Some(rec) = &self.recovery else {
            return Ok(false);
        };
        let member = a.member();
        let id = member.node_id;
        if !a.verify(&rec.key, &self.network_id()) || self.is_me(&id) {
            return Ok(false);
        }
        // On equal `ts` the larger `by` wins, as for every decision; a phrase holder can always
        // date a new admission later, so this decides nothing it could not.
        let c = Change {
            node_id: id,
            state: MemberState::Full,
            stores: false,
            stores_ts: None,
            ts: a.ts,
            by: id,
        };
        let old = self.change_of(&id);
        if old.is_some_and(|old| c.order() <= old.order()) {
            return Ok(false);
        }
        // The phrase gives access; whether the device stores stays as decided.
        let c = match old {
            Some(o) => Change {
                stores_ts: Some(0),
                ..c
            }
            .merged(Some(o)),
            None => c,
        };
        let mut next = self.clone();
        if next.get(&id).is_none() && !next.is_removed(&id) {
            next.members.push(member);
        }
        next.apply_state(&c);
        if let Some(m) = next.members.iter_mut().find(|m| m.node_id == id) {
            m.manages = true;
        }
        next.admissions.retain(|k| k.pubkey != a.pubkey);
        next.admissions.push(a.clone());
        let live: Vec<Admission> = next.admissions().into_iter().cloned().collect();
        next.admissions = live;
        self.commit(next)?;
        Ok(true)
    }

    /// This device's member certificate: lets it answer for the recovery phrase (a device
    /// that types only the words tells a member from a stranger by it).
    pub fn cert(&self) -> Option<&[u8; 64]> {
        self.cert.as_ref()
    }

    /// Takes this device's member certificate from `from`, a member that may manage (one that
    /// holds the master key; a device without it cannot check the certificate). A wrong one
    /// only makes recovering devices pass this one over. Returns whether it changed.
    pub fn set_cert(&mut self, from: &NodeId, cert: [u8; 64]) -> Result<bool> {
        if self.cert == Some(cert) || !self.may(from, Action::Manage) {
            return Ok(false);
        }
        let mut next = self.clone();
        next.cert = Some(cert);
        self.commit(next)?;
        Ok(true)
    }

    /// The admissions taken here that still decide their device (the decision on record is
    /// still theirs): every member is sent them, since a member does not take a device's
    /// raise of itself from the decision log. A later decision (a removal, a change of access)
    /// ends one: that decision travels in the log instead.
    pub fn admissions(&self) -> Vec<&Admission> {
        self.admissions
            .iter()
            .filter(|a| {
                let id = NodeId::from_pubkey(&a.pubkey);
                self.change_of(&id)
                    .is_some_and(|c| c.state == MemberState::Full && c.ts == a.ts && c.by == id)
            })
            .collect()
    }

    // ------------------------------------------------------------ display names

    /// This device's name as last told to the members, with when it was set.
    pub fn own_name(&self) -> Option<(&str, u64)> {
        self.own_name.as_ref().map(|(n, t)| (n.as_str(), *t))
    }

    /// Records this device's current name. Returns the new timestamp when it changed (later
    /// than the previous one, whatever the clock says), `None` when it is the same.
    pub fn set_own_name(&mut self, name: &str, now_ms: u64) -> Result<Option<u64>> {
        let after = match &self.own_name {
            Some((n, _)) if n == name => return Ok(None),
            Some((_, t)) => t.saturating_add(1),
            None => 0,
        };
        let ts = now_ms.max(after);
        let mut next = self.clone();
        next.own_name = Some((name.to_owned(), ts));
        self.commit(next)?;
        Ok(Some(ts))
    }

    /// Member `from` renamed itself (any member, only its own entry). Taken when the name is a
    /// valid display name and newer than the one on record. Returns whether it was taken.
    pub fn apply_name(&mut self, from: &NodeId, name: &str, ts: u64) -> Result<bool> {
        if !valid_display_name(name) {
            return Ok(false);
        }
        let mut next = self.clone();
        let Some(m) = next.members.iter_mut().find(|m| &m.node_id == from) else {
            return Ok(false);
        };
        if ts <= m.name_ts {
            return Ok(false);
        }
        m.name = name.to_owned();
        m.name_ts = ts;
        self.commit(next)?;
        Ok(true)
    }
}
