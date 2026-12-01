//! Network membership: the list of paired nodes plus the 32-byte network key.
use crate::error::{NetError, Result};
use crate::identity::{NodeId, create_private};
use blake2::{Blake2s256, Digest};
use data_encoding::HEXLOWER;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

const NETWORK_ID_DOMAIN: &[u8] = b"octo-net-id-v1";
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

/// Symmetric key of the private space (synced between full-trust members only). Same shape as
/// the network key; a distinct type so the two are never mixed up.
#[derive(Clone)]
pub struct PrivateKey(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for PrivateKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PrivateKey(..)")
    }
}

impl PrivateKey {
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

/// Network-wide trust of a member. `Full` members may use the private
/// space and hold the private key; `Public` members only reach public data.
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub node_id: NodeId,
    #[serde(with = "hex32")]
    pub pubkey: [u8; 32],
    pub name: String,
    pub added_at: u64,
    #[serde(default)]
    pub trust: Trust,
    /// Local opinion of this node: may the member run CLI agents here. Never sent to or
    /// accepted from other nodes.
    #[serde(default)]
    pub agents: bool,
    /// When the member last renamed itself (its own clock, Unix ms; 0 = name from pairing).
    #[serde(default)]
    pub name_ts: u64,
}

impl Member {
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
            trust: Trust::Public,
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

/// A member's network-wide state, as last decided by a full member.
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

/// One decision about a member's trust or membership. The latest per member wins, ordered by
/// `(ts, by)`: an older or replayed decision changes nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub node_id: NodeId,
    pub state: MemberState,
    /// Unix milliseconds on the device that made it.
    pub ts: u64,
    /// The device that made it.
    pub by: NodeId,
}

impl Change {
    fn order(&self) -> (u64, NodeId) {
        (self.ts, self.by)
    }
}

#[derive(Serialize, Deserialize)]
struct Stored {
    network_key: String,
    members: Vec<Member>,
    #[serde(default)]
    private_key: Option<String>,
    #[serde(default)]
    private_epoch: u64,
    #[serde(default)]
    private_minted: bool,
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
}

#[derive(Clone)]
pub struct Membership {
    path: Option<PathBuf>,
    key: NetworkKey,
    members: Vec<Member>,
    /// Private space key and its epoch; `None` on a node that is only public-trusted.
    private: Option<(u64, PrivateKey)>,
    /// This node made the current private key (created the network or rotated it).
    minted: bool,
    changes: Vec<Change>,
    removed: Vec<Member>,
    removed_by: Option<String>,
    own_name: Option<(String, u64)>,
    /// The latest decision about this device (a full member made it public, or full again).
    own_state: Option<Change>,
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

fn trust_for(state: MemberState) -> Trust {
    if state == MemberState::Full {
        Trust::Full
    } else {
        Trust::Public
    }
}

impl Membership {
    fn fresh(path: Option<PathBuf>, key: NetworkKey) -> Self {
        Self {
            path,
            key,
            members: Vec::new(),
            private: Some((1, PrivateKey::generate())),
            minted: true,
            changes: Vec::new(),
            removed: Vec::new(),
            removed_by: None,
            own_name: None,
            own_state: None,
            me: None,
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
                let private = match &s.private_key {
                    Some(p) => Some((s.private_epoch, PrivateKey::from_bytes(decode_key(p)?))),
                    None => None,
                };
                Ok(Self {
                    path: Some(path.to_owned()),
                    key: NetworkKey::from_bytes(k),
                    members: s.members,
                    private,
                    minted: s.private_minted,
                    changes: s.changes,
                    removed: s.removed,
                    removed_by: s.removed_by,
                    own_name: s.own_name.map(|n| (n, s.own_name_ts)),
                    own_state: s.own_state,
                    me: None,
                })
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
            private_key: next
                .private
                .as_ref()
                .map(|(_, k)| HEXLOWER.encode(k.as_bytes())),
            private_epoch: next.private.as_ref().map_or(0, |(e, _)| *e),
            private_minted: next.minted,
            changes: next.changes.clone(),
            removed: next.removed.clone(),
            removed_by: next.removed_by.clone(),
            own_name: next.own_name.as_ref().map(|(n, _)| n.clone()),
            own_name_ts: next.own_name.as_ref().map_or(0, |(_, t)| *t),
            own_state: next.own_state.clone(),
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

    /// Key of the private space; `None` when no full-trust member gave it to this node.
    pub fn private_key(&self) -> Option<&PrivateKey> {
        self.private.as_ref().map(|(_, k)| k)
    }

    /// Whether this node made the current private key.
    pub fn minted_private(&self) -> bool {
        self.minted && self.private.is_some()
    }

    /// Epoch of the private key (0 = none).
    pub fn private_epoch(&self) -> u64 {
        self.private.as_ref().map_or(0, |(e, _)| *e)
    }

    /// New random private key with the next epoch. `None` when this node holds no private key.
    pub fn rotate_private_key(&mut self) -> Result<Option<u64>> {
        let Some((e, _)) = &self.private else {
            return Ok(None);
        };
        let e = e + 1;
        let mut next = self.clone();
        next.private = Some((e, PrivateKey::generate()));
        next.minted = true;
        self.commit(next)?;
        Ok(Some(e))
    }

    /// Takes a key received from a full-trust member if its epoch is newer than ours.
    pub fn adopt_private(&mut self, epoch: u64, key: &PrivateKey) -> Result<bool> {
        if epoch <= self.private_epoch() {
            return Ok(false);
        }
        let mut next = self.clone();
        next.private = Some((epoch, key.clone()));
        next.minted = false;
        self.commit(next)?;
        Ok(true)
    }

    /// Changes a member's trust; false if there is no such member or nothing changed.
    pub fn set_trust(&mut self, id: &NodeId, trust: Trust) -> Result<bool> {
        let mut next = self.clone();
        let Some(m) = next.members.iter_mut().find(|m| &m.node_id == id) else {
            return Ok(false);
        };
        if m.trust == trust {
            return Ok(false);
        }
        m.trust = trust;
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
        self.get(id).map(|m| m.trust)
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

    /// A decision made on this device (`by` = this node) about member `target` at `now_ms`.
    /// Its timestamp is later than the decision it replaces, whatever the clocks say. `None`
    /// when `target` is not a member.
    pub fn record_local(
        &mut self,
        by: NodeId,
        target: &NodeId,
        state: MemberState,
        now_ms: u64,
    ) -> Result<Option<Change>> {
        if self.get(target).is_none() {
            return Ok(None);
        }
        let after = self.change_of(target).map_or(0, |c| c.ts.saturating_add(1));
        let change = Change {
            node_id: *target,
            state,
            ts: now_ms.max(after),
            by,
        };
        let mut next = self.clone();
        next.apply_state(&change);
        self.commit(next)?;
        Ok(Some(change))
    }

    /// A decision received from member `from`. Taken only when `from` is a full member, the
    /// target is known here (member or removed), it does not raise the sender's or the maker's
    /// own trust, and it is newer than the decision on record. Returns whether it was taken.
    pub fn apply_change(&mut self, from: &NodeId, c: &Change) -> Result<bool> {
        if self.trust_of(from) != Some(Trust::Full) || !self.accepts(c) {
            return Ok(false);
        }
        if c.state == MemberState::Full && (c.node_id == *from || c.node_id == c.by) {
            return Ok(false);
        }
        let mut next = self.clone();
        next.apply_state(c);
        self.commit(next)?;
        Ok(true)
    }

    /// Target known and `c` newer than the decision on record.
    fn accepts(&self, c: &Change) -> bool {
        let known = self.get(&c.node_id).is_some() || self.is_removed(&c.node_id);
        known
            && self
                .change_of(&c.node_id)
                .is_none_or(|old| c.order() > old.order())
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
            m.trust = trust_for(c.state);
        }
    }

    /// Adds a member announced by full member `from`, with the decision that added it. A known
    /// member is never overwritten, and a node with a decision on record (e.g. removed) comes
    /// back only with a newer decision. Returns whether it was added.
    pub fn add_announced(&mut self, from: &NodeId, m: Member, c: Option<&Change>) -> Result<bool> {
        m.validate()?;
        if self.trust_of(from) != Some(Trust::Full) {
            return Err(NetError::NotMember);
        }
        if self.get(&m.node_id).is_some() || m.node_id == *from {
            return Ok(false);
        }
        let c = c.filter(|c| c.node_id == m.node_id && c.state != MemberState::Removed);
        let recorded = self.change_of(&m.node_id).map(Change::order);
        match (c, recorded) {
            (None, Some(_)) => return Ok(false),
            (Some(c), Some(old)) if c.order() <= old => return Ok(false),
            _ => {}
        }
        let mut m = m;
        let mut next = self.clone();
        next.removed.retain(|x| x.node_id != m.node_id);
        if let Some(c) = c {
            m.trust = trust_for(c.state);
            next.changes.retain(|x| x.node_id != c.node_id);
            next.changes.push(c.clone());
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

    /// This device is a guest (`public`) in the network as far as it knows: it may not add
    /// devices.
    pub fn is_guest(&self) -> bool {
        self.own_state
            .as_ref()
            .is_some_and(|c| c.state == MemberState::Public)
    }

    /// A decision about this device received from member `from` over its session. Taken from
    /// any member (the own state only gates what this device offers, adding devices; full
    /// members still ignore announcements from guests), as `full` or `public` (a removal comes
    /// as the `removed` notice), and only when newer than the one on record. Returns whether
    /// it was taken.
    pub fn apply_own(&mut self, from: &NodeId, c: &Change) -> Result<bool> {
        let newer = self
            .own_state
            .as_ref()
            .is_none_or(|old| c.order() > old.order());
        if self.get(from).is_none()
            || !self.is_me(&c.node_id)
            || c.state == MemberState::Removed
            || !newer
        {
            return Ok(false);
        }
        let mut next = self.clone();
        next.own_state = Some(c.clone());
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

    /// Takes network key, members and private key from `other` (a pairing run on a detached
    /// copy), but only while this membership is still empty. Returns whether it did.
    pub fn adopt_from(&mut self, other: &Membership) -> Result<bool> {
        if !self.members.is_empty() {
            return Ok(false);
        }
        self.adopt_minted(
            other.key.clone(),
            other.members.clone(),
            other.private.clone(),
            other.minted,
            other.own_state.clone(),
        )?;
        Ok(true)
    }

    /// Leaves the network: no members, a new network key and a new private key, persisted.
    pub fn reset(&mut self) -> Result<()> {
        let key = NetworkKey::generate();
        let private = Some((1, PrivateKey::generate()));
        self.adopt_minted(key, Vec::new(), private, true, None)
    }

    /// Replaces key and members (a joining node adopting the host's network); `own` is how
    /// the host let this device in.
    pub(crate) fn adopt(
        &mut self,
        key: NetworkKey,
        members: Vec<Member>,
        private: Option<(u64, PrivateKey)>,
        own: Change,
    ) -> Result<()> {
        self.adopt_minted(key, members, private, false, Some(own))
    }

    /// A new network: the old one's decisions, tombstones and removal notice are gone (this
    /// device's own name stays).
    fn adopt_minted(
        &mut self,
        key: NetworkKey,
        members: Vec<Member>,
        private: Option<(u64, PrivateKey)>,
        minted: bool,
        own_state: Option<Change>,
    ) -> Result<()> {
        self.commit(Self {
            path: None,
            key,
            members,
            private,
            minted,
            changes: Vec::new(),
            removed: Vec::new(),
            removed_by: None,
            own_name: self.own_name.clone(),
            own_state,
            me: self.me,
        })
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
