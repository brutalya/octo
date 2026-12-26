//! What devices tell each other about files. Merging is commutative and repeatable: the same
//! records in any order give the same state. Nothing here depends on a clock.
use crate::files::path::normalize;
use crate::ids::{is_hash, valid_id, valid_node};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// Highest stamp taken (JavaScript's largest exact integer). A fixed limit, not "now plus
/// some skew": devices with different clocks must take the same records.
pub(super) const MAX_TS: u64 = (1 << 53) - 1;

/// Latest clock reading used for a stamp: a clock that is absurdly far ahead still leaves
/// room for everything made from its stamps.
pub(super) const MAX_NOW: u64 = MAX_TS / 2;

/// Stamp `(ts, by)`: Unix ms on the device that made it, raised above everything the change
/// was made from, and that device. A device never uses a stamp twice.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Ver {
    pub ts: u64,
    pub by: String,
}

/// One version of one entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Ref {
    pub file_id: String,
    pub ver: Ver,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Version {
    pub ver: Ver,
    /// The versions it replaces: none for a new file, several when the same content was at
    /// one path in more than one entry or branch.
    pub parents: Vec<Ref>,
    pub path: String,
    pub size: u64,
    pub modified: i64,
    /// BLAKE2s-256 hex of the content; empty for a folder.
    pub hash: String,
    /// Name of the device at that time, for `<name> (<device>)`. Part of the record, so the
    /// name comes out the same everywhere.
    pub device: String,
}

impl Version {
    pub fn is_dir(&self) -> bool {
        self.hash.is_empty()
    }

    fn order(&self) -> impl Ord + '_ {
        (
            &self.hash,
            &self.path,
            self.size,
            self.modified,
            &self.device,
            &self.parents,
        )
    }

    pub(in crate::files) fn print(&self, h: &mut impl std::hash::Hasher) {
        use std::hash::Hash;
        (&self.ver, &self.hash, &self.path, self.size, self.modified).hash(h);
        (&self.device, &self.parents).hash(h);
    }

    fn valid(&self) -> bool {
        normalize(&self.path).is_ok_and(|n| n == self.path && !n.is_empty())
            && (self.hash.is_empty() || is_hash(&self.hash))
            && valid_ver(&self.ver)
            // parents are always older: no cycles
            && self
                .parents
                .iter()
                .all(|p| valid_id(&p.file_id) && valid_ver(&p.ver) && p.ver.ts < self.ver.ts)
    }
}

/// "Delete everywhere" of the versions in `seen` (and so of everything they replaced). A
/// version made from them without knowing of this is not in `seen` and stays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Deletion {
    pub at: Ver,
    pub seen: BTreeSet<Ver>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Sorted by `ver`.
    pub versions: Vec<Version>,
    /// Sorted by `at`.
    pub deletions: Vec<Deletion>,
}

/// The content a device has. Written only by that device; the newest `seq` wins.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Holding {
    pub node: String,
    pub seq: u64,
    pub files: BTreeSet<String>,
    /// Content it is about to remove: it confirms none of it to others.
    pub leaving: BTreeSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Records {
    pub entries: BTreeMap<String, Entry>,
    pub holdings: BTreeMap<String, Holding>,
}

/// A stamp and the entry it is in.
pub(super) type Step = (Ver, String);

impl Records {
    /// Takes everything new in `other`; records that are not valid are left out. Returns
    /// whether anything changed.
    pub fn merge(&mut self, other: &Records) -> bool {
        let mut changed = false;
        for (id, e) in &other.entries {
            if !valid_id(id) {
                continue;
            }
            for v in e.versions.iter().filter(|v| v.valid()) {
                changed |= self.add_version(id, v);
            }
            for d in &e.deletions {
                if valid_ver(&d.at) && d.seen.iter().all(valid_ver) {
                    changed |= self.add_deletion(id, d);
                }
            }
        }
        for h in other.holdings.values() {
            changed |= self.merge_holding(h);
        }
        changed
    }

    /// Of `other`, written by `node`, only files nobody here knows of: nothing in it replaces,
    /// deletes or claims to have anything. For records of a device that has no access any more.
    /// These records reach other devices through this one, and those may know more: so every
    /// version must be made by `node`, from versions in the same entry of `other`. A path that is
    /// taken here is left out, as the older stamp, which `node` chooses, would take the name.
    pub fn only_new(&self, node: &str, other: &Records) -> Records {
        let live: Vec<String> = self
            .live()
            .iter()
            .filter(|(_, v)| !v.is_dir())
            .map(|(_, v)| v.path.to_lowercase())
            .collect();
        let under = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('/'));
        let free = |v: &Version| {
            let p = v.path.to_lowercase();
            v.is_dir() || !live.iter().any(|q| *q == p || under(q, &p) || under(&p, q))
        };
        let own = |id: &String, e: &Entry| {
            let there = |p: &Ref| p.file_id == *id && e.versions.iter().any(|v| v.ver == p.ver);
            e.versions
                .iter()
                .all(|v| v.ver.by == node && v.parents.iter().all(there) && free(v))
        };
        let new = other.entries.iter().filter(|(id, e)| {
            !self.entries.contains_key(*id) && e.deletions.is_empty() && own(id, e)
        });
        Records {
            entries: new.map(|(id, e)| (id.clone(), e.clone())).collect(),
            holdings: BTreeMap::new(),
        }
    }

    pub(super) fn add_version(&mut self, id: &str, v: &Version) -> bool {
        let list = &mut self.entries.entry(id.to_string()).or_default().versions;
        match list.binary_search_by(|x| x.ver.cmp(&v.ver)) {
            // one stamp, two contents: a device restored from a copy. Any fixed choice does.
            Ok(i) if v.order() > list[i].order() => list[i] = v.clone(),
            Ok(_) => return false,
            Err(i) => list.insert(i, v.clone()),
        }
        true
    }

    pub(super) fn add_deletion(&mut self, id: &str, d: &Deletion) -> bool {
        let list = &mut self.entries.entry(id.to_string()).or_default().deletions;
        match list.binary_search_by(|x| x.at.cmp(&d.at)) {
            Ok(i) => {
                let before = list[i].seen.len();
                list[i].seen.extend(d.seen.iter().cloned());
                list[i].seen.len() > before
            }
            Err(i) => {
                list.insert(i, d.clone());
                true
            }
        }
    }

    pub(super) fn merge_holding(&mut self, h: &Holding) -> bool {
        if !valid_node(&h.node) || h.seq > MAX_TS {
            return false;
        }
        match self.holdings.get_mut(&h.node) {
            Some(x) if x.seq > h.seq => false,
            // the same state of a storage device, as devices that know different content
            // understood it: both are right
            Some(x) if x.seq == h.seq => {
                let before = (x.files.len(), x.leaving.len());
                x.files.extend(h.files.iter().cloned());
                x.leaving.extend(h.leaving.iter().cloned());
                before != (x.files.len(), x.leaving.len())
            }
            _ => {
                self.holdings.insert(h.node.clone(), h.clone());
                true
            }
        }
    }

    pub fn version(&self, r: &Ref) -> Option<&Version> {
        let e = self.entries.get(&r.file_id)?;
        let i = e.versions.binary_search_by(|v| v.ver.cmp(&r.ver)).ok()?;
        Some(&e.versions[i])
    }

    pub(super) fn versions(&self) -> impl Iterator<Item = (Ref, &Version)> {
        self.entries.iter().flat_map(|(id, e)| {
            e.versions.iter().map(move |v| {
                let r = Ref {
                    file_id: id.clone(),
                    ver: v.ver.clone(),
                };
                (r, v)
            })
        })
    }

    pub fn all_refs(&self) -> Vec<Ref> {
        self.versions().map(|(r, _)| r).collect()
    }

    /// Versions nothing replaced, deleted ones included.
    pub(super) fn heads(&self) -> Vec<(Ref, &Version)> {
        let covered: HashSet<&Ref> = self
            .entries
            .values()
            .flat_map(|e| e.versions.iter().flat_map(|v| &v.parents))
            .collect();
        self.versions()
            .filter(|(r, _)| !covered.contains(r))
            .collect()
    }

    pub(super) fn is_deleted(&self, r: &Ref) -> bool {
        self.entries
            .get(&r.file_id)
            .is_some_and(|e| e.deletions.iter().any(|d| d.seen.contains(&r.ver)))
    }

    /// The current versions: not replaced, not deleted.
    pub(super) fn live(&self) -> Vec<(Ref, &Version)> {
        let mut h = self.heads();
        h.retain(|(r, _)| !self.is_deleted(r));
        h
    }

    /// `from` and everything it was made from.
    pub fn ancestry(&self, from: &[Ref]) -> HashSet<Ref> {
        let mut seen: HashSet<Ref> = HashSet::new();
        let mut todo: Vec<Ref> = from.to_vec();
        while let Some(r) = todo.pop() {
            if let Some(v) = self.version(&r) {
                todo.extend(v.parents.iter().filter(|p| !seen.contains(p)).cloned());
            }
            seen.insert(r);
        }
        seen
    }

    /// Stamps from the first version of a branch to `r`. Compared as lists they order
    /// branches the same way after more edits: the one that began first stays first.
    pub(super) fn chain(&self, r: &Ref) -> Vec<Step> {
        // the stamp first: ids are random
        let step = |r: &Ref| (r.ver.clone(), r.file_id.clone());
        let mut out = vec![step(r)];
        let mut cur = self.version(r);
        while let Some(p) = cur.and_then(|v| v.parents.first()) {
            out.push(step(p));
            cur = self.version(p);
        }
        out.reverse();
        out
    }

    /// Versions by content, folders left out.
    pub fn by_hash(&self) -> HashMap<&str, Vec<Ref>> {
        let mut out: HashMap<&str, Vec<Ref>> = HashMap::new();
        for (r, v) in self.versions().filter(|(_, v)| !v.is_dir()) {
            out.entry(&v.hash).or_default().push(r);
        }
        out
    }
}

fn valid_ver(v: &Ver) -> bool {
    v.ts <= MAX_TS && valid_node(&v.by)
}
