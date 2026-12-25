//! Private shared folders and files ("share units"), see `docs/private-folders.md`.
//!
//! A unit has one member list (LWW records), entries with versions, and per-device holdings
//! (which version of each file a device physically holds). Nothing a device holds is ever
//! changed by another device: remote edits only add versions; the holder decides.
mod store;

pub use store::{Shares, Stored};

use crate::crypto::CryptoError;
use crate::files::{FileKind, FilesError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Version stamp `(ts, by)`: Unix ms on the device that made it, and that device.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Ver {
    pub ts: u64,
    pub by: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnitKind {
    Folder,
    File,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unit {
    pub id: String,
    pub kind: UnitKind,
    pub name: String,
    pub creator: String,
    pub created_ts: u64,
    /// Last rename of the unit (LWW).
    pub name_ver: Ver,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecState {
    Member,
    Left,
    Removed,
}

/// One decision about a device's membership in a unit; LWW by `(ts, by)` per device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemberRec {
    pub unit: String,
    pub node_id: String,
    pub state: RecState,
    pub ts: u64,
    pub by: String,
}

impl MemberRec {
    fn order(&self) -> (u64, &str) {
        (self.ts, &self.by)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub ver: Ver,
    /// The version it was made from (none for the first).
    pub parent: Option<Ver>,
    pub path: String,
    pub size: u64,
    pub modified: i64,
    /// BLAKE2s-256 hex of the content; empty for directories.
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub file_id: String,
    pub kind: FileKind,
    pub versions: Vec<Version>,
}

/// Which version of each entry a device holds. Written only by that device; newest `seq` wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Holding {
    pub node_id: String,
    pub seq: u64,
    pub files: BTreeMap<String, Ver>,
}

/// What a member serves to another member (sealed with the unit key).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub unit: Unit,
    pub entries: Vec<Entry>,
    pub members: Vec<MemberRec>,
    pub holdings: Vec<Holding>,
}

/// The unit record and its member records (`share_log` payload).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnitLog {
    pub unit: Unit,
    pub members: Vec<MemberRec>,
}

/// Unit key: 32 random bytes (hex), ordered by `(epoch, minter)`. `members` are the effective
/// members it was minted for: a key whose members include a device that is no longer one
/// (concurrent removals) is replaced (see `Index::stale_key`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnitKey {
    pub epoch: u64,
    pub minter: String,
    pub key: String,
    #[serde(default)]
    pub members: Vec<String>,
}

impl std::fmt::Debug for UnitKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "UnitKey({}, {}, ..)", self.epoch, self.minter)
    }
}

impl UnitKey {
    fn generate(epoch: u64, minter: &str, members: Vec<String>) -> Self {
        let mut k = [0u8; 32];
        rand::fill(&mut k[..]);
        Self {
            epoch,
            minter: minter.into(),
            key: hex(&k),
            members,
        }
    }

    fn order(&self) -> (u64, &str) {
        (self.epoch, &self.minter)
    }

    fn bytes(&self) -> Option<[u8; 32]> {
        unhex(&self.key)?.try_into().ok()
    }
}

/// What a change made here has to tell other devices: the unit log to `to` (effective
/// members), a redacted log (no name, only its own record) to each device in `notice` (one
/// that was removed or left), and the current unit key to `key_to`.
#[derive(Debug, Clone)]
pub struct Broadcast {
    pub log: UnitLog,
    pub to: Vec<String>,
    pub notice: Vec<(String, UnitLog)>,
    pub key: Option<UnitKey>,
    pub key_to: Vec<String>,
}

/// Result of a unit key received from another device.
#[derive(Debug, Default)]
pub struct KeyOutcome {
    pub adopted: bool,
    /// This device replaced a key that reached a device no longer a member.
    pub broadcast: Option<Broadcast>,
}

/// Result of applying a unit log or manifest from another device.
#[derive(Debug, Default)]
pub struct LogOutcome {
    /// This device became a member (the unit is new here or active again).
    pub joined: bool,
    /// This device left the unit (it keeps its held files as unshared Private files).
    pub departed: bool,
    /// Something to send (this device rotated the key: a leave, or a key that reached a
    /// device no longer a member; or it introduces itself to members added by others).
    pub broadcast: Option<Broadcast>,
    /// Devices to pull this unit from now (the sender, when it just became a member here;
    /// every member known when this device joined).
    pub pull: Vec<String>,
}

/// This device's view of the network, given by the node for every decision.
#[derive(Debug, Clone, Default)]
pub struct Peers {
    pub me: String,
    /// Devices that are `full` (in Private) for this device.
    pub full: HashSet<String>,
    pub online: HashSet<String>,
    /// Display names by node id.
    pub names: HashMap<String, String>,
}

impl Peers {
    pub fn is_full(&self, n: &str) -> bool {
        n == self.me || self.full.contains(n)
    }

    pub fn is_online(&self, n: &str) -> bool {
        n == self.me || self.online.contains(n)
    }

    pub fn name(&self, n: &str) -> String {
        self.names
            .get(n)
            .cloned()
            .unwrap_or_else(|| n.chars().take(8).collect())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct UnitView {
    pub id: String,
    pub kind: UnitKind,
    pub name: String,
    pub creator: String,
    pub members: Vec<String>,
    pub autosync: bool,
    pub mount: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Outdated {
    pub ver: Ver,
    pub by: String,
    /// Only the path changed (Apply / Keep instead of Update / Keep mine / Save as copy).
    pub renamed: bool,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Listed {
    pub file_id: String,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    pub modified: i64,
    pub holders: Vec<String>,
    pub here: bool,
    /// Some holder is online (else the entry is shown dimmed).
    pub online: bool,
    pub outdated: Option<Outdated>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct VersionView {
    pub ver: Ver,
    pub parent: Option<Ver>,
    pub path: String,
    pub size: u64,
    pub modified: i64,
    pub hash: String,
    pub holders: Vec<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Details {
    pub file_id: String,
    pub kind: FileKind,
    pub here: Option<Ver>,
    pub versions: Vec<VersionView>,
}

/// A version to bring to this device: from one of `holders` (online first), unless `local`
/// (its content is already here) or a directory (`hash` empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch {
    pub file_id: String,
    pub ver: Ver,
    pub hash: String,
    pub size: u64,
    pub holders: Vec<String>,
    pub local: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ShareError {
    #[error("not found")]
    NotFound,
    #[error("{0}")]
    Invalid(&'static str),
    #[error("{0}")]
    Conflict(&'static str),
    #[error("not a member of this share")]
    NotMember,
    #[error("share key mismatch")]
    Key,
    /// No device holding the content answered (all offline or unreachable).
    #[error("no device holding this file is online")]
    Offline,
    #[error(transparent)]
    Files(#[from] FilesError),
}

impl From<CryptoError> for ShareError {
    fn from(e: CryptoError) -> Self {
        Self::Files(e.into())
    }
}

impl From<crate::files::path::PathError> for ShareError {
    fn from(e: crate::files::path::PathError) -> Self {
        Self::Files(e.into())
    }
}

/// Per-device settings (never sent).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Local {
    #[serde(default)]
    autosync: bool,
    #[serde(default)]
    mount: String,
    /// File ids deleted here: autosync does not fetch them back.
    #[serde(default)]
    skip: BTreeSet<String>,
    /// Versions dismissed here with Keep mine / Keep.
    #[serde(default)]
    kept: BTreeSet<(String, Ver)>,
}

/// A held file kept as a Private file after leaving: where it goes and its blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Keep {
    path: String,
    hash: String,
}

/// Everything a device stores about one unit (encrypted at rest).
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Index {
    unit: Unit,
    #[serde(default)]
    members: Vec<MemberRec>,
    #[serde(default)]
    entries: Vec<Entry>,
    #[serde(default)]
    holdings: Vec<Holding>,
    #[serde(default)]
    key: Option<UnitKey>,
    #[serde(default)]
    local: Local,
    /// This device left: only the unit and member records are kept (catch-up for others).
    #[serde(default)]
    departed: bool,
    /// Highest key epoch seen for this unit (a rotation goes above it).
    #[serde(default)]
    epoch_seen: u64,
    /// Records about other devices that effective members hold but did not write (one per
    /// device, newest). Never taken or sent on their own: see `confirm`.
    #[serde(default)]
    vouched: Vec<MemberRec>,
    /// A device's own `member` record as that device presented it (one per device, newest).
    #[serde(default)]
    presented: Vec<MemberRec>,
    /// Files this device keeps from a unit it left, still to be written to the Private tree
    /// (their blobs stay until then; `Shares::finish_keeping`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keep: Vec<Keep>,
    /// Failed pulls from members only vouched for, by device (memory only; reset when a
    /// record about it changes).
    #[serde(skip)]
    refused: BTreeMap<String, u32>,
}

/// Most devices a unit keeps vouched or presented records for.
const MAX_PENDING: usize = 4096;

/// Pulls from a member only vouched for that may fail before it is left alone.
const MAX_REFUSED: u32 = 3;

/// Keeps `r` in `list` when it is newer than the one there for the same device. Returns
/// whether it did.
fn note(list: &mut Vec<MemberRec>, r: &MemberRec) -> bool {
    match list.iter().position(|x| x.node_id == r.node_id) {
        Some(i) if list[i].order() >= r.order() => false,
        Some(i) => {
            list[i] = r.clone();
            true
        }
        None if list.len() < MAX_PENDING => {
            list.push(r.clone());
            true
        }
        None => false,
    }
}

impl Index {
    fn rec(&self, node: &str) -> Option<&MemberRec> {
        self.members.iter().find(|r| r.node_id == node)
    }

    fn is_member(&self, node: &str) -> bool {
        self.rec(node).is_some_and(|r| r.state == RecState::Member)
    }

    /// Records in state `member` that are `full` here, sorted.
    fn effective(&self, p: &Peers) -> Vec<String> {
        let mut v: Vec<String> = self
            .members
            .iter()
            .filter(|r| r.state == RecState::Member && p.is_full(&r.node_id))
            .map(|r| r.node_id.clone())
            .collect();
        v.sort();
        v
    }

    fn is_effective(&self, node: &str, p: &Peers) -> bool {
        self.is_member(node) && p.is_full(node)
    }

    /// Takes `r` if it is acceptable and newer than the record on file. Returns whether it did.
    /// Records from other devices go through `take_rec` (author and time checks) first.
    fn put_rec(&mut self, r: &MemberRec) -> bool {
        let valid = r.unit == self.unit.id
            && valid_node(&r.node_id)
            && valid_node(&r.by)
            && r.ts <= max_ts()
            // nobody can add itself (the creator's first record aside), only a device itself
            // writes its `left`
            && !(r.state == RecState::Member
                && r.node_id == r.by
                && !(r.node_id == self.unit.creator && r.ts == self.unit.created_ts))
            && !(r.state == RecState::Left && r.by != r.node_id);
        if !valid {
            return false;
        }
        match self.members.iter_mut().find(|x| x.node_id == r.node_id) {
            Some(old) if old.order() >= r.order() => false,
            Some(old) => {
                *old = r.clone();
                true
            }
            None => {
                self.members.push(r.clone());
                true
            }
        }
    }

    /// A record from `from`: taken only when `from` wrote it (records are authenticated by the
    /// session of their author, never relayed) and is an effective member here.
    fn take_rec(&mut self, r: &MemberRec, from: &str, p: &Peers) -> bool {
        r.by == from && self.is_effective(from, p) && self.put_rec(r)
    }

    /// A device's own `member` record is taken when that device presented it itself (over its
    /// own session) and an effective member here holds the very same record: neither a
    /// relayed record nor a self-claim is enough alone. Returns whether it was taken.
    fn confirm(&mut self, node: &str) -> bool {
        let v = self.vouched.iter().find(|r| r.node_id == node);
        let mine = self.presented.iter().find(|r| r.node_id == node);
        match (v, mine) {
            (Some(v), Some(m)) if v == m && v.state == RecState::Member => {
                let r = v.clone();
                self.put_rec(&r)
            }
            _ => false,
        }
    }

    /// Notes `from`'s own `member` record from a log it sent, and takes it if confirmed.
    fn present(&mut self, members: &[MemberRec], from: &str) -> bool {
        let own = members.iter().find(|r| {
            r.node_id == from
                && r.state == RecState::Member
                && r.unit == self.unit.id
                && valid_node(&r.by)
                && r.ts <= max_ts()
        });
        match own {
            Some(r) => {
                if note(&mut self.presented, r) {
                    self.refused.remove(from);
                }
                self.confirm(from)
            }
            None => false,
        }
    }

    /// `node` is a member as far as an effective member here knows, not yet confirmed by
    /// itself (see `confirm`), and nothing here says otherwise.
    fn vouched_member(&self, node: &str, p: &Peers) -> bool {
        p.is_full(node)
            && self.rec(node).is_none()
            && self
                .vouched
                .iter()
                .any(|r| r.node_id == node && r.state == RecState::Member)
    }

    /// Takes what a log from `from` may change here: the records `from` wrote while it is an
    /// effective member, its own membership when confirmed; records it holds about others
    /// are only noted (`vouched`). Returns the records taken.
    fn take_log(&mut self, members: &[MemberRec], from: &str, p: &Peers) -> Vec<MemberRec> {
        let mut taken = vec![];
        if !p.is_full(from) {
            return taken;
        }
        if !self.is_effective(from, p) {
            let confirmed = self.present(members, from);
            self.prune();
            if !confirmed {
                return taken;
            }
            taken.extend(self.rec(from).cloned());
        }
        for r in members {
            if r.by == from {
                if self.take_rec(r, from, p) {
                    taken.push(r.clone());
                }
            } else if r.node_id != from
                && r.unit == self.unit.id
                && r.node_id != p.me
                && p.is_full(&r.node_id)
                && valid_node(&r.by)
                && r.ts <= max_ts()
                && self.is_effective(from, p)
            {
                if note(&mut self.vouched, r) {
                    self.refused.remove(&r.node_id);
                }
                if self.confirm(&r.node_id) {
                    taken.extend(self.rec(&r.node_id).cloned());
                }
            }
        }
        self.prune();
        taken
    }

    /// Drops vouched and presented records that the record on file is at least as new as.
    fn prune(&mut self) {
        let members = &self.members;
        let newer = |x: &MemberRec| {
            !members
                .iter()
                .any(|m| m.node_id == x.node_id && m.order() >= x.order())
        };
        self.vouched.retain(newer);
        self.presented.retain(newer);
    }

    /// Pulls from `node` are worth trying: an effective member, or one vouched for that has
    /// not refused too often since anything about it changed.
    fn pullable(&self, node: &str, p: &Peers) -> bool {
        self.is_effective(node, p)
            || (self.vouched_member(node, p)
                && self.refused.get(node).copied().unwrap_or(0) < MAX_REFUSED)
    }

    /// A record about `node` written here, later than the one it replaces.
    fn local_rec(&mut self, node: &str, state: RecState, me: &str) -> MemberRec {
        let after = self.rec(node).map_or(0, |r| r.ts.saturating_add(1));
        let r = MemberRec {
            unit: self.unit.id.clone(),
            node_id: node.into(),
            state,
            ts: now_u64().max(after),
            by: me.into(),
        };
        self.members.retain(|x| x.node_id != node);
        self.members.push(r.clone());
        r
    }

    fn log(&self) -> UnitLog {
        UnitLog {
            unit: self.unit.clone(),
            members: self.members.clone(),
        }
    }

    fn entry(&self, fid: &str) -> Option<&Entry> {
        self.entries.iter().find(|e| e.file_id == fid)
    }

    fn mine<'a>(&'a self, me: &str) -> Option<&'a BTreeMap<String, Ver>> {
        self.holdings
            .iter()
            .find(|h| h.node_id == me)
            .map(|h| &h.files)
    }

    /// The version of `fid` this device holds.
    fn held_here(&self, fid: &str, me: &str) -> Option<&Version> {
        let ver = self.mine(me)?.get(fid)?;
        version(self.entry(fid)?, ver)
    }

    /// Changes this device's holdings and bumps their `seq`.
    fn hold_mut(&mut self, me: &str, f: impl FnOnce(&mut BTreeMap<String, Ver>)) {
        let pos = match self.holdings.iter().position(|h| h.node_id == me) {
            Some(p) => p,
            None => {
                self.holdings.push(Holding {
                    node_id: me.into(),
                    seq: 0,
                    files: BTreeMap::new(),
                });
                self.holdings.len() - 1
            }
        };
        let h = &mut self.holdings[pos];
        f(&mut h.files);
        h.seq = now_u64().max(h.seq.saturating_add(1));
    }

    /// (holder, version) for every effective member holding `e`.
    fn held<'a>(&'a self, e: &'a Entry, p: &Peers) -> Vec<(&'a str, &'a Version)> {
        let mut out = vec![];
        for h in &self.holdings {
            if !self.is_effective(&h.node_id, p) {
                continue;
            }
            if let Some(v) = h.files.get(&e.file_id).and_then(|ver| version(e, ver)) {
                out.push((h.node_id.as_str(), v));
            }
        }
        out
    }

    fn newest_held<'a>(&'a self, e: &'a Entry, p: &Peers) -> Option<&'a Version> {
        self.held(e, p)
            .into_iter()
            .map(|(_, v)| v)
            .max_by(|a, b| a.ver.cmp(&b.ver))
    }

    fn dismissed(&self, fid: &str, ver: &Ver) -> bool {
        self.local.kept.iter().any(|(f, v)| f == fid && v >= ver)
    }

    /// The listing rule: entries with a version held by an effective member, shown as the
    /// version held here (else the newest held one).
    fn listed(&self, p: &Peers) -> Vec<Listed> {
        let mut out = vec![];
        for e in &self.entries {
            let held = self.held(e, p);
            let Some(newest) = held
                .iter()
                .map(|(_, v)| *v)
                .max_by(|a, b| a.ver.cmp(&b.ver))
            else {
                continue;
            };
            let mine = self.held_here(&e.file_id, &p.me);
            let shown = mine.unwrap_or(newest);
            let mut holders: Vec<String> = held.iter().map(|(n, _)| n.to_string()).collect();
            holders.sort();
            holders.dedup();
            let outdated = match mine {
                Some(v) if newest.ver > v.ver && !self.dismissed(&e.file_id, &newest.ver) => {
                    Some(Outdated {
                        ver: newest.ver.clone(),
                        by: newest.ver.by.clone(),
                        renamed: newest.hash == v.hash && newest.path != v.path,
                        path: newest.path.clone(),
                    })
                }
                _ => None,
            };
            out.push(Listed {
                file_id: e.file_id.clone(),
                path: shown.path.clone(),
                kind: e.kind,
                size: shown.size,
                modified: shown.modified,
                online: holders.iter().any(|h| p.is_online(h)),
                here: mine.is_some(),
                holders,
                outdated,
            });
        }
        out.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
        out
    }

    fn view(&self, p: &Peers) -> UnitView {
        UnitView {
            id: self.unit.id.clone(),
            kind: self.unit.kind,
            name: self.unit.name.clone(),
            creator: self.unit.creator.clone(),
            members: self.effective(p),
            autosync: self.local.autosync,
            mount: self.local.mount.clone(),
        }
    }

    /// Effective members other than this device.
    fn others(&self, p: &Peers) -> Vec<String> {
        self.effective(p)
            .into_iter()
            .filter(|n| *n != p.me)
            .collect()
    }

    /// New key above every epoch seen, minted here for the current effective members. `None`
    /// without a current key: a device that never had it must not mint a competing one.
    fn rotate(&mut self, p: &Peers) -> Option<UnitKey> {
        let cur = self.key.as_ref()?.epoch;
        let epoch = cur.max(self.epoch_seen).saturating_add(1);
        let k = UnitKey::generate(epoch, &p.me, self.effective(p));
        self.epoch_seen = epoch;
        self.key = Some(k.clone());
        Some(k)
    }

    /// The current key was minted for a device that is no longer an effective member (not
    /// `full`, or left or removed, also as another member reports it). A device this one has
    /// not heard of at all does not count: a member added elsewhere is told about the others
    /// by them, possibly later.
    fn stale_key(&self, p: &Peers) -> bool {
        self.key.as_ref().is_some_and(|k| {
            k.members.iter().any(|m| match self.rec(m) {
                _ if !p.is_full(m) => true,
                Some(r) => r.state != RecState::Member,
                // another member says it left or was removed, and nothing here says otherwise
                None => self
                    .vouched
                    .iter()
                    .any(|v| v.node_id == *m && v.state != RecState::Member),
            })
        })
    }

    /// The redacted log a device that is not an effective member gets: no name, only its own
    /// record.
    fn notice(&self, node: &str) -> UnitLog {
        UnitLog {
            unit: Unit {
                name: String::new(),
                name_ver: Ver::default(),
                ..self.unit.clone()
            },
            members: self
                .members
                .iter()
                .filter(|r| r.node_id == node)
                .cloned()
                .collect(),
        }
    }

    /// Merges entries from another member: versions are added by `ver`, nothing is removed.
    fn merge_entries(&mut self, entries: &[Entry]) {
        for e in entries {
            if !valid_id(&e.file_id) {
                continue;
            }
            let versions: Vec<&Version> = e
                .versions
                .iter()
                .filter(|v| valid_version(v, e.kind, self.unit.kind))
                .collect();
            match self.entries.iter_mut().find(|x| x.file_id == e.file_id) {
                Some(x) if x.kind == e.kind => {
                    for v in versions {
                        if version(x, &v.ver).is_none() {
                            x.versions.push(v.clone());
                        }
                    }
                }
                Some(_) => {}
                None => {
                    // a file unit holds exactly one file
                    let full_file_unit = self.unit.kind == UnitKind::File
                        && (!self.entries.is_empty() || e.kind != FileKind::File);
                    if !versions.is_empty() && !full_file_unit {
                        self.entries.push(Entry {
                            file_id: e.file_id.clone(),
                            kind: e.kind,
                            versions: versions.into_iter().cloned().collect(),
                        });
                    }
                }
            }
        }
    }

    /// Takes holdings of other devices when newer (a device's own holdings are its own).
    fn merge_holdings(&mut self, holdings: &[Holding], me: &str) {
        for h in holdings {
            if h.node_id == me {
                continue;
            }
            if h.seq > max_ts() {
                continue;
            }
            match self.holdings.iter_mut().find(|x| x.node_id == h.node_id) {
                Some(x) if x.seq >= h.seq => {}
                Some(x) => *x = h.clone(),
                None => self.holdings.push(h.clone()),
            }
        }
    }
}

fn version<'a>(e: &'a Entry, ver: &Ver) -> Option<&'a Version> {
    e.versions.iter().find(|v| &v.ver == ver)
}

fn valid_version(v: &Version, kind: FileKind, unit: UnitKind) -> bool {
    let path_ok =
        crate::files::path::normalize(&v.path).is_ok_and(|n| n == v.path && !n.is_empty());
    let single = unit == UnitKind::Folder || !v.path.contains('/');
    let content_ok = match kind {
        FileKind::File => is_hash(&v.hash),
        FileKind::Dir => v.hash.is_empty(),
    };
    path_ok
        && single
        && content_ok
        && valid_node(&v.ver.by)
        && v.ver.ts <= max_ts()
        && v.parent.as_ref().is_none_or(|x| x.ts <= max_ts())
}

/// Clock skew accepted on stamps from other devices (Unix ms).
const SKEW_MS: u64 = 10 * 60 * 1000;

/// Latest stamp accepted from another device: now plus the skew. A stamp far in the future
/// would win every later decision.
fn max_ts() -> u64 {
    now_u64().saturating_add(SKEW_MS)
}

/// A node id as other devices send it: a short token of letters and digits.
pub(crate) fn valid_node(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// A unit name usable as one path component (a folder unit's mount).
pub(crate) fn valid_name(s: &str) -> bool {
    !s.trim().is_empty()
        && !s.contains('/')
        && crate::files::path::normalize(s).is_ok_and(|n| n == s)
}

pub(crate) fn is_hash(h: &str) -> bool {
    h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Unit and file ids: 16 random bytes, base32 lowercase without padding (26 chars).
pub fn valid_id(s: &str) -> bool {
    s.len() == 26 && s.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
}

pub(crate) fn new_id() -> String {
    const ALPHA: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
    let mut b = [0u8; 16];
    rand::fill(&mut b[..]);
    let mut out = String::with_capacity(26);
    let (mut acc, mut bits) = (0u32, 0u32);
    for byte in b {
        acc = (acc << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHA[((acc >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHA[((acc << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

fn now_u64() -> u64 {
    u64::try_from(crate::fsutil::now_ms()).unwrap_or(0)
}

/// `a.txt` + `beta` -> `a (beta).txt`; no extension or a leading dot: appended.
fn copy_name(name: &str, device: &str) -> String {
    let device: String = device
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':') {
                '-'
            } else {
                c
            }
        })
        .collect();
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({device}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({device})"),
    }
}

/// `name` or `name (2)`, `name (3)`, ... (before the extension for files) not in `taken`.
fn free_name(path: &str, taken: &dyn Fn(&str) -> bool) -> String {
    if !taken(path) {
        return path.to_string();
    }
    let (dir, name) = match path.rsplit_once('/') {
        Some((d, n)) => (format!("{d}/"), n),
        None => (String::new(), path),
    };
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (2..)
        .map(|n| format!("{dir}{stem} ({n}){ext}"))
        .find(|c| !taken(c))
        .unwrap_or_default()
}

fn join(mount: &str, path: &str) -> String {
    if mount.is_empty() {
        path.to_string()
    } else {
        format!("{mount}/{path}")
    }
}

fn under(path: &str, dir: &str) -> bool {
    dir.is_empty() || path == dir || path.starts_with(&format!("{dir}/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const U: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn r(node: &str, state: RecState, ts: u64, by: &str) -> MemberRec {
        MemberRec {
            unit: U.into(),
            node_id: node.into(),
            state,
            ts,
            by: by.into(),
        }
    }

    /// Device `c`'s index of a unit created by `a` at ts 1, which `b` (ts 2) added `c` to.
    fn index_on_c() -> Index {
        Index {
            unit: Unit {
                id: U.into(),
                kind: UnitKind::Folder,
                name: "docs".into(),
                creator: "a".into(),
                created_ts: 1,
                name_ver: Ver::default(),
            },
            members: vec![
                r("b", RecState::Member, 2, "a"),
                r("c", RecState::Member, 3, "b"),
            ],
            entries: vec![],
            holdings: vec![],
            key: None,
            local: Local::default(),
            departed: false,
            epoch_seen: 1,
            vouched: vec![],
            presented: vec![],
            refused: BTreeMap::new(),
            keep: vec![],
        }
    }

    fn peers_of(me: &str, full: &[&str]) -> Peers {
        Peers {
            me: me.into(),
            full: full.iter().map(|s| s.to_string()).collect(),
            ..Default::default()
        }
    }

    /// Review of #104: only devices that are `full` here are noted, and a noted record goes
    /// once the record on file is as new.
    #[test]
    fn pending_records_only_for_full_devices_and_dropped_once_taken() {
        let p = peers_of("c", &["a", "b"]);
        let mut i = index_on_c();
        let mut log = vec![r("a", RecState::Member, 1, "a")];
        for n in 0..50 {
            log.push(r(&format!("ghost{n}"), RecState::Member, 5, "a"));
        }
        i.take_log(&log, "b", &p);
        assert_eq!(i.vouched.len(), 1, "{:?}", i.vouched);
        // an invented id presenting itself is not full here: nothing noted
        i.take_log(&[r("ghost1", RecState::Member, 5, "a")], "ghost1", &p);
        assert!(i.presented.is_empty());
        // a presents itself: taken, and nothing about it stays pending
        let taken = i.take_log(&[r("a", RecState::Member, 1, "a")], "a", &p);
        assert_eq!(taken, vec![r("a", RecState::Member, 1, "a")]);
        assert!(i.vouched.is_empty(), "{:?}", i.vouched);
        assert!(i.presented.is_empty(), "{:?}", i.presented);
    }

    /// Review of #104: a key that reached a device another member says was removed is stale
    /// when nothing here says otherwise.
    #[test]
    fn a_key_for_a_vouched_removed_device_is_stale() {
        let p = peers_of("c", &["a", "b", "r"]);
        let mut i = index_on_c();
        i.key = Some(UnitKey::generate(
            1,
            "b",
            vec!["b".into(), "c".into(), "r".into()],
        ));
        assert!(!i.stale_key(&p), "r is just not heard of yet");
        i.take_log(&[r("r", RecState::Removed, 9, "a")], "b", &p);
        assert!(i.stale_key(&p));
    }

    #[test]
    fn ids_are_base32() {
        let id = new_id();
        assert!(valid_id(&id), "{id}");
        assert_ne!(id, new_id());
        assert!(!valid_id("../../etc"));
    }

    #[test]
    fn copy_and_free_names() {
        assert_eq!(copy_name("a.txt", "beta"), "a (beta).txt");
        assert_eq!(copy_name("noext", "be/ta"), "noext (be-ta)");
        assert_eq!(copy_name(".bashrc", "b"), ".bashrc (b)");
        let taken = |p: &str| p == "d/a.txt" || p == "d/a (2).txt";
        assert_eq!(free_name("d/a.txt", &taken), "d/a (3).txt");
        assert_eq!(free_name("x", &taken), "x");
    }

    #[test]
    fn hex_roundtrip() {
        assert_eq!(unhex(&hex(&[0, 255, 16])).unwrap(), vec![0, 255, 16]);
        assert!(unhex("zz").is_none());
    }
}
