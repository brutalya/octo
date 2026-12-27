//! The file engine of a space (`docs/files.md`, "Engine"): takes records and events, tells
//! what to show, fetch, keep and purge. No network, no disk, no clock of its own.
//!
//! The caller must
//! - put content on the disk completely before it tells the engine (`write`, `stored`);
//! - save the engine after every call that changes it, before it sends anything made from it
//!   and before it removes content the engine let go;
//! - call `start` after loading a saved engine, `scan` when it looked at the disk and `tick`
//!   at least once a day.
mod names;
mod records;
mod storage;

pub use names::{Item, NameRules, fold_case, items, local_paths};
pub use records::{Deletion, Entry, Holding, Records, Ref, Ver, Version};
pub use storage::{Changed, Purge, SealedRecords, Storage};

use crate::files::path::{PathError, normalize};
use names::{clean, free, parents, under};
use records::{MAX_NOW, MAX_TS};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Most questions one [`Engine::release`] returns.
const RELEASE_BATCH: usize = 100;

/// The network as the node sees it, given for every decision.
#[derive(Debug, Clone, Default)]
pub struct Net {
    /// Devices with access to the space or storing it. Others do not count as holders.
    pub members: BTreeSet<String>,
    pub online: BTreeSet<String>,
    /// Devices that store the space (this one, too, if it does).
    pub storage: BTreeSet<String>,
    /// How long deleted files and replaced versions are kept; 0 is not at all.
    pub period_ms: u64,
}

/// What is on the disk of this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scan {
    /// The folder is not there (an unplugged drive).
    Missing,
    /// Hashes of the content found. None where there was content stops the engine, as a
    /// missing folder does: an unplugged drive can leave an empty mount point.
    Found(BTreeSet<String>),
    /// Nothing is there and that is right: the caller knows the folder is the real one, or
    /// the user said so.
    Emptied,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    #[error("not found")]
    NotFound,
    #[error("already exists")]
    Taken,
    /// Another file, or a newer version, is at the path than the one the user saw.
    #[error("the file changed meanwhile")]
    Changed,
    #[error("this device does not have the content")]
    NotHere,
    #[error("a storage device keeps everything")]
    StorageDevice,
    /// This device promised another one to keep the content until that one is done.
    #[error("another device is removing its copy")]
    Promised,
    #[error("the folder of this device is not available")]
    Stopped,
    /// No stamp above the version it is made from is left (a broken clock made that one).
    #[error("the version cannot be replaced")]
    Stamp,
    #[error("invalid content or id")]
    Invalid,
    #[error(transparent)]
    Path(#[from] PathError),
}

type Res<T> = Result<T, EngineError>;

/// Question to another holder before this device removes its copy.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ask {
    pub node: String,
    pub hash: String,
    /// `seq` of the asking device's holdings: names this question.
    pub seq: u64,
    /// Every version that needs the content. A holder that does not know one of them could
    /// purge the content without knowing it is needed.
    pub refs: Vec<Ref>,
    /// Revision of the asking device's records, for storage devices that cannot read them.
    pub rev: u64,
    /// Only the answer of a storage device counts: nobody asked for the removal, and any member
    /// can say that it has the content. For the asking device itself.
    #[serde(skip)]
    pub storage_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Removal {
    /// Nothing to remove from the disk.
    Done,
    /// Ask a holder; its answer goes to [`Engine::confirmed`] or [`Engine::refused`].
    Ask(Ask),
}

/// Content of a file as found on the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Content {
    pub hash: String,
    pub size: u64,
    pub modified: i64,
}

/// A file as a program left it on the disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub path: String,
    pub content: Content,
    /// The version the file was before: edited in place, or moved here from elsewhere. None:
    /// a file Octo did not know.
    pub base: Option<Ref>,
    /// A fresh [`new_id`], used for a new file.
    pub id: String,
}

/// What the disk of this device shows of an item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub item: Item,
    pub wanted: bool,
    /// The version whose content is here: the current one, or the newest earlier one while
    /// an update is on its way.
    pub show: Option<Ref>,
}

/// Files and earlier or deleted versions whose content only one device has.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct OnlyOn {
    pub files: usize,
    pub bytes: u64,
    pub old: usize,
}

/// Missing content this device should have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fetch {
    pub hash: String,
    pub size: u64,
    /// Devices online that have it; empty: waiting for one.
    pub from: Vec<String>,
}

/// An item as this device shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub item: Item,
    /// On this device by request, auto-sync or because it is a storage device.
    pub wanted: bool,
    /// The content is here.
    pub here: bool,
    /// Devices that have the content, this one included.
    pub holders: Vec<String>,
}

/// The user's last word on having an item on this device; later versions inherit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mark {
    /// Removed from this device: auto-sync does not bring it back.
    Skip,
    Want,
}

/// A promise to keep `hash` until `node` published holdings newer than `seq` in which it is
/// no longer removing it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Promise {
    hash: String,
    node: String,
    seq: u64,
}

#[derive(Debug, Clone)]
struct Pending {
    ask: Ask,
    /// Items to mark as removed when it succeeds.
    skip: Vec<Ref>,
}

/// Everything a device keeps about one space.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Engine {
    me: String,
    device: String,
    autosync: bool,
    records: Records,
    /// Grows with every change of `records`.
    rev: u64,
    /// Last stamp used here.
    last_ts: u64,
    #[serde(with = "pairs")]
    marks: BTreeMap<Ref, Mark>,
    /// Versions replaced or deleted, and `elapsed` when this device learned of it.
    #[serde(with = "pairs")]
    retired: BTreeMap<Ref, u64>,
    /// Time counted by this device; see [`Engine::tick`].
    elapsed: u64,
    last_tick: Option<u64>,
    promises: Vec<Promise>,
    /// The folder is missing or suddenly empty.
    stopped: bool,
    /// Questions without an answer, by content. Not saved: after a restart a late answer
    /// means nothing.
    #[serde(skip)]
    pending: BTreeMap<String, Pending>,
    /// Last content offered by [`Engine::release`]: the next call goes on after it.
    #[serde(skip)]
    released: String,
}

impl Engine {
    pub fn new(me: &str, device: &str) -> Self {
        let mut records = Records::default();
        records.holdings.insert(
            me.into(),
            Holding {
                node: me.into(),
                ..Default::default()
            },
        );
        Self {
            me: me.into(),
            device: device.into(),
            autosync: false,
            records,
            rev: 0,
            last_ts: 0,
            marks: BTreeMap::new(),
            retired: BTreeMap::new(),
            elapsed: 0,
            last_tick: None,
            promises: vec![],
            stopped: false,
            pending: BTreeMap::new(),
            released: String::new(),
        }
    }

    pub fn records(&self) -> &Records {
        &self.records
    }

    pub fn rev(&self) -> u64 {
        self.rev
    }

    /// A storage device has records of this device at `rev`, from before it was restored from
    /// a copy: merge them, then go on above.
    pub fn rev_above(&mut self, rev: u64) {
        // nobody gets there by the clock: a number made up
        if self.rev <= rev && rev <= MAX_NOW {
            self.rev = rev + 1;
        }
    }

    /// Turned off, what is here stays wanted: also what only the setting made so.
    pub fn set_autosync(&mut self, on: bool) {
        if self.autosync && !on {
            let marks = self.marks_of_all();
            for x in items(&self.records) {
                let here = self.holds(&x.hash) || self.earlier(&x).is_some();
                if !x.is_dir() && here && self.mark(&x, &marks).is_none() {
                    self.marks.insert(x.heads[0].clone(), Mark::Want);
                }
            }
        }
        self.autosync = on;
    }

    /// The name used for files made here from now on.
    pub fn set_device(&mut self, name: &str) {
        self.device = name.into();
    }

    /// The folder of this device is missing or suddenly empty; nothing changes until a scan
    /// finds it again.
    pub fn is_stopped(&self) -> bool {
        self.stopped
    }

    // ------------------------------------------------------------ time

    /// Counts the time that passed. Periods run in this time, on each device from when it
    /// learned of a change: a wrong clock elsewhere cannot shorten them, and a jump of the
    /// clock here counts for a day at most.
    pub fn tick(&mut self, now: u64) {
        if let Some(last) = self.last_tick {
            self.elapsed += now.saturating_sub(last).min(DAY_MS);
        }
        self.last_tick = Some(now);
    }

    fn expired(&self, r: &Ref, period_ms: u64) -> bool {
        self.retired
            .get(r)
            .is_some_and(|t| self.elapsed - t >= period_ms)
    }

    /// After `records` changed: notes what is no longer current and which promises are met.
    fn changed(&mut self, now: u64) {
        self.rev = now.min(MAX_NOW).max(self.rev + 1);
        let live: HashSet<Ref> = self.records.live().into_iter().map(|(r, _)| r).collect();
        // one that is current again starts anew when it is replaced
        self.retired.retain(|r, _| !live.contains(r));
        for (r, _) in self.records.versions() {
            if !live.contains(&r) && !self.retired.contains_key(&r) {
                self.retired.insert(r, self.elapsed);
            }
        }
        let holdings = &self.records.holdings;
        self.promises.retain(|p| {
            !holdings
                .get(&p.node)
                .is_some_and(|h| h.seq > p.seq && !h.leaving.contains(&p.hash))
        });
    }

    /// A stamp above everything it is made from and every one used here.
    fn stamp(&mut self, parents: &[Ref], now: u64) -> Res<Ver> {
        let above = parents.iter().map(|p| p.ver.ts).max().unwrap_or(0);
        let ts = now.min(MAX_NOW).max(above + 1).max(self.last_ts + 1);
        if ts > MAX_TS {
            return Err(EngineError::Stamp);
        }
        self.last_ts = ts;
        Ok(Ver {
            ts,
            by: self.me.clone(),
        })
    }

    // ------------------------------------------------------------ this device's content

    fn mine(&self) -> Option<&Holding> {
        self.records.holdings.get(&self.me)
    }

    fn holds(&self, hash: &str) -> bool {
        self.mine().is_some_and(|h| h.files.contains(hash))
    }

    fn held(&self) -> Vec<String> {
        self.mine()
            .map(|h| h.files.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Changes this device's holdings under a new `seq`, which is returned.
    fn hold(&mut self, now: u64, f: impl FnOnce(&mut Holding)) -> u64 {
        let h = self.records.holdings.entry(self.me.clone()).or_default();
        h.node = self.me.clone();
        f(h);
        h.seq = now.min(MAX_NOW).max(h.seq + 1);
        let seq = h.seq;
        self.changed(now);
        seq
    }

    fn keep(&mut self, hash: &str, now: u64) {
        self.pending.remove(hash);
        self.hold(now, |h| {
            h.files.insert(hash.into());
            h.leaving.remove(hash);
        });
    }

    /// After loading a saved engine. Questions asked before are void.
    pub fn start(&mut self, disk: &Scan, now: u64) {
        self.tick(now);
        self.pending.clear();
        self.hold(now, |h| h.leaving.clear());
        self.scan(disk, now);
    }

    /// Takes what is on the disk as what this device has. Content that disappeared counts as
    /// removed from this device, never as deleted. A missing folder, or an empty one where
    /// there was content, changes nothing and stops the engine until it is back.
    pub fn scan(&mut self, disk: &Scan, now: u64) {
        self.tick(now);
        let none = BTreeSet::new();
        let found = match disk {
            Scan::Emptied => &none,
            Scan::Found(f) if !f.is_empty() || self.held().is_empty() => f,
            _ => {
                self.stopped = true;
                return;
            }
        };
        self.stopped = false;
        let before: BTreeSet<String> = self.held().into_iter().collect();
        if before == *found {
            return;
        }
        let gone: BTreeSet<&String> = before.difference(found).collect();
        for h in &gone {
            self.pending.remove(*h);
        }
        let mut marks: Vec<Ref> = vec![];
        for (r, v) in self.records.live() {
            // while an update is on its way the disk has an earlier version
            let removed = gone.contains(&v.hash)
                || (!v.is_dir() && !found.contains(&v.hash) && {
                    let line = self.records.ancestry(std::slice::from_ref(&r));
                    let mut had = line.iter().filter_map(|r| self.records.version(r));
                    had.clone().any(|v| gone.contains(&v.hash))
                        && !had.any(|v| found.contains(&v.hash))
                });
            if removed {
                marks.push(r);
            }
        }
        for r in marks {
            self.marks.insert(r, Mark::Skip);
        }
        self.hold(now, |h| {
            h.leaving.retain(|x| found.contains(x));
            h.files = found.clone();
        });
    }

    /// Fetched content is on the disk. Each call goes through all records: with many files
    /// give what arrived together.
    pub fn stored(&mut self, hashes: &[String], net: &Net, now: u64) {
        self.tick(now);
        let new: HashSet<&String> = hashes.iter().collect();
        let marks = self.marks_of_all();
        for x in items(&self.records)
            .iter()
            .filter(|x| new.contains(&x.hash))
        {
            if self.wants(x, &marks, net) {
                self.marks.insert(x.heads[0].clone(), Mark::Want);
            }
        }
        for h in hashes {
            self.pending.remove(h);
        }
        self.hold(now, |h| {
            h.leaving.retain(|x| !new.contains(x));
            h.files.extend(hashes.iter().cloned());
        });
    }

    /// Content this device has belongs here, unless the user removed it from this device.
    pub fn keep_here(&mut self, hashes: &[String], now: u64) {
        let marks = self.marks_of_all();
        for x in items(&self.records) {
            if hashes.contains(&x.hash) && self.mark(&x, &marks).is_none() {
                self.marks.insert(x.heads[0].clone(), Mark::Want);
            }
        }
        self.changed(now);
    }

    /// Whether the list has this content at `path`, and whether the user removed it from this
    /// device.
    pub fn listed(&self, path: &str, hash: &str) -> Option<bool> {
        let x = items(&self.records);
        let x = x.iter().find(|x| x.path == path && x.hash == hash)?;
        Some(self.mark(x, &self.marks_of_all()) == Some(Mark::Skip))
    }

    /// Number of what this device last said it has.
    pub fn seq(&self) -> u64 {
        self.mine().map_or(0, |h| h.seq)
    }

    // ------------------------------------------------------------ what the user does

    fn find(&self, path: &str) -> Res<Item> {
        items(&self.records)
            .into_iter()
            .find(|x| x.path == path)
            .ok_or(EngineError::NotFound)
    }

    /// The item at `path`, if it is the one the user saw: names of files that share a path
    /// move on when one of them goes.
    fn seen(&self, path: &str, shown: &Ref) -> Res<Item> {
        let x = self.find(path)?;
        if !x.heads.contains(shown) {
            return Err(EngineError::Changed);
        }
        Ok(x)
    }

    fn check_shown(&self, path: &str, shown: Option<&Ref>) -> Res<()> {
        match shown {
            Some(r) => self.seen(path, r).map(|_| ()),
            // a file must be named by its version
            None if self.find(path).is_ok_and(|x| !x.is_dir()) => Err(EngineError::Changed),
            None => Ok(()),
        }
    }

    /// Nothing is at `path` and no file is on the way to it.
    fn check_free(list: &[Item], path: &str) -> Res<()> {
        let blocked = list
            .iter()
            .any(|x| under(&x.path, path) || (!x.is_dir() && parents(path).any(|p| p == x.path)));
        if blocked {
            return Err(EngineError::Taken);
        }
        Ok(())
    }

    fn add(&mut self, id: &str, v: Version) -> Ref {
        let r = Ref {
            file_id: id.into(),
            ver: v.ver.clone(),
        };
        self.records.add_version(id, &v);
        r
    }

    /// The file at `path` has this content now, and it is on the disk. `base` is the version
    /// it was made from: the one this device had at `path` ([`Engine::present`]), which can
    /// be older than the one in the list. It then becomes a file of its own beside the newer
    /// one. No `base`: a new file with `id` (a fresh [`new_id`]), or, if the user chose to
    /// replace the one in the list, a new version of that.
    pub fn write(
        &mut self,
        path: &str,
        content: &Content,
        base: Option<&Ref>,
        id: &str,
        now: u64,
    ) -> Res<Ref> {
        self.tick(now);
        if self.stopped {
            return Err(EngineError::Stopped);
        }
        let hash = &content.hash;
        if !crate::ids::is_hash(hash) || !crate::ids::valid_id(id) {
            return Err(EngineError::Invalid);
        }
        let path = path_of(path)?;
        let list = items(&self.records);
        let at = list.iter().find(|x| x.path == path);
        let old = |r: &&Ref| !at.is_some_and(|x| x.heads.contains(r));
        let (id, parents, same) = match (base.filter(old), at) {
            (Some(b), _) => {
                let v = self.records.version(b).ok_or(EngineError::NotFound)?;
                let same = (v.hash == *hash).then(|| b.clone());
                (b.file_id.clone(), vec![b.clone()], same)
            }
            (None, Some(x)) if x.is_dir() => return Err(EngineError::Taken),
            (None, Some(x)) => {
                let same = (x.hash == *hash).then(|| x.heads[0].clone());
                (x.heads[0].file_id.clone(), x.heads.clone(), same)
            }
            (None, None) => {
                Self::check_free(&list, &path)?;
                (id.to_string(), vec![], None)
            }
        };
        let r = match same {
            Some(r) => r,
            None => {
                let v = Version {
                    ver: self.stamp(&parents, now)?,
                    parents,
                    path,
                    size: content.size,
                    modified: content.modified,
                    hash: hash.clone(),
                    device: self.device.clone(),
                };
                self.add(&id, v)
            }
        };
        self.marks.insert(r.clone(), Mark::Want);
        self.keep(hash, now);
        Ok(r)
    }

    /// The user chose another folder and left the content in the old one: this device does
    /// not have it any more, and nothing counts as removed.
    pub fn leave_folder(&mut self, now: u64) {
        self.tick(now);
        self.stopped = false;
        self.pending.clear();
        self.hold(now, |h| {
            h.files.clear();
            h.leaving.clear();
        });
    }

    /// This device left the network: what it has stays, what it only knew of goes, so that
    /// the names of files there do not reach another network.
    pub fn leave_network(&mut self, now: u64) {
        self.tick(now);
        let mine = self.mine().cloned().unwrap_or_default();
        let live: HashSet<String> = self
            .records
            .live()
            .into_iter()
            .filter(|(_, v)| v.is_dir())
            .map(|(r, _)| r.file_id)
            .collect();
        self.records.entries.retain(|id, e| {
            live.contains(id) || e.versions.iter().any(|v| mine.files.contains(&v.hash))
        });
        let me = self.me.clone();
        self.records.holdings.retain(|n, _| *n == me);
        let known: HashSet<Ref> = self.records.all_refs().into_iter().collect();
        // what the user removed from this device stays so when it is let in again
        self.marks
            .retain(|r, m| *m == Mark::Skip || known.contains(r));
        self.retired.retain(|r, _| known.contains(r));
        self.promises.clear();
        self.pending.clear();
        self.hold(now, |h| h.leaving.clear());
    }

    /// Whether this device says it has the content.
    pub fn has(&self, hash: &str) -> bool {
        self.holds(hash)
    }

    /// Takes files that programs outside Octo made, edited or moved, all found together; the
    /// content is on the disk. Unlike in [`Engine::write`] nobody chose to replace anything:
    /// a new file at a path that is taken in the list stays beside the one there.
    pub fn found(&mut self, files: &[Found], now: u64) -> Res<Vec<Ref>> {
        self.tick(now);
        if self.stopped {
            return Err(EngineError::Stopped);
        }
        let list = items(&self.records);
        let by_path: HashMap<&str, &Item> = list.iter().map(|x| (x.path.as_str(), x)).collect();
        let by_head: HashMap<&Ref, &Item> = list
            .iter()
            .flat_map(|x| x.heads.iter().map(move |r| (r, x)))
            .collect();
        /// What becomes of a file: it is a version known already, or a new one.
        enum Made {
            Same(Ref),
            New(String, Vec<Ref>, String),
        }
        let mut plan = vec![];
        for f in files {
            let hash = &f.content.hash;
            // no hash: a folder
            let known = hash.is_empty() || crate::ids::is_hash(hash);
            if !known || !crate::ids::valid_id(&f.id) {
                return Err(EngineError::Invalid);
            }
            let path = path_of(&f.path)?;
            plan.push(match &f.base {
                Some(b) => {
                    let v = self.records.version(b).ok_or(EngineError::NotFound)?;
                    let item = by_head.get(b);
                    let parents = item.map_or_else(|| vec![b.clone()], |x| x.heads.clone());
                    let was = item.map_or(&v.path, |x| &x.path);
                    if v.hash == *hash && *was == path {
                        Made::Same(parents[0].clone())
                    } else {
                        Made::New(parents[0].file_id.clone(), parents, path)
                    }
                }
                None => match by_path.get(path.as_str()) {
                    Some(x) if x.hash == *hash => Made::Same(x.heads[0].clone()),
                    _ => Made::New(f.id.clone(), vec![], path),
                },
            });
        }
        let mut out = vec![];
        for (f, made) in files.iter().zip(plan) {
            let r = match made {
                Made::Same(r) => r,
                Made::New(id, parents, path) => {
                    let v = Version {
                        ver: self.stamp(&parents, now)?,
                        parents,
                        path,
                        size: f.content.size,
                        modified: f.content.modified,
                        hash: f.content.hash.clone(),
                        device: self.device.clone(),
                    };
                    self.add(&id, v)
                }
            };
            self.marks.insert(r.clone(), Mark::Want);
            self.pending.remove(&f.content.hash);
            out.push(r);
        }
        self.hold(now, |h| {
            for f in files.iter().filter(|f| !f.content.hash.is_empty()) {
                h.files.insert(f.content.hash.clone());
                h.leaving.remove(&f.content.hash);
            }
        });
        Ok(out)
    }

    /// Programs outside Octo removed these files from the disk of this device (path and the
    /// version that was there): they count as removed from this device, like in
    /// [`Engine::scan`], also when their content is still here in another file.
    pub fn gone(&mut self, files: &[(String, Ref)], now: u64) {
        self.tick(now);
        if self.stopped {
            return;
        }
        let gone: HashMap<&str, &Ref> = files.iter().map(|(p, r)| (p.as_str(), r)).collect();
        for x in items(&self.records) {
            let Some(r) = gone.get(x.path.as_str()) else {
                continue;
            };
            if x.heads.contains(r) || self.records.ancestry(&x.heads).contains(*r) {
                for r in x.heads {
                    self.marks.insert(r, Mark::Skip);
                }
            }
        }
        self.changed(now);
    }

    /// What belongs on the disk of this device.
    pub fn places(&self, net: &Net) -> Vec<Place> {
        let marks = self.marks_of_all();
        items(&self.records)
            .into_iter()
            .map(|item| {
                let wanted = self.wants(&item, &marks, net);
                let show = if !wanted && !item.is_dir() {
                    None
                } else if item.is_dir() || self.holds(&item.hash) {
                    item.heads.first().cloned()
                } else {
                    self.earlier(&item)
                };
                Place { item, wanted, show }
            })
            .collect()
    }

    /// The newest earlier version of `x` whose content is here.
    fn earlier(&self, x: &Item) -> Option<Ref> {
        let line = self.records.ancestry(&x.heads).into_iter();
        line.filter(|r| self.records.version(r).is_some_and(|v| self.holds(&v.hash)))
            .max_by(|a, b| a.ver.cmp(&b.ver))
    }

    /// The version of the item at `path` whose content this device has: the current one, or
    /// the newest earlier one while an update is on its way.
    pub fn present(&self, path: &str) -> Option<Ref> {
        let x = self.find(path).ok()?;
        if x.is_dir() || self.holds(&x.hash) {
            return x.heads.first().cloned();
        }
        self.earlier(&x)
    }

    /// Makes a folder as a new entry `id`.
    pub fn mkdir(&mut self, path: &str, id: &str, now: u64) -> Res<Ref> {
        self.tick(now);
        if !crate::ids::valid_id(id) {
            return Err(EngineError::Invalid);
        }
        let path = path_of(path)?;
        Self::check_free(&items(&self.records), &path)?;
        let v = Version {
            ver: self.stamp(&[], now)?,
            parents: vec![],
            path,
            size: 0,
            modified: i64::try_from(now).unwrap_or(0),
            hash: String::new(),
            device: self.device.clone(),
        };
        let r = self.add(id, v);
        self.changed(now);
        Ok(r)
    }

    /// Renames or moves a file, or a folder with everything in it. `shown`: the version of
    /// the file the user saw, none for a folder. Returns the new versions.
    pub fn rename(&mut self, from: &str, shown: Option<&Ref>, to: &str, now: u64) -> Res<Vec<Ref>> {
        self.tick(now);
        self.check_shown(from, shown)?;
        let to = path_of(to)?;
        let (moved, rest): (Vec<Item>, Vec<Item>) = items(&self.records)
            .into_iter()
            .partition(|x| under(&x.path, from));
        if from.is_empty() || moved.is_empty() {
            return Err(EngineError::NotFound);
        }
        if to == from {
            return Ok(vec![]);
        }
        let is_file = moved.len() == 1 && moved[0].path == from && !moved[0].is_dir();
        if under(&to, from) && !is_file {
            return Err(EngineError::Taken);
        }
        Self::check_free(&rest, &to)?;
        let new: Vec<String> = moved
            .iter()
            .map(|x| path_of(&format!("{to}{}", &x.path[from.len()..])))
            .collect::<Res<_>>()?;
        let mut versions = vec![];
        for (x, path) in moved.into_iter().zip(new) {
            let v = Version {
                ver: self.stamp(&x.heads, now)?,
                path,
                size: x.size,
                modified: x.modified,
                hash: x.hash,
                device: self.device.clone(),
                parents: x.heads.clone(),
            };
            versions.push((x.heads[0].file_id.clone(), v));
        }
        let out = versions
            .into_iter()
            .map(|(id, v)| self.add(&id, v))
            .collect();
        self.changed(now);
        Ok(out)
    }

    /// Delete everywhere: a file, or a folder with everything in it. `shown` as in
    /// [`Engine::rename`].
    pub fn delete(&mut self, path: &str, shown: Option<&Ref>, now: u64) -> Res<()> {
        self.tick(now);
        self.check_shown(path, shown)?;
        let gone: Vec<Item> = items(&self.records)
            .into_iter()
            .filter(|x| !path.is_empty() && under(&x.path, path))
            .collect();
        if gone.is_empty() {
            return Err(EngineError::NotFound);
        }
        let mut seen: BTreeMap<String, Vec<Ref>> = BTreeMap::new();
        for r in gone.into_iter().flat_map(|x| x.heads) {
            seen.entry(r.file_id.clone()).or_default().push(r);
        }
        let mut deletions = vec![];
        // stamps without a gap are one action, see `deleted_together`
        self.last_ts += 1;
        for (id, refs) in seen {
            let at = self.stamp(&refs, now)?;
            let seen = refs.into_iter().map(|r| r.ver).collect();
            deletions.push((id, Deletion { at, seen }));
        }
        for (id, d) in deletions {
            self.records.add_deletion(&id, &d);
        }
        self.changed(now);
        Ok(())
    }

    /// Brings back an earlier version of the file at `onto`, or a deleted file (no `onto`),
    /// as a new version. A deleted file never takes the name of one that is there now. The
    /// content must
    /// be on this device (fetch it first): then no purge elsewhere can take the last copy.
    pub fn restore(&mut self, r: &Ref, onto: Option<(&str, &Ref)>, now: u64) -> Res<Ref> {
        self.tick(now);
        let old = self.records.version(r).ok_or(EngineError::NotFound)?;
        let mut v = old.clone();
        if !v.is_dir() {
            if self.stopped {
                return Err(EngineError::Stopped);
            }
            if !self.holds(&v.hash) {
                return Err(EngineError::NotHere);
            }
        }
        let id = match onto {
            Some((path, shown)) => {
                let x = self.seen(path, shown)?;
                if !self.records.ancestry(&x.heads).contains(r) {
                    return Err(EngineError::NotFound);
                }
                if x.hash == v.hash {
                    return Ok(x.heads[0].clone());
                }
                v.path = x.path;
                v.parents = x.heads;
                v.parents[0].file_id.clone()
            }
            None => {
                let list = items(&self.records);
                // its folder is a file now: beside that one
                let is_file = |p: &&str| list.iter().any(|x| !x.is_dir() && x.path == *p);
                let folder = parents(&v.path).find(is_file).map(String::from);
                if let Some(p) = folder {
                    let dir = p.rfind('/').map_or("", |i| &p[..=i]);
                    let name = v.path.rsplit('/').next().unwrap_or_default();
                    v.path = format!("{dir}{name}");
                }
                if Self::check_free(&list, &v.path).is_err() {
                    v.path = free(&v.path, &clean(&self.device), &|p| {
                        Self::check_free(&list, p).is_err()
                    });
                }
                v.parents = vec![r.clone()];
                r.file_id.clone()
            }
        };
        v.ver = self.stamp(&v.parents, now)?;
        v.device = self.device.clone();
        let hash = v.hash.clone();
        let r = self.add(&id, v);
        self.marks.insert(r.clone(), Mark::Want);
        if hash.is_empty() {
            self.changed(now);
        } else {
            self.keep(&hash, now);
        }
        Ok(r)
    }

    /// Get: this item, and its later versions, belong on this device.
    pub fn get(&mut self, path: &str, shown: &Ref, now: u64) -> Res<()> {
        self.tick(now);
        let x = self.seen(path, shown)?;
        self.marks.insert(x.heads[0].clone(), Mark::Want);
        if self.pending.contains_key(&x.hash) {
            self.keep(&x.hash, now);
        }
        Ok(())
    }

    // ------------------------------------------------------------ removing this copy

    /// Remove a file from this device. While this is the last copy, nobody confirms and the
    /// file stays.
    pub fn remove(&mut self, path: &str, shown: &Ref, net: &Net, now: u64) -> Res<Removal> {
        self.tick(now);
        let x = self.seen(path, shown)?;
        if x.is_dir() {
            return Err(EngineError::NotFound);
        }
        if net.storage.contains(&self.me) {
            return Err(EngineError::StorageDevice);
        }
        let marks = self.marks_of_all();
        let shared = items(&self.records)
            .iter()
            .any(|y| y.hash == x.hash && y.path != x.path && self.wants(y, &marks, net));
        if shared || !self.holds(&x.hash) {
            for r in x.heads {
                self.marks.insert(r, Mark::Skip);
            }
            return Ok(Removal::Done);
        }
        self.ask(&x.hash, x.heads, net, now).map(Removal::Ask)
    }

    /// Content this device keeps for others only: removed files and old versions. Questions to
    /// ask, as in [`Engine::remove`], when a storage device that has it is online; a part at a
    /// time. Another holder is not enough: nobody asks for this removal now, and records of any
    /// member can make content look removed here.
    pub fn release(&mut self, net: &Net, now: u64) -> Vec<Ask> {
        self.tick(now);
        if self.stopped || net.storage.contains(&self.me) {
            return vec![];
        }
        let marks = self.marks_of_all();
        let mut skipped = HashSet::new();
        let mut needed = self.awaited(net, &marks);
        let mut live = HashSet::new();
        for x in items(&self.records) {
            let skip = self.mark(&x, &marks) == Some(Mark::Skip);
            if skip && !self.wants(&x, &marks, net) {
                skipped.insert(x.hash.clone());
            } else {
                needed.insert(x.hash.clone());
            }
            live.insert(x.hash);
        }
        let known: HashSet<String> = self
            .records
            .by_hash()
            .into_keys()
            .map(String::from)
            .collect();
        let others = |h: &str| {
            let mut n = self.holders(h, net);
            n.retain(|n| *n != self.me && net.online.contains(n));
            n
        };
        let mut hashes: Vec<String> = self
            .held()
            .into_iter()
            .filter(|h| !self.promised(h, net))
            .filter(|h| known.contains(h) && !needed.contains(h) && !self.pending.contains_key(h))
            .filter(|h| {
                let old = !live.contains(h);
                let mut others = others(h).into_iter();
                (old || skipped.contains(h)) && others.any(|n| net.storage.contains(&n))
            })
            .collect();
        // go on where the last call ended, so that refused ones do not hold up the rest
        let next = hashes.partition_point(|h| *h <= self.released);
        hashes.rotate_left(next);
        hashes.truncate(RELEASE_BATCH);
        if let Some(h) = hashes.last() {
            self.released = h.clone();
        }
        let mut asks: Vec<Ask> = hashes
            .iter()
            .filter_map(|h| self.ask(h, vec![], net, now).ok())
            .collect();
        // each question changed the records; one upload serves them all
        for a in &mut asks {
            a.rev = self.rev;
            a.storage_only = true;
        }
        asks
    }

    fn ask(&mut self, hash: &str, skip: Vec<Ref>, net: &Net, now: u64) -> Res<Ask> {
        if self.stopped {
            return Err(EngineError::Stopped);
        }
        if self.promised(hash, net) {
            return Err(EngineError::Promised);
        }
        let refs = self.users(hash, net.period_ms);
        let seq = self.hold(now, |h| {
            h.leaving.insert(hash.into());
        });
        let ask = Ask {
            node: self.me.clone(),
            hash: hash.into(),
            seq,
            refs,
            rev: self.rev,
            storage_only: false,
        };
        let p = Pending {
            ask: ask.clone(),
            skip,
        };
        self.pending.insert(hash.into(), p);
        Ok(ask)
    }

    fn promised(&self, hash: &str, net: &Net) -> bool {
        // a device that left the network is not waited for
        self.promises
            .iter()
            .any(|p| p.hash == hash && net.members.contains(&p.node))
    }

    /// Versions that still need the content.
    fn users(&self, hash: &str, period_ms: u64) -> Vec<Ref> {
        self.records
            .versions()
            .filter(|(r, v)| v.hash == hash && !self.expired(r, period_ms))
            .map(|(r, _)| r)
            .collect()
    }

    /// Another device wants to remove its copy. Yes, if the content is here (`on_disk`: the
    /// caller looked), stays here, and every version that needs it is known here. A yes is a
    /// promise: save the engine before sending it.
    pub fn confirm(&mut self, ask: &Ask, on_disk: bool, now: u64) -> bool {
        self.tick(now);
        let leaving = self.mine().is_some_and(|h| h.leaving.contains(&ask.hash));
        let known = |r: &Ref| {
            let v = self.records.version(r);
            v.is_some_and(|v| v.hash == ask.hash)
        };
        if self.stopped
            || !on_disk
            || leaving
            || !self.holds(&ask.hash)
            || !ask.refs.iter().all(known)
        {
            return false;
        }
        self.promises
            .retain(|p| p.node != ask.node || p.hash != ask.hash);
        self.promises.push(Promise {
            hash: ask.hash.clone(),
            node: ask.node.clone(),
            seq: ask.seq,
        });
        true
    }

    /// A holder confirmed. True: remove the content from the disk once this is saved. False:
    /// the question is void (an old one, or something changed meanwhile), keep it.
    pub fn confirmed(&mut self, hash: &str, seq: u64, net: &Net, now: u64) -> bool {
        self.tick(now);
        let Some(p) = self.pending.get(hash).filter(|p| p.ask.seq == seq) else {
            return false;
        };
        let same = self
            .users(hash, net.period_ms)
            .iter()
            .all(|r| p.ask.refs.contains(r));
        if self.stopped || !same {
            self.refused(hash, seq, now);
            return false;
        }
        let skip = p.skip.clone();
        self.pending.remove(hash);
        for r in skip {
            self.marks.insert(r, Mark::Skip);
        }
        self.hold(now, |h| {
            h.leaving.remove(hash);
            h.files.remove(hash);
        });
        true
    }

    /// The holder refused or did not answer: this device keeps its copy.
    pub fn refused(&mut self, hash: &str, seq: u64, now: u64) {
        if self.pending.get(hash).is_some_and(|p| p.ask.seq == seq) {
            self.pending.remove(hash);
            self.hold(now, |h| {
                h.leaving.remove(hash);
            });
        }
    }

    // ------------------------------------------------------------ records of others

    /// Takes the records of another device. The caller checked that it may write them.
    pub fn merge(&mut self, other: &Records, now: u64) {
        self.tick(now);
        let own = self.mine().cloned().unwrap_or_default();
        let before = self.rewritten(other);
        if !self.records.merge(other) {
            return;
        }
        self.restart_periods(before);
        // a restored copy of this device: go on above what others remember of it
        let seen = self.mine().map_or(0, |h| h.seq);
        self.records.holdings.insert(self.me.clone(), own);
        let me = &self.me;
        let used = self
            .records
            .entries
            .values()
            .flat_map(|e| {
                let v = e.versions.iter().map(|v| &v.ver);
                v.chain(e.deletions.iter().map(|d| &d.at))
            })
            .filter(|v| v.by == *me)
            .map(|v| v.ts)
            .max();
        self.last_ts = self.last_ts.max(used.unwrap_or(0));
        if self.mine().is_some_and(|h| h.seq < seen) {
            self.hold(now.max(seen + 1), |_| {});
        } else {
            self.changed(now);
        }
    }

    /// Versions known here that `other` has with other content, and their content here.
    fn rewritten(&self, other: &Records) -> Vec<(Ref, String)> {
        let theirs = other.versions();
        let changes = theirs.filter_map(|(r, v)| {
            let mine = self.records.version(&r)?;
            (mine.hash != v.hash).then(|| (r, mine.hash.clone()))
        });
        changes.collect()
    }

    /// Content that lost a version, and versions that got other content, are kept for a whole
    /// period from now: whoever sends such records does not end a period with them.
    fn restart_periods(&mut self, before: Vec<(Ref, String)>) {
        let mut refs: HashSet<Ref> = HashSet::new();
        let mut lost: HashSet<String> = HashSet::new();
        for (r, hash) in before {
            if self.records.version(&r).is_some_and(|v| v.hash != hash) {
                refs.insert(r);
                lost.insert(hash);
            }
        }
        if refs.is_empty() {
            return;
        }
        let records = &self.records;
        let now = self.elapsed;
        for (r, t) in &mut self.retired {
            let of_lost = || records.version(r).is_some_and(|v| lost.contains(&v.hash));
            if refs.contains(r) || of_lost() {
                *t = now;
            }
        }
    }

    /// Takes what a storage device says it has. `id_of` gives the id it keeps content under:
    /// for Private a keyed one, as a plain hash would tell it which files the user has.
    pub fn merge_storage(&mut self, s: &Storage, id_of: &dyn Fn(&str) -> String, now: u64) {
        self.tick(now);
        let files = self.records.by_hash().into_keys();
        let h = Holding {
            node: s.node().into(),
            seq: s.seq(),
            files: files
                .filter(|h| s.contents().contains(&id_of(h)))
                .map(String::from)
                .collect(),
            leaving: BTreeSet::new(),
        };
        if h.node != self.me && self.records.merge_holding(&h) {
            self.changed(now);
        }
    }

    // ------------------------------------------------------------ what to do

    /// The mark of every version: its own, else inherited from what it was made from.
    fn marks_of_all(&self) -> HashMap<Ref, Mark> {
        let mut all: Vec<(Ref, &Version)> = self.records.versions().collect();
        // parents have lower stamps
        all.sort_by(|a, b| a.0.ver.cmp(&b.0.ver));
        let mut out: HashMap<Ref, Mark> = HashMap::new();
        for (r, v) in all {
            let inherited = || v.parents.iter().filter_map(|p| out.get(p)).max().copied();
            if let Some(m) = self.marks.get(&r).copied().or_else(inherited) {
                out.insert(r, m);
            }
        }
        out
    }

    fn mark(&self, x: &Item, marks: &HashMap<Ref, Mark>) -> Option<Mark> {
        x.heads.iter().filter_map(|r| marks.get(r)).max().copied()
    }

    fn wants(&self, x: &Item, marks: &HashMap<Ref, Mark>, net: &Net) -> bool {
        if net.storage.contains(&self.me) {
            return true;
        }
        match self.mark(x, marks) {
            Some(m) => m == Mark::Want,
            None => self.autosync,
        }
    }

    /// Content of earlier versions of wanted items whose new content has not arrived: what
    /// this device shows until then.
    fn awaited(&self, net: &Net, marks: &HashMap<Ref, Mark>) -> HashSet<String> {
        let waiting: Vec<Ref> = items(&self.records)
            .into_iter()
            .filter(|x| !x.is_dir() && !self.holds(&x.hash) && self.wants(x, marks, net))
            .flat_map(|x| x.heads)
            .collect();
        self.records
            .ancestry(&waiting)
            .iter()
            .filter_map(|r| self.records.version(r))
            .map(|v| v.hash.clone())
            .collect()
    }

    fn holders(&self, hash: &str, net: &Net) -> Vec<String> {
        self.records
            .holdings
            .values()
            .filter(|h| net.members.contains(&h.node) && h.files.contains(hash))
            .map(|h| h.node.clone())
            .collect()
    }

    /// The list with what this device has of it.
    pub fn list(&self, net: &Net) -> Vec<Listed> {
        let marks = self.marks_of_all();
        items(&self.records)
            .into_iter()
            .map(|item| {
                let wanted = self.wants(&item, &marks, net);
                Listed {
                    wanted,
                    here: item.is_dir() || (wanted && self.holds(&item.hash)),
                    holders: self.holders(&item.hash, net),
                    item,
                }
            })
            .collect()
    }

    /// Deleted files in their period, as long as someone has the content.
    pub fn recently_deleted(&self, net: &Net) -> Vec<Ref> {
        let held = self.held_by_members(net);
        self.records
            .heads()
            .into_iter()
            .filter(|(r, v)| {
                self.records.is_deleted(r)
                    && !self.expired(r, net.period_ms)
                    && (v.is_dir() || held.contains(&v.hash))
            })
            .map(|(r, _)| r)
            .collect()
    }

    /// How long a deleted or replaced version is still kept here; none for a current one.
    pub fn left(&self, r: &Ref, net: &Net) -> Option<u64> {
        let t = self.retired.get(r)?;
        Some(net.period_ms.saturating_sub(self.elapsed - t))
    }

    /// Deleted and replaced versions that can be restored now and could not be with this
    /// shorter period.
    pub fn lost_with(&self, period_ms: u64, net: &Net) -> usize {
        let held = self.held_by_members(net);
        self.records
            .versions()
            .filter(|(r, v)| {
                self.retired.contains_key(r)
                    && !v.is_dir()
                    && held.contains(&v.hash)
                    && !self.expired(r, net.period_ms)
                    && self.expired(r, period_ms)
            })
            .count()
    }

    /// What no member but `node` has.
    pub fn only_on(&self, node: &str, net: &Net) -> OnlyOn {
        let mut others = net.clone();
        others.members.remove(node);
        let (held, mine) = (
            self.held_by_members(&others),
            self.records.holdings.get(node),
        );
        let only = |h: &String| !held.contains(h) && mine.is_some_and(|m| m.files.contains(h));
        let mut out = OnlyOn::default();
        for x in items(&self.records) {
            if !x.is_dir() && only(&x.hash) {
                out.files += 1;
                out.bytes += x.size;
            }
        }
        let old = self.records.versions().filter(|(r, v)| {
            self.retired.contains_key(r)
                && !v.is_dir()
                && only(&v.hash)
                && !self.expired(r, net.period_ms)
        });
        out.old = old.count();
        out
    }

    fn held_by_members(&self, net: &Net) -> HashSet<&String> {
        self.records
            .holdings
            .values()
            .filter(|h| net.members.contains(&h.node))
            .flat_map(|h| &h.files)
            .collect()
    }

    /// Earlier versions of the item at `path`, newest first.
    pub fn history(&self, path: &str) -> Res<Vec<Ref>> {
        let heads = self.find(path)?.heads;
        let mut all: Vec<Ref> = self.records.ancestry(&heads).into_iter().collect();
        all.retain(|r| !heads.contains(r) && self.records.version(r).is_some());
        all.sort_by(|a, b| b.ver.cmp(&a.ver));
        Ok(all)
    }

    /// Content to bring here: of wanted items; on a storage device also of deleted files and
    /// old versions in their period.
    pub fn fetches(&self, net: &Net) -> Vec<Fetch> {
        if self.stopped {
            return vec![];
        }
        let marks = self.marks_of_all();
        let mut need: BTreeMap<String, u64> = items(&self.records)
            .into_iter()
            .filter(|x| !x.is_dir() && self.wants(x, &marks, net))
            .map(|x| (x.hash, x.size))
            .collect();
        if net.storage.contains(&self.me) {
            for (r, v) in self.records.versions() {
                if !v.is_dir() && !self.expired(&r, net.period_ms) {
                    need.insert(v.hash.clone(), v.size);
                }
            }
        }
        need.into_iter()
            .filter(|(h, _)| !self.holds(h))
            .map(|(hash, size)| {
                let mut from = self.holders(&hash, net);
                from.retain(|n| *n != self.me && net.online.contains(n));
                Fetch { hash, size, from }
            })
            .collect()
    }

    /// Lets go of the content whose period is over. Remove it from the disk once this is
    /// saved. Content no record mentions is never in it.
    pub fn purge(&mut self, net: &Net, now: u64) -> Vec<String> {
        self.tick(now);
        if self.stopped {
            return vec![];
        }
        let awaited = self.awaited(net, &self.marks_of_all());
        let held = self.held();
        let gone: Vec<String> = self
            .over(held.iter(), net.period_ms)
            .into_iter()
            .filter(|h| !awaited.contains(h))
            .collect();
        if !gone.is_empty() {
            for h in &gone {
                self.pending.remove(h);
            }
            self.hold(now, |h| {
                h.files.retain(|x| !gone.contains(x));
                h.leaving.retain(|x| !gone.contains(x));
            });
        }
        gone
    }

    /// Those of `hashes` that versions here mention, all of them past their period.
    fn over<'a>(&self, hashes: impl Iterator<Item = &'a String>, period_ms: u64) -> Vec<String> {
        let users = self.records.by_hash();
        hashes
            .filter(|h| {
                users
                    .get(h.as_str())
                    .is_some_and(|refs| refs.iter().all(|r| self.expired(r, period_ms)))
            })
            .cloned()
            .collect()
    }

    /// Content storage device `s` lacks and someone has: every storage device is complete on
    /// its own, so what only another one has is passed on by a device with access. `from`
    /// starts with this device if the content is here. An old version `s` already purged is
    /// not sent again.
    pub fn to_store(&self, s: &Storage, id_of: &dyn Fn(&str) -> String, net: &Net) -> Vec<Fetch> {
        let mut need: BTreeMap<&str, u64> = BTreeMap::new();
        for (r, v) in self.records.versions().filter(|(_, v)| !v.is_dir()) {
            let old = self.retired.contains_key(&r);
            let id = id_of(&v.hash);
            let again = || s.was_purged(&id, r.ver.ts);
            let keep = !old || (!self.expired(&r, net.period_ms) && !again());
            if keep && !s.contents().contains(&id) {
                need.insert(&v.hash, v.size);
            }
        }
        need.into_iter()
            .map(|(hash, size)| {
                let mut from = self.holders(hash, net);
                from.retain(|n| match *n == self.me {
                    true => !self.stopped,
                    false => net.online.contains(n),
                });
                from.sort_by_key(|n| *n != self.me);
                Fetch {
                    hash: hash.into(),
                    size,
                    from,
                }
            })
            .filter(|f| !f.from.is_empty())
            .collect()
    }

    /// Content storage device `s` can purge. Only valid after merging all records kept on
    /// it: pass the revision they were read at to [`Storage::purge`]. If one of them cannot
    /// be read, nothing may be purged; see [`Storage::forget_records`].
    pub fn purgeable(&self, s: &Storage, id_of: &dyn Fn(&str) -> String, net: &Net) -> Vec<Purge> {
        self.records
            .by_hash()
            .into_iter()
            .filter_map(|(hash, refs)| {
                let id = id_of(hash);
                let over = s.contents().contains(&id)
                    && refs.iter().all(|r| self.expired(r, net.period_ms));
                let up_to = refs.iter().map(|r| r.ver.ts).max()?;
                over.then_some(Purge { id, up_to })
            })
            .collect()
    }
}

/// A fresh id for a new entry: 16 random bytes, base32.
pub fn new_id() -> String {
    crate::ids::new_id()
}

fn path_of(path: &str) -> Res<String> {
    match normalize(path)? {
        p if p.is_empty() => Err(PathError::Invalid.into()),
        p => Ok(p),
    }
}

/// Maps with keys that are not strings, as lists of pairs (JSON has only string keys).
mod pairs {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::collections::BTreeMap;

    pub fn serialize<K: Serialize, V: Serialize, S: Serializer>(
        m: &BTreeMap<K, V>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.collect_seq(m)
    }

    pub fn deserialize<'de, K, V, D>(d: D) -> Result<BTreeMap<K, V>, D::Error>
    where
        K: Deserialize<'de> + Ord,
        V: Deserialize<'de>,
        D: Deserializer<'de>,
    {
        Ok(Vec::<(K, V)>::deserialize(d)?.into_iter().collect())
    }
}
