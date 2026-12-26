//! Public on the disk of this device, kept in step with the file engine (`docs/files.md`).
//!
//! Programs change these files directly, so the folder is looked at ([`Space::scan`]) and what
//! is found goes to the engine; what the engine decides goes to the folder (`Work::settle`).
//! Content is never overwritten or removed in place: it moves to [`KEPT_DIR`] in the same
//! folder first, and is deleted there only when the engine let it go and that is saved.
//!
//! State is one file, `<data>/files/public.json`, written before anything that relies on it is
//! sent or deleted. After a crash the next scan finds what was under way.
use super::engine::{
    Ask, Content, Engine, EngineError, Fetch, Found, Holding, Item, NameRules, Net, Records, Ref,
    Removal, Scan, fold_case, items, local_paths, new_id,
};
use super::path::normalize;
use super::private::Hasher;
use super::public::PublicFiles;
use super::root::PART_PREFIX;
use super::{FileKind, FilesError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::watch;

pub use super::root::KEPT_DIR;

/// In [`KEPT_DIR`]: says that this is the folder the state is about, not an empty mount point
/// or another folder.
pub(super) const MARK: &str = "id";

/// A file changed less than this ago may still be being written.
const QUIET: Duration = Duration::from_secs(2);

/// A file saved again and again becomes a new version at most this often.
const VERSION_EVERY: Duration = Duration::from_secs(60);

/// A scan hands over what it has hashed at least this often, so a first scan of many large
/// files shows progress and is not lost with a restart.
const HAND_OVER: Duration = Duration::from_secs(5);

/// The time the engine counts is saved at least this often.
const SAVE_EVERY: Duration = Duration::from_secs(3600);

/// Bytes of entries in one [`Changes`].
const CHANGES_BYTES: usize = 8 * 1024 * 1024;

/// A file on the disk as last seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Seen {
    size: u64,
    /// Modified time in nanoseconds.
    time: u64,
    hash: String,
    /// The version it shows.
    item: Ref,
    /// Its path in the list.
    at: String,
    /// It was read moments after it had changed. A change right after that can have the same
    /// time (some drives count in steps of 2 s), so it is read once more later.
    #[serde(default)]
    fresh: bool,
}

#[derive(Serialize, Deserialize)]
struct State {
    engine: Engine,
    /// By local path.
    files: BTreeMap<String, Seen>,
    /// Local folders that were there.
    dirs: BTreeSet<String>,
    /// Folders of the list that a program removed here; not made again until needed.
    hidden: BTreeSet<String>,
    /// Files that are in the list but were removed here, by their path: a new file there is
    /// a change of that one, as a program that saves by removing first makes.
    #[serde(default)]
    removed: BTreeMap<String, Ref>,
    /// Content in [`KEPT_DIR`].
    kept: BTreeSet<String>,
    /// What [`MARK`] says; empty until a folder was taken into use.
    root: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Stat {
    size: u64,
    time: u64,
}

impl Stat {
    fn of(md: &fs::Metadata) -> Self {
        let t = md.modified().ok();
        let t = t.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        Self {
            size: md.len(),
            time: t.map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX)),
        }
    }

    fn at(p: &Path) -> Option<Self> {
        let md = fs::symlink_metadata(p).ok()?;
        md.is_file().then(|| Self::of(&md))
    }

    fn modified_ms(self) -> i64 {
        i64::try_from(self.time / 1_000_000).unwrap_or(i64::MAX)
    }

    /// Changed a moment ago. A time in the future says nothing.
    fn is_fresh(self) -> bool {
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let time = Duration::from_nanos(self.time);
        now.unwrap_or_default().abs_diff(time) < QUIET
    }
}

impl Seen {
    fn is(&self, s: Stat) -> bool {
        self.size == s.size && self.time == s.time
    }
}

/// A line of the Public list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    /// Unix milliseconds.
    pub modified: i64,
    /// The version shown; none for a folder and for a file that is still being read.
    pub shown: Option<Ref>,
    pub here: bool,
    /// Path on the disk of this device.
    pub local: Option<String>,
    /// Devices that have the content.
    pub holders: Vec<String>,
}

/// A deleted file or an earlier version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Old {
    pub shown: Ref,
    pub path: String,
    pub kind: FileKind,
    pub size: u64,
    pub modified: i64,
    /// The device that made this version.
    pub by: String,
    /// When it was made.
    pub ts: u64,
    pub hash: String,
    pub holders: Vec<String>,
    /// Milliseconds until it is gone; none for the current version.
    pub left: Option<u64>,
    /// Name of the device that made it, at that time.
    pub device: String,
    /// For a deleted one: the device that deleted it, and that deletion's stamp (consecutive
    /// for everything deleted together).
    pub deleted: Option<(String, u64)>,
}

/// What a device says it has, whole or as a step from the state `base`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldingStep {
    pub node: String,
    pub seq: u64,
    pub base: Option<u64>,
    pub add: BTreeSet<String>,
    pub remove: BTreeSet<String>,
    pub leaving: BTreeSet<String>,
}

/// What another device knows already.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Since {
    /// [`Changes::run`] and [`Changes::upto`] of the last answer.
    pub run: String,
    pub upto: u64,
    /// The `seq` of every holding it has.
    pub holdings: BTreeMap<String, u64>,
}

/// Records that changed since then.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Changes {
    pub run: String,
    pub upto: u64,
    /// There is more: ask again with this `upto`.
    pub more: bool,
    pub records: Records,
    pub holdings: Vec<HoldingStep>,
}

/// Steps kept for each device to answer [`Since`] with.
const STEPS: usize = 64;

/// What changed since this process started, so that devices ask only for that. Lives in memory:
/// after a restart they read everything once.
struct Journal {
    run: String,
    next: u64,
    /// The versions, and the number of deletions and of what those cover, by entry.
    prints: HashMap<String, (u64, usize, usize)>,
    changed: HashMap<String, u64>,
    order: BTreeMap<u64, String>,
    last: BTreeMap<String, Holding>,
    steps: HashMap<String, Vec<HoldingStep>>,
}

impl Journal {
    fn new() -> Self {
        Self {
            run: new_id(),
            next: 1,
            prints: HashMap::new(),
            changed: HashMap::new(),
            order: BTreeMap::new(),
            last: BTreeMap::new(),
            steps: HashMap::new(),
        }
    }

    fn note(&mut self, r: &Records) {
        for (id, e) in &r.entries {
            let seen = e.deletions.iter().map(|d| d.seen.len()).sum();
            // a version can be replaced by another one with its stamp
            let mut h = std::hash::DefaultHasher::new();
            e.versions.iter().for_each(|v| v.print(&mut h));
            let print = (std::hash::Hasher::finish(&h), e.deletions.len(), seen);
            if self.prints.get(id) == Some(&print) {
                continue;
            }
            self.prints.insert(id.clone(), print);
            if let Some(old) = self.changed.insert(id.clone(), self.next) {
                self.order.remove(&old);
            }
            self.order.insert(self.next, id.clone());
            self.next += 1;
        }
        for (node, h) in &r.holdings {
            let step = match self.last.get(node) {
                Some(x) if x == h => continue,
                Some(x) if x.seq < h.seq => HoldingStep {
                    base: Some(x.seq),
                    add: h.files.difference(&x.files).cloned().collect(),
                    remove: x.files.difference(&h.files).cloned().collect(),
                    ..whole(h)
                },
                _ => {
                    self.steps.remove(node);
                    self.last.insert(node.clone(), h.clone());
                    continue;
                }
            };
            let l = self.steps.entry(node.clone()).or_default();
            l.push(step);
            if l.len() > STEPS {
                l.remove(0);
            }
            self.last.insert(node.clone(), h.clone());
        }
    }

    /// The way from `seq` to the present holding of `node`, if it is known.
    fn way(&self, node: &str, seq: u64) -> Option<HoldingStep> {
        let l = self.steps.get(node)?;
        let i = l.iter().position(|s| s.base == Some(seq))?;
        let (mut add, mut remove) = (BTreeSet::new(), BTreeSet::new());
        for s in &l[i..] {
            for h in &s.add {
                remove.remove(h);
                add.insert(h.clone());
            }
            for h in &s.remove {
                add.remove(h);
                remove.insert(h.clone());
            }
        }
        let last = l.last()?;
        Some(HoldingStep {
            base: Some(seq),
            add,
            remove,
            ..last.clone()
        })
    }

    fn since(&self, s: &Since, r: &Records) -> Changes {
        let from = if s.run == self.run { s.upto } else { 0 };
        let mut out = Changes {
            run: self.run.clone(),
            upto: from,
            ..Default::default()
        };
        let mut bytes = 0;
        for (at, id) in self.order.range(from + 1..) {
            if bytes > CHANGES_BYTES {
                out.more = true;
                return out;
            }
            let Some(e) = r.entries.get(id) else { continue };
            // about what JSON takes
            bytes += 120
                + e.versions
                    .iter()
                    .map(|v| 350 + v.path.len() + 150 * v.parents.len())
                    .sum::<usize>()
                + e.deletions
                    .iter()
                    .map(|d| 150 + 100 * d.seen.len())
                    .sum::<usize>();
            out.records.entries.insert(id.clone(), e.clone());
            out.upto = *at;
        }
        for (node, h) in &r.holdings {
            let step = match s.holdings.get(node) {
                Some(seq) if *seq >= h.seq => continue,
                Some(seq) => self.way(node, *seq),
                None => None,
            };
            out.holdings.push(step.unwrap_or_else(|| whole(h)));
        }
        out
    }
}

fn whole(h: &Holding) -> HoldingStep {
    HoldingStep {
        node: h.node.clone(),
        seq: h.seq,
        base: None,
        add: h.files.clone(),
        remove: BTreeSet::new(),
        leaving: h.leaving.clone(),
    }
}

/// What a scan left for later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Scanned {
    /// Files that are being written, or were saved a moment ago: look again after this.
    pub again: Option<Duration>,
}

/// What [`Space::remove`] needs next.
#[derive(Debug, PartialEq, Eq)]
pub enum Removed {
    Done,
    /// Questions for other holders, see [`Engine::remove`].
    Ask(Vec<Ask>),
}

pub struct Space {
    dir: PathBuf,
    state: Mutex<Option<State>>,
    journal: Mutex<Journal>,
    me: String,
    net: RwLock<Net>,
    /// Name of this device once the node told it; the saved state knows the last one.
    device: RwLock<Option<String>>,
    /// One scan at a time.
    scanning: Mutex<()>,
    /// Revision of the engine in the file, and when it was written.
    saved: Mutex<Option<(u64, Instant)>>,
    /// Files on the disk that are not in the engine yet.
    waiting: Mutex<BTreeMap<String, Stat>>,
    /// What could not be written, logged already.
    blocked: Mutex<HashSet<String>>,
    changed: watch::Sender<u64>,
    #[cfg(test)]
    pub(crate) rules: Mutex<Option<NameRules>>,
}

fn io(e: impl std::fmt::Display) -> FilesError {
    FilesError::Io(std::io::Error::other(e.to_string()))
}

impl From<EngineError> for FilesError {
    fn from(e: EngineError) -> Self {
        match e {
            EngineError::NotFound => FilesError::NotFound,
            EngineError::Taken => FilesError::Exists,
            EngineError::Changed => FilesError::Changed,
            EngineError::NotHere | EngineError::Promised => FilesError::Busy,
            EngineError::StorageDevice => FilesError::KeepsAll,
            EngineError::Stopped => FilesError::Unavailable,
            EngineError::Stamp | EngineError::Invalid => FilesError::Invalid,
            EngineError::Path(p) => FilesError::Path(p),
        }
    }
}

fn now_ms() -> u64 {
    u64::try_from(crate::fsutil::now_ms()).unwrap_or(0)
}

/// Hashes the file at `p`; none if it changed meanwhile, is gone, or `stop` says so.
fn hash_file(p: &Path, stop: &dyn Fn() -> bool) -> std::io::Result<Option<(Stat, String)>> {
    let Some(before) = Stat::at(p) else {
        return Ok(None);
    };
    let mut f = match fs::File::open(p) {
        Ok(f) => f,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut h = Hasher::default();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if stop() {
            return Ok(None);
        }
        h.update(&buf[..n]);
    }
    let same = Stat::at(p) == Some(before) && h.len() == before.size;
    Ok(same.then(|| (before, h.finish())))
}

/// Moves `from` to `to` in the same folder tree; never replaces a file.
fn move_new(from: &Path, to: &Path) -> std::io::Result<()> {
    match fs::hard_link(from, to) {
        Ok(()) => return fs::remove_file(from),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return Err(e),
        Err(_) => {} // no hard links here
    }
    if fs::symlink_metadata(to).is_ok() {
        return Err(ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

fn parent(path: &str) -> Option<&str> {
    path.rfind('/').map(|i| &path[..i])
}

fn above(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(parent(path), |p| parent(p))
}

fn below(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir).is_some_and(|r| r.starts_with('/'))
}

struct Found1 {
    local: String,
    stat: Stat,
    hash: String,
}

/// The state while it is locked, with the folder it is about.
struct Work<'a> {
    sp: &'a Space,
    disk: &'a PublicFiles,
    root: PathBuf,
    net: Net,
    st: &'a mut State,
    /// The disk did not look as expected: scan again.
    stale: bool,
    /// Folders that cannot be read now: nothing below them counts as gone.
    blind: BTreeSet<String>,
}

impl Space {
    /// `data`: Octo's data folder. Nothing is read before the first use.
    pub fn new(data: &Path, me: &str) -> Self {
        let mine: BTreeSet<String> = [me.to_string()].into();
        Self {
            dir: data.join("files"),
            state: Mutex::new(None),
            journal: Mutex::new(Journal::new()),
            me: me.into(),
            net: RwLock::new(Net {
                members: mine.clone(),
                online: mine,
                storage: BTreeSet::new(),
                period_ms: 30 * super::engine::DAY_MS,
            }),
            device: RwLock::new(None),
            scanning: Mutex::new(()),
            saved: Mutex::new(None),
            waiting: Mutex::new(BTreeMap::new()),
            blocked: Mutex::new(HashSet::new()),
            changed: watch::Sender::new(0),
            #[cfg(test)]
            rules: Mutex::new(None),
        }
    }

    /// Changes after every change of the records or the folder.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// The network as the node sees it now.
    pub fn set_net(&self, net: Net) {
        *self.net.write().unwrap_or_else(|e| e.into_inner()) = net;
    }

    pub fn net(&self) -> Net {
        self.net.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn file(&self) -> PathBuf {
        self.dir.join("public.json")
    }

    fn load(&self) -> Result<State, FilesError> {
        let device = self.device.read().unwrap_or_else(|e| e.into_inner());
        let new = || State {
            engine: Engine::new(&self.me, device.as_deref().unwrap_or("octo")),
            files: BTreeMap::new(),
            dirs: BTreeSet::new(),
            hidden: BTreeSet::new(),
            removed: BTreeMap::new(),
            kept: BTreeSet::new(),
            root: String::new(),
        };
        let mut st = match fs::read(self.file()) {
            // Never started anew over a state that cannot be read: that would bring back
            // deleted files and lose old versions.
            Ok(b) => serde_json::from_slice::<State>(&b).map_err(|e| {
                eprintln!("octo: {}: {e}", self.file().display());
                FilesError::Corrupt
            })?,
            Err(e) if e.kind() == ErrorKind::NotFound => new(),
            Err(e) => return Err(e.into()),
        };
        // what the disk has is found by the scan that follows; until then nothing changed
        let held = |st: &State| {
            let h = st.engine.records().holdings.get(&self.me);
            h.map(|h| h.files.clone()).unwrap_or_default()
        };
        let had = Scan::Found(held(&st));
        if let Some(d) = device.as_deref() {
            st.engine.set_device(d);
        }
        st.engine.start(&had, now_ms());
        self.save(&st)?;
        Ok(st)
    }

    fn save(&self, st: &State) -> Result<(), FilesError> {
        fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join("public.json.tmp");
        let mut f = std::io::BufWriter::new(fs::File::create(&tmp)?);
        serde_json::to_writer(&mut f, st).map_err(io)?;
        f.flush()?;
        f.get_ref().sync_all()?;
        drop(f);
        fs::rename(&tmp, self.file())?;
        let mut saved = self.saved.lock().unwrap_or_else(|e| e.into_inner());
        *saved = Some((st.engine.rev(), Instant::now()));
        Ok(())
    }

    fn journal(&self) -> MutexGuard<'_, Journal> {
        self.journal.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `f` on the state. If it fails half way, what is in memory is dropped and the saved
    /// state is loaded again.
    fn with<T>(
        &self,
        disk: &PublicFiles,
        f: impl FnOnce(&mut Work) -> Result<T, FilesError>,
    ) -> Result<T, FilesError> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            let st = self.load()?;
            self.journal().note(st.engine.records());
            *g = Some(st);
        }
        let Some(st) = g.as_mut() else {
            return Err(FilesError::Corrupt);
        };
        let rev = st.engine.rev();
        let mut w = Work {
            sp: self,
            disk,
            root: disk.root().to_path_buf(),
            net: self.net(),
            st,
            stale: false,
            blind: BTreeSet::new(),
        };
        let r = f(&mut w);
        let stale = w.stale;
        if r.is_err() && st.engine.rev() != rev {
            // refused or failed after a change that may not be saved
            *g = None;
        } else if st.engine.rev() != rev || stale {
            self.journal().note(st.engine.records());
            self.changed.send_modify(|n| *n += 1);
        }
        r
    }

    /// Reads without changing anything.
    fn read<T>(
        &self,
        disk: &PublicFiles,
        f: impl FnOnce(&State, &Net) -> T,
    ) -> Result<T, FilesError> {
        self.with(disk, |w| Ok(f(w.st, &w.net)))
    }

    pub fn set_autosync(&self, disk: &PublicFiles, on: bool) -> Result<(), FilesError> {
        self.with(disk, |w| {
            w.st.engine.set_autosync(on);
            w.settle()
        })
    }

    pub fn set_device(&self, disk: &PublicFiles, name: &str) -> Result<(), FilesError> {
        *self.device.write().unwrap_or_else(|e| e.into_inner()) = Some(name.into());
        self.with(disk, |w| {
            w.st.engine.set_device(name);
            self.save(w.st)
        })
    }

    /// The Public folder is another one now, by the user's choice. `moved`: with everything
    /// that was in the old one, these under other names. Else the old folder keeps its files: they are not here any
    /// more, but nobody removed them.
    pub fn adopt(
        &self,
        disk: &PublicFiles,
        moved: Option<&super::root::Renamed>,
    ) -> Result<(), FilesError> {
        self.with(disk, |w| {
            w.st.root.clear();
            w.mark()?;
            if let Some(renamed) = moved {
                // what was there under these names is not Octo's
                let place = |l: &String| {
                    let to = renamed.place(Path::new(l));
                    let parts: Vec<_> = to.iter().map(|c| c.to_string_lossy()).collect();
                    parts.join("/")
                };
                let files = std::mem::take(&mut w.st.files).into_iter();
                w.st.files = files.map(|(l, s)| (place(&l), s)).collect();
                w.st.dirs = w.st.dirs.iter().map(place).collect();
            } else {
                w.st.files.clear();
                w.st.dirs.clear();
                w.st.kept.clear();
                w.st.engine.leave_folder(now_ms());
            }
            self.save(w.st)
        })
    }

    /// This device left its network, see [`Engine::leave_network`]. Leaves the disk alone, so
    /// that it also works while the folder moves.
    pub fn leave_network(&self, disk: &PublicFiles) -> Result<(), FilesError> {
        self.with(disk, |w| {
            w.st.engine.leave_network(now_ms());
            // entries that went are not told as changes
            *self.journal() = Journal::new();
            self.save(w.st)
        })
    }

    /// Where the file at `path` of the list is on the disk, if it has another name there.
    pub fn local(&self, disk: &PublicFiles, path: &str) -> Result<Option<String>, FilesError> {
        self.with(disk, |w| Ok(w.seen_at(path).map(|(l, _)| l.clone())))
    }

    // ------------------------------------------------------------ looking at the disk

    /// Looks for what programs changed. `all`: also files that are perhaps still being
    /// written. `stop`: the folder is about to move, look later.
    pub fn scan(
        &self,
        disk: &PublicFiles,
        all: bool,
        stop: &dyn Fn() -> bool,
    ) -> Result<Scanned, FilesError> {
        let _one = self.scanning.lock().unwrap_or_else(|e| e.into_inner());
        if !self.with(disk, |w| w.present())? {
            self.waiting().clear();
            return Ok(Scanned::default());
        }
        let dir = disk.dir()?;
        let (mut files, mut dirs) = (BTreeMap::new(), BTreeSet::new());
        let mut blind = BTreeSet::new();
        walk(&dir, "", &mut files, &mut dirs, &mut blind)?;
        let (known, recent) = self.with(disk, |w| {
            let known = w.st.files.clone();
            let since = now_ms().saturating_sub(VERSION_EVERY.as_millis() as u64);
            let recent: HashSet<String> = known
                .iter()
                .filter(|(_, s)| s.item.ver.by == self.me && s.item.ver.ts > since)
                .map(|(l, _)| l.clone())
                .collect();
            Ok((known, recent))
        })?;
        let mut again: Option<Duration> = None;
        let mut todo = vec![];
        let mut later = BTreeMap::new();
        for (local, stat) in &files {
            let same = known.get(local).filter(|s| s.is(*stat));
            if same.is_some_and(|s| !s.fresh) || normalize(local).is_err() {
                continue;
            }
            let wait = match all || (same.is_some() && !stat.is_fresh()) {
                true => None,
                false if stat.is_fresh() => Some(QUIET),
                false if recent.contains(local) => Some(VERSION_EVERY),
                false => None,
            };
            if !known.contains_key(local) || wait.is_some() {
                later.insert(local.clone(), *stat);
            }
            match wait {
                Some(w) => again = Some(again.map_or(w, |a| a.min(w))),
                None => todo.push(local.clone()),
            }
        }
        *self.waiting() = later;
        if !blind.is_empty() {
            let hidden = |l: &str| blind.contains(l) || above(l).any(|d| blind.contains(d));
            for (l, s) in known.iter().filter(|(l, _)| hidden(l)) {
                let (size, time) = (s.size, s.time);
                files.insert(l.clone(), Stat { size, time });
            }
        }
        let mut found = vec![];
        let mut since = Instant::now();
        for (i, local) in todo.iter().enumerate() {
            if stop() {
                return Err(FilesError::Moving);
            }
            match hash_file(&dir.join(local), stop) {
                Ok(Some((stat, hash))) => found.push(Found1 {
                    local: local.clone(),
                    stat,
                    hash,
                }),
                Ok(None) => again = Some(QUIET),
                Err(e) => {
                    eprintln!("octo: reading a Public file: {e}");
                    again = Some(VERSION_EVERY);
                }
            }
            if since.elapsed() > HAND_OVER && i + 1 < todo.len() {
                let part = std::mem::take(&mut found);
                self.with(disk, |w| w.take(part, &files, None))?;
                since = Instant::now();
            }
        }
        let stale = self.with(disk, |w| {
            w.blind = blind;
            w.take(found, &files, Some(&dirs))?;
            Ok(w.stale)
        })?;
        if stale {
            again = Some(again.map_or(QUIET, |a| a.min(QUIET)));
        }
        Ok(Scanned { again })
    }

    fn waiting(&self) -> MutexGuard<'_, BTreeMap<String, Stat>> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ the list

    /// Whether the folder of this device is there.
    pub fn available(&self, disk: &PublicFiles) -> Result<bool, FilesError> {
        self.read(disk, |st, _| !st.engine.is_stopped())
    }

    pub fn list(&self, disk: &PublicFiles) -> Result<Vec<Line>, FilesError> {
        let waiting = self.waiting().clone();
        self.read(disk, |st, net| {
            let local: HashMap<&str, &String> =
                st.files.iter().map(|(l, s)| (s.at.as_str(), l)).collect();
            let mut out: Vec<Line> = st
                .engine
                .list(net)
                .into_iter()
                .filter(|l| {
                    l.item.is_dir() || !l.holders.is_empty() || held(&st.engine, &l.item, net)
                })
                .map(|l| {
                    let dir = l.item.is_dir();
                    Line {
                        kind: kind(&l.item.hash),
                        size: l.item.size,
                        modified: l.item.modified,
                        shown: (!dir).then(|| l.item.heads[0].clone()),
                        here: l.here && !st.hidden.contains(&l.item.path),
                        local: local.get(l.item.path.as_str()).map(|p| p.to_string()),
                        holders: l.holders,
                        path: l.item.path,
                    }
                })
                .collect();
            let there: HashSet<String> = out.iter().map(|l| l.path.clone()).collect();
            for (local, stat) in waiting {
                // read since then, and gone again: deleted or renamed
                let on_disk = || Stat::at(&disk.root().join(&local)).is_some();
                if !st.files.contains_key(&local) && !there.contains(&local) && on_disk() {
                    out.push(Line {
                        path: local.clone(),
                        kind: FileKind::File,
                        size: stat.size,
                        modified: stat.modified_ms(),
                        shown: None,
                        here: true,
                        local: Some(local),
                        holders: vec![],
                    });
                }
            }
            // folders exist by their files, too
            let mut dirs: BTreeSet<String> = BTreeSet::new();
            for l in &out {
                dirs.extend(above(&l.path).map(String::from));
            }
            for path in dirs.into_iter().filter(|d| !there.contains(d)) {
                let inside = |l: &&Line| below(&l.path, &path);
                out.push(Line {
                    kind: FileKind::Dir,
                    size: 0,
                    modified: out
                        .iter()
                        .filter(inside)
                        .map(|l| l.modified)
                        .max()
                        .unwrap_or(0),
                    shown: None,
                    here: out.iter().filter(inside).any(|l| l.here),
                    local: None,
                    holders: vec![],
                    path,
                });
            }
            out.sort_by(|a, b| a.path.split('/').cmp(b.path.split('/')));
            out
        })
    }

    /// The version of the file at `path` in the list.
    pub fn shown(&self, disk: &PublicFiles, path: &str) -> Result<Option<Ref>, FilesError> {
        self.read(disk, |st, _| head(&st.engine, path))
    }

    pub fn deleted(&self, disk: &PublicFiles) -> Result<Vec<Old>, FilesError> {
        self.read(disk, |st, net| {
            let mut out: Vec<Old> = st
                .engine
                .recently_deleted(net)
                .iter()
                .filter_map(|r| old(&st.engine, r, net))
                .collect();
            out.sort_by_key(|o| std::cmp::Reverse(o.deleted.as_ref().map(|d| d.1)));
            out
        })
    }

    /// The current version of the file at `path`, then the earlier ones someone still has.
    pub fn versions(&self, disk: &PublicFiles, path: &str) -> Result<Vec<Old>, FilesError> {
        self.read(disk, |st, net| {
            let Some(now) = head(&st.engine, path) else {
                return Err(FilesError::NotFound);
            };
            let mut out: Vec<Old> = old(&st.engine, &now, net).into_iter().collect();
            let mut last = out.first().map(|o| o.hash.clone()).unwrap_or_default();
            for r in st.engine.history(path)? {
                let Some(o) = old(&st.engine, &r, net) else {
                    continue;
                };
                // a rename is a version with the same content: nothing to go back to
                if o.hash != last && o.left != Some(0) && !o.holders.is_empty() {
                    last = o.hash.clone();
                    out.push(o);
                }
            }
            Ok(out)
        })?
    }

    pub fn lost_with(&self, disk: &PublicFiles, period_ms: u64) -> Result<usize, FilesError> {
        self.read(disk, |st, net| st.engine.lost_with(period_ms, net))
    }

    /// Whether any version, current or not, had this path and size: a device that runs an
    /// older Octo shows a file that is no news.
    pub fn knows(&self, disk: &PublicFiles) -> Result<HashSet<(String, u64)>, FilesError> {
        self.read(disk, |st, _| {
            let all = st.engine.records().entries.values();
            all.flat_map(|e| e.versions.iter().map(|v| (v.path.clone(), v.size)))
                .collect()
        })
    }

    /// How much of what `node` must keep as a storage device it has: bytes there and in all.
    pub fn progress(&self, disk: &PublicFiles, node: &str) -> Result<(u64, u64), FilesError> {
        self.read(disk, |st, net| {
            let r = st.engine.records();
            let has = r.holdings.get(node).map(|h| &h.files);
            let mut sizes: BTreeMap<&str, u64> = BTreeMap::new();
            for (id, e) in &r.entries {
                for v in e.versions.iter().filter(|v| !v.is_dir()) {
                    let at = Ref {
                        file_id: id.clone(),
                        ver: v.ver.clone(),
                    };
                    if st.engine.left(&at, net).is_none_or(|l| l > 0) {
                        sizes.insert(&v.hash, v.size);
                    }
                }
            }
            let someone = |h: &str| r.holdings.values().any(|x| x.files.contains(h));
            sizes.retain(|h, _| someone(h));
            let there = |h: &str| has.is_some_and(|s| s.contains(h));
            let done = sizes.iter().filter(|(h, _)| there(h)).map(|(_, n)| n);
            (done.sum(), sizes.values().sum())
        })
    }

    // ------------------------------------------------------------ what the user does

    /// Streams `src` into the file at `path` of the list. `new`: only if nothing is there.
    pub fn write(
        &self,
        disk: &PublicFiles,
        path: &str,
        src: &mut dyn Read,
        new: bool,
    ) -> Result<Line, FilesError> {
        let path = normalize(path)?;
        if path.is_empty() || path.split('/').any(super::public::is_own) {
            return Err(FilesError::Invalid);
        }
        disk.resolve(&path)?;
        // before the content is taken
        self.with(disk, |w| {
            w.look(&path)?;
            w.free_for(&path, new)
        })?;
        let (tmp, hash, size) = self.receive(disk, src)?;
        let r = self.with(disk, |w| {
            w.look(&path)?;
            w.free_for(&path, new)?;
            let modified = crate::fsutil::now_ms();
            w.keep(&tmp, &hash)?;
            let c = Content {
                hash: hash.clone(),
                size,
                modified,
            };
            let base = w.seen_at(&path).map(|(_, s)| s.item.clone());
            let r =
                w.st.engine
                    .write(&path, &c, base.as_ref(), &new_id(), now_ms())?;
            w.settle()?;
            Ok(Line {
                path: path.clone(),
                kind: FileKind::File,
                size,
                modified,
                shown: Some(r),
                here: true,
                local: w.seen_at(&path).map(|(l, _)| l.clone()),
                holders: vec![self.me.clone()],
            })
        });
        let _ = fs::remove_file(&tmp);
        r
    }

    /// Streams `src` into a temp file of the folder: its path, hash and size.
    fn receive(
        &self,
        disk: &PublicFiles,
        src: &mut dyn Read,
    ) -> Result<(PathBuf, String, u64), FilesError> {
        let dir = disk.dir()?.join(KEPT_DIR);
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        let tmp = dir.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4().simple()));
        let mut write = || -> Result<(String, u64), FilesError> {
            let mut f = fs::File::create_new(&tmp)?;
            let mut h = Hasher::default();
            let mut buf = vec![0u8; 256 * 1024];
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                h.update(&buf[..n]);
                f.write_all(&buf[..n])?;
            }
            f.sync_all()?;
            let size = h.len();
            Ok((h.finish(), size))
        };
        match write() {
            Ok((hash, size)) => Ok((tmp, hash, size)),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(match disk.dir() {
                    Err(FilesError::Unavailable) => FilesError::Unavailable,
                    _ => e,
                })
            }
        }
    }

    pub fn mkdir(&self, disk: &PublicFiles, path: &str) -> Result<(), FilesError> {
        let path = normalize(path)?;
        if path.is_empty() || path.split('/').any(super::public::is_own) {
            return Err(FilesError::Invalid);
        }
        disk.resolve(&path)?;
        self.with(disk, |w| {
            w.need_disk()?;
            w.look(&path)?;
            w.drop_ghost(&path)?;
            w.st.hidden
                .retain(|d| *d != path && !below(&path, d) && !below(d, &path));
            let list = items(w.st.engine.records());
            match list.iter().find(|x| x.path == path) {
                Some(x) if !x.is_dir() => return Err(FilesError::Exists),
                Some(_) => {}
                None if list.iter().any(|x| below(&x.path, &path)) => {}
                None => {
                    w.st.engine.mkdir(&path, &new_id(), now_ms())?;
                }
            }
            w.settle()
        })
    }

    /// Renames or moves a file or a folder. `shown`: the version the user saw, for a file.
    pub fn rename(
        &self,
        disk: &PublicFiles,
        from: &str,
        shown: Option<&Ref>,
        to: &str,
    ) -> Result<(), FilesError> {
        let (from, to) = (normalize(from)?, normalize(to)?);
        if to.split('/').any(super::public::is_own) {
            return Err(FilesError::Invalid);
        }
        if to.is_empty() || to == from || below(&to, &from) {
            return Err(FilesError::Invalid);
        }
        disk.resolve(&to)?;
        self.with(disk, |w| {
            w.need_disk()?;
            w.look(&from)?;
            w.look(&to)?;
            w.drop_ghost(&to)?;
            let shown = w.current(&from, shown)?;
            w.st.engine.rename(&from, shown.as_ref(), &to, now_ms())?;
            w.keep_parent(&from);
            w.settle()
        })
    }

    /// Delete everywhere.
    pub fn delete(
        &self,
        disk: &PublicFiles,
        path: &str,
        shown: Option<&Ref>,
    ) -> Result<(), FilesError> {
        let path = normalize(path)?;
        self.with(disk, |w| {
            w.look(&path)?;
            let shown = w.current(&path, shown)?;
            w.st.engine.delete(&path, shown.as_ref(), now_ms())?;
            w.keep_parent(&path);
            w.settle()
        })
    }

    /// Deletes a folder only if nothing is in it.
    pub fn delete_empty(&self, disk: &PublicFiles, path: &str) -> Result<(), FilesError> {
        let path = normalize(path)?;
        let full = self.read(disk, |st, _| {
            let l = items(st.engine.records());
            l.iter().any(|x| below(&x.path, &path))
        })?;
        match full {
            true => Err(FilesError::NotEmpty),
            false => self.delete(disk, &path, None),
        }
    }

    /// Remove from this device: a file, or everything in a folder. The answers of the holders
    /// asked go to [`Space::answered`].
    pub fn remove(
        &self,
        disk: &PublicFiles,
        path: &str,
        shown: Option<&Ref>,
    ) -> Result<Removed, FilesError> {
        let path = normalize(path)?;
        self.with(disk, |w| {
            w.need_disk()?;
            w.look(&path)?;
            w.current(&path, shown)?;
            let files: Vec<(String, Ref)> = items(w.st.engine.records())
                .into_iter()
                .filter(|x| !x.is_dir() && (x.path == path || below(&x.path, &path)))
                .map(|x| (x.path, x.heads[0].clone()))
                .collect();
            if files.is_empty() {
                return Err(FilesError::NotFound);
            }
            let mut asks = vec![];
            for (p, r) in files {
                if let Some((_, s)) = w.seen_at(&p) {
                    let was = s.item.clone();
                    w.st.removed.insert(p.clone(), was);
                }
                if let Removal::Ask(a) = w.st.engine.remove(&p, &r, &w.net, now_ms())? {
                    asks.push(a);
                }
            }
            // several questions, one state of the records
            let rev = w.st.engine.rev();
            asks.iter_mut().for_each(|a| a.rev = rev);
            w.settle()?;
            Ok(match asks.is_empty() {
                true => Removed::Done,
                false => Removed::Ask(asks),
            })
        })
    }

    /// The holders' answers: content and `seq` of the question, and whether one confirmed.
    /// Returns how many copies stay.
    pub fn answered(
        &self,
        disk: &PublicFiles,
        answers: &[(String, u64, bool)],
    ) -> Result<usize, FilesError> {
        self.with(disk, |w| {
            let mut stay = 0;
            for (hash, seq, yes) in answers {
                if !*yes {
                    w.st.engine.refused(hash, *seq, now_ms());
                    stay += 1;
                } else if !w.st.engine.confirmed(hash, *seq, &w.net, now_ms()) {
                    stay += 1;
                }
            }
            w.settle()?;
            Ok(stay)
        })
    }

    /// Get: the file, or everything in the folder, belongs on this device from now on.
    pub fn get(
        &self,
        disk: &PublicFiles,
        path: &str,
        shown: Option<&Ref>,
    ) -> Result<Vec<Fetch>, FilesError> {
        let path = normalize(path)?;
        self.with(disk, |w| {
            w.need_disk()?;
            w.current(&path, shown)?;
            w.st.hidden
                .retain(|d| *d != path && !below(d, &path) && !below(&path, d));
            let files: Vec<Item> = items(w.st.engine.records())
                .into_iter()
                .filter(|x| !x.is_dir() && (x.path == path || below(&x.path, &path)))
                .collect();
            if files.is_empty() {
                return Err(FilesError::NotFound);
            }
            for x in &files {
                w.st.engine.get(&x.path, &x.heads[0], now_ms())?;
            }
            w.settle()?;
            let hashes: HashSet<&str> = files.iter().map(|x| x.hash.as_str()).collect();
            let mut f = w.st.engine.fetches(&w.net);
            f.retain(|f| hashes.contains(f.hash.as_str()));
            Ok(f)
        })
    }

    /// Undoes [`Space::get`] of a file whose content did not come.
    pub fn unwant(&self, disk: &PublicFiles, path: &str) -> Result<(), FilesError> {
        let path = normalize(path)?;
        self.with(disk, |w| {
            let Some(x) = head(&w.st.engine, &path) else {
                return Ok(());
            };
            let v = w.st.engine.records().version(&x);
            // a version before is here and waits for this one
            let shown = w.seen_at(&path).is_some();
            if shown
                || w.net.storage.contains(&self.me)
                || v.is_some_and(|v| w.st.engine.has(&v.hash))
            {
                return Ok(());
            }
            w.st.engine.remove(&path, &x, &w.net, now_ms())?;
            w.settle()
        })
    }

    /// Brings back a deleted file, or an earlier version of the file at `onto`; its content
    /// must be here ([`Space::arrived`]).
    pub fn restore(
        &self,
        disk: &PublicFiles,
        what: &[Ref],
        onto: Option<(&str, &Ref)>,
    ) -> Result<(), FilesError> {
        self.with(disk, |w| {
            w.need_disk()?;
            if let Some((p, _)) = onto {
                w.look(p)?;
            }
            // folders first, outer ones before inner ones: else a file in one takes its name
            let mut what: Vec<&Ref> = what.iter().collect();
            what.sort_by_key(|r| {
                let v = w.st.engine.records().version(r);
                v.map(|v| (!v.is_dir(), v.path.len()))
            });
            for r in what {
                w.st.engine.restore(r, onto, now_ms())?;
            }
            w.st.hidden.clear();
            w.settle()
        })
    }

    // ------------------------------------------------------------ other devices

    pub fn since(&self, disk: &PublicFiles, s: &Since) -> Result<Changes, FilesError> {
        self.read(disk, |st, _| {
            let mut j = self.journal();
            j.note(st.engine.records());
            j.since(s, st.engine.records())
        })
    }

    /// The `seq` of every holding known here, for [`Since`].
    pub fn known(&self, disk: &PublicFiles) -> Result<BTreeMap<String, u64>, FilesError> {
        self.read(disk, |st, _| {
            let h = st.engine.records().holdings.iter();
            h.map(|(n, h)| (n.clone(), h.seq)).collect()
        })
    }

    /// Takes what another device answered, if it is `still` a member: asked here, so that
    /// nothing comes in after [`Space::leave_network`].
    pub fn merge(
        &self,
        disk: &PublicFiles,
        c: Changes,
        still: &dyn Fn() -> bool,
    ) -> Result<(), FilesError> {
        self.with(disk, |w| {
            if !still() {
                return Err(FilesError::Invalid);
            }
            let mut r = c.records;
            r.holdings.clear();
            for s in c.holdings {
                let mut h = Holding {
                    node: s.node.clone(),
                    seq: s.seq,
                    files: s.add,
                    leaving: s.leaving,
                };
                if let Some(base) = s.base {
                    let now = w.st.engine.records().holdings.get(&s.node);
                    // another device told a newer state meanwhile: the next round has it
                    let Some(now) = now.filter(|x| x.seq == base) else {
                        continue;
                    };
                    let stay = now.files.difference(&s.remove).cloned();
                    h.files.extend(stay);
                }
                r.holdings.insert(s.node, h);
            }
            if r.entries.is_empty() && r.holdings.is_empty() {
                return Ok(());
            }
            let rev = w.st.engine.rev();
            w.st.engine.merge(&r, now_ms());
            match w.st.engine.rev() == rev {
                true => Ok(()),
                false => w.settle(),
            }
        })
    }

    pub fn confirm(&self, disk: &PublicFiles, ask: &Ask) -> Result<bool, FilesError> {
        self.with(disk, |w| {
            let there = w.where_is(&ask.hash).is_some();
            let yes = w.st.engine.confirm(ask, there, now_ms());
            if yes {
                self.save(w.st)?;
            }
            Ok(yes)
        })
    }

    /// Where the content is on the disk, if it is still what was seen there.
    pub fn content(&self, disk: &PublicFiles, hash: &str) -> Result<PathBuf, FilesError> {
        self.with(disk, |w| w.where_is(hash).ok_or(FilesError::NotFound))
    }

    /// Content to bring here now.
    pub fn fetches(&self, disk: &PublicFiles) -> Result<Vec<Fetch>, FilesError> {
        self.read(disk, |st, net| st.engine.fetches(net))
    }

    /// Holders of `hash`, for content the engine does not fetch by itself (an old version to
    /// restore).
    pub fn holders(&self, disk: &PublicFiles, hash: &str) -> Result<Vec<String>, FilesError> {
        self.read(disk, |st, net| holders(&st.engine, hash, net))
    }

    pub fn version(
        &self,
        disk: &PublicFiles,
        r: &Ref,
    ) -> Result<Option<(String, u64)>, FilesError> {
        self.read(disk, |st, _| {
            let v = st.engine.records().version(r);
            v.map(|v| (v.hash.clone(), v.size))
        })
    }

    pub fn has(&self, disk: &PublicFiles, hash: &str) -> Result<bool, FilesError> {
        self.read(disk, |st, _| st.engine.has(hash))
    }

    /// Streams fetched content in; it must hash to `hash`. [`Space::stored`] then takes it.
    pub fn arrived(
        &self,
        disk: &PublicFiles,
        hash: &str,
        src: &mut dyn Read,
    ) -> Result<(), FilesError> {
        if !crate::shares::is_hash(hash) {
            return Err(FilesError::Invalid);
        }
        let (tmp, got, _) = self.receive(disk, src)?;
        let at = disk.dir()?.join(KEPT_DIR).join(hash);
        let r = match got == hash {
            false => Err(FilesError::HashMismatch),
            true => match move_new(&tmp, &at) {
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {
                    match hash_file(&at, &|| false)? {
                        Some((_, h)) if h == hash => Ok(()),
                        // damaged, or not Octo's
                        _ => Ok(fs::rename(&tmp, &at)?),
                    }
                }
                r => Ok(r?),
            },
        };
        let _ = fs::remove_file(&tmp);
        r
    }

    /// The content that arrived counts as here, and files show it.
    pub fn stored(&self, disk: &PublicFiles, hashes: &[String]) -> Result<(), FilesError> {
        self.with(disk, |w| {
            w.need_disk()?;
            let dir = w.root.join(KEPT_DIR);
            let mut got = vec![];
            for h in hashes {
                if Stat::at(&dir.join(h)).is_some() {
                    w.st.kept.insert(h.clone());
                    got.push(h.clone());
                }
            }
            if got.is_empty() {
                return Ok(());
            }
            w.st.engine.stored(&got, &w.net, now_ms());
            w.settle()
        })
    }

    /// Regular work: lets go of what is over, and asks for what others keep as well.
    pub fn upkeep(&self, disk: &PublicFiles) -> Result<Vec<Ask>, FilesError> {
        self.with(disk, |w| {
            w.st.engine.tick(now_ms());
            if w.st.engine.is_stopped() {
                self.save(w.st)?;
                return Ok(vec![]);
            }
            w.st.engine.purge(&w.net, now_ms());
            let asks = w.st.engine.release(&w.net, now_ms());
            w.settle_changes(false)?;
            Ok(asks)
        })
    }
}

fn kind(hash: &str) -> FileKind {
    match hash.is_empty() {
        true => FileKind::Dir,
        false => FileKind::File,
    }
}

fn head(e: &Engine, path: &str) -> Option<Ref> {
    let l = items(e.records());
    let x = l.into_iter().find(|x| x.path == path && !x.is_dir())?;
    x.heads.into_iter().next()
}

fn holders(e: &Engine, hash: &str, net: &Net) -> Vec<String> {
    let h = e.records().holdings.values();
    h.filter(|h| net.members.contains(&h.node) && h.files.contains(hash))
        .map(|h| h.node.clone())
        .collect()
}

/// A device has the file, or an earlier version of it. A program can remove the last copy: such
/// a file is not listed and its name is free.
fn held(e: &Engine, x: &Item, net: &Net) -> bool {
    let has = |hash: &str| !holders(e, hash, net).is_empty();
    let earlier = || e.records().ancestry(&x.heads).into_iter();
    has(&x.hash)
        || earlier().any(|r| {
            let v = e.records().version(&r);
            v.is_some_and(|v| has(&v.hash))
        })
}

fn old(e: &Engine, r: &Ref, net: &Net) -> Option<Old> {
    let v = e.records().version(r)?;
    let deletions = e.records().entries.get(&r.file_id).map(|e| &e.deletions);
    let deleted = deletions
        .into_iter()
        .flatten()
        .filter(|d| d.seen.contains(&r.ver))
        .map(|d| (d.at.by.clone(), d.at.ts))
        .next();
    Some(Old {
        shown: r.clone(),
        path: v.path.clone(),
        kind: kind(&v.hash),
        size: v.size,
        modified: v.modified,
        by: v.ver.by.clone(),
        ts: v.ver.ts,
        hash: v.hash.clone(),
        holders: holders(e, &v.hash, net),
        left: e.left(r, net),
        device: v.device.clone(),
        deleted,
    })
}

/// Deleted files as the user deleted them: everything in a folder is one group, with the path
/// of that folder.
pub fn deleted_together(mut all: Vec<Old>) -> Vec<(String, Vec<Old>)> {
    let at = |o: &Old| o.deleted.clone().unwrap_or_default();
    all.sort_by_key(at);
    let mut out: Vec<Vec<Old>> = vec![];
    for o in all {
        let (by, ts) = at(&o);
        match out.last_mut() {
            Some(g) if g.last().map(at) == Some((by, ts.wrapping_sub(1))) => g.push(o),
            _ => out.push(vec![o]),
        }
    }
    out.sort_by_key(|g| std::cmp::Reverse(at(&g[0]).1));
    out.into_iter()
        .map(|g| {
            if let [one] = &g[..] {
                return (one.path.clone(), g);
            }
            let dir = |o: &Old| match o.kind {
                FileKind::Dir => o.path.clone(),
                FileKind::File => parent(&o.path).unwrap_or_default().to_string(),
            };
            let mut common = dir(&g[0]);
            for o in &g {
                let d = dir(o);
                while !common.is_empty() && d != common && !below(&d, &common) {
                    common = parent(&common).unwrap_or_default().to_string();
                }
            }
            (common, g)
        })
        .collect()
}

/// Files and folders below `dir`: links, Octo's own files and names that are not UTF-8 are
/// left out. `blind` gets what cannot be read.
fn walk(
    dir: &Path,
    prefix: &str,
    files: &mut BTreeMap<String, Stat>,
    dirs: &mut BTreeSet<String>,
    blind: &mut BTreeSet<String>,
) -> std::io::Result<()> {
    let entries = match super::public::read_listing(dir) {
        // below the root a folder may go meanwhile
        Err(e) if e.kind() == ErrorKind::NotFound && !prefix.is_empty() => return Ok(()),
        Err(_) if !prefix.is_empty() => {
            blind.insert(prefix.into());
            return Ok(());
        }
        r => r?,
    };
    for e in entries {
        let Ok(name) = e.file_name().into_string() else {
            continue;
        };
        if super::public::is_own(&name) {
            continue;
        }
        let path = match prefix.is_empty() {
            true => name,
            false => format!("{prefix}/{name}"),
        };
        let md = match e.metadata() {
            Ok(md) => md,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(_) => {
                blind.insert(path);
                continue;
            }
        };
        if md.is_dir() {
            walk(&e.path(), &path, files, dirs, blind)?;
            dirs.insert(path);
        } else if md.is_file() {
            files.insert(path, Stat::of(&md));
        }
    }
    Ok(())
}

impl Work<'_> {
    fn save(&self) -> Result<(), FilesError> {
        self.sp.save(self.st)
    }

    /// The file at `local`, never one behind a link a program put there.
    fn stat(&self, local: &str) -> Option<Stat> {
        Stat::at(&self.disk.resolve(local).ok()?)
    }

    fn is_dir(&self, local: &str) -> bool {
        self.disk.resolve(local).is_ok_and(|p| p.is_dir())
    }

    fn rules(&self) -> NameRules {
        #[cfg(test)]
        if let Some(r) = *self.sp.rules.lock().unwrap() {
            return r;
        }
        let probe = self.root.join(KEPT_DIR).join(MARK.to_uppercase());
        NameRules {
            ignores_case: fs::symlink_metadata(probe).is_ok(),
            reserved: cfg!(any(windows, target_os = "android")),
        }
    }

    /// Writes [`MARK`] into the folder, which is the right one.
    fn mark(&mut self) -> Result<(), FilesError> {
        if self.st.root.is_empty() {
            self.st.root = new_id();
            self.save()?;
        }
        let dir = self.root.join(KEPT_DIR);
        match fs::create_dir(&dir) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e.into()),
            _ => {}
        }
        fs::write(dir.join(MARK), &self.st.root)?;
        Ok(())
    }

    /// Whether the folder on the disk is the one the state is about. If not, nothing changes
    /// until it is back.
    fn present(&mut self) -> Result<bool, FilesError> {
        let real = self.disk.dir().is_ok() && !self.disk.is_stand_in() && {
            let mark = fs::read_to_string(self.root.join(KEPT_DIR).join(MARK));
            let ours = !self.st.root.is_empty() && mark.is_ok_and(|m| m == self.st.root);
            // Octo's own folder is no drive; a file that is as it was tells the folder, too
            let known = || {
                self.st.root.is_empty()
                    || self.disk.is_own_dir()
                    || self
                        .st
                        .files
                        .iter()
                        .any(|(l, s)| self.stat(l).is_some_and(|x| s.is(x)))
            };
            if !ours && known() {
                self.mark()?;
                true
            } else {
                ours
            }
        };
        if !real {
            if !self.st.engine.is_stopped() {
                self.st.engine.scan(&Scan::Missing, now_ms());
                self.save()?;
                self.stale = true;
            }
            return Ok(false);
        }
        if self.st.engine.is_stopped() {
            // back: go on from what was there, the scan finds the rest
            let me = &self.sp.me;
            let held = self.st.engine.records().holdings.get(me);
            let held = held.map(|h| h.files.clone()).unwrap_or_default();
            let scan = match held.is_empty() {
                true => Scan::Emptied,
                false => Scan::Found(held),
            };
            self.st.engine.scan(&scan, now_ms());
            self.save()?;
            self.stale = true;
        }
        Ok(true)
    }

    fn need_disk(&mut self) -> Result<(), FilesError> {
        match self.present()? {
            true => Ok(()),
            false => Err(FilesError::Unavailable),
        }
    }

    fn seen_at(&self, path: &str) -> Option<(&String, &Seen)> {
        self.st.files.iter().find(|(_, s)| s.at == path)
    }

    /// The version an action is about: the one the user saw, or for callers that do not say
    /// (older devices, agents) the current one.
    fn current(&self, path: &str, shown: Option<&Ref>) -> Result<Option<Ref>, FilesError> {
        let now = head(&self.st.engine, path);
        match (shown, now) {
            (Some(s), Some(n)) if *s != n => {
                let l = items(self.st.engine.records());
                let same = l.iter().any(|x| x.path == path && x.heads.contains(s));
                match same {
                    true => Ok(Some(n)),
                    false => Err(FilesError::Changed),
                }
            }
            (Some(_), None) => Err(FilesError::NotFound),
            (_, n) => Ok(n),
        }
    }

    fn free_for(&mut self, path: &str, new: bool) -> Result<(), FilesError> {
        self.need_disk()?;
        let list = items(self.st.engine.records());
        if list
            .iter()
            .any(|x| !x.is_dir() && above(path).any(|p| p == x.path))
        {
            return Err(FilesError::NotDir);
        }
        let at = list.iter().find(|x| x.path == path);
        if at.is_some_and(Item::is_dir) || list.iter().any(|x| below(&x.path, path)) {
            return Err(FilesError::IsDir);
        }
        let there = fs::symlink_metadata(self.root.join(path)).is_ok() && !self.is_ours(path);
        let held = |x: &Item| held(&self.st.engine, x, &self.net);
        if new && (at.is_some_and(held) || there) {
            return Err(FilesError::Exists);
        }
        Ok(())
    }

    /// A file at `path` of the disk that the list does not know.
    fn unknown_at(&self, path: &str) -> bool {
        self.stat(path).is_some() && !self.is_ours(path)
    }

    /// What the disk has at `path` is a file of the list, perhaps of another name: `a.txt` is
    /// `A.txt` where case does not count.
    fn is_ours(&self, path: &str) -> bool {
        let f = &self.st.files;
        f.contains_key(path) || {
            self.rules().ignores_case && {
                let p = fold_case(path);
                f.keys().any(|l| fold_case(l) == p)
            }
        }
    }

    /// `Docs` renamed to `docs` where case does not count: the emptied folder goes first, or
    /// it would keep its old name, and the next scan would take that for a rename back.
    fn recase_dirs(&mut self, names: &BTreeMap<String, String>) {
        if !self.rules().ignores_case {
            return;
        }
        let mut next: HashSet<&str> = HashSet::new();
        for local in names.values() {
            next.extend(above(local));
            next.insert(local);
        }
        let folded: HashSet<String> = next.iter().map(|d| fold_case(d)).collect();
        let old: Vec<String> = self
            .st
            .dirs
            .iter()
            .filter(|d| !next.contains(d.as_str()) && folded.contains(&fold_case(d)))
            .cloned()
            .collect();
        for d in old.iter().rev() {
            if self.is_dir(d) {
                let _ = fs::remove_dir(self.root.join(d)); // only an empty one
            }
            self.st.dirs.remove(d);
        }
    }

    /// Frees `path` of a file no device has any more, which the list does not show.
    fn drop_ghost(&mut self, path: &str) -> Result<(), FilesError> {
        let l = items(self.st.engine.records());
        if let Some(x) = l.iter().find(|x| x.path == path && !x.is_dir())
            && !held(&self.st.engine, x, &self.net)
            && self.seen_at(path).is_none()
        {
            self.st.engine.delete(path, Some(&x.heads[0]), now_ms())?;
        }
        Ok(())
    }

    /// `path` is no longer in its folder: an empty one stays in the list by itself.
    fn keep_parent(&mut self, path: &str) {
        if let Some(p) = parent(path) {
            // taken if something is still in it
            let _ = self.st.engine.mkdir(p, &new_id(), now_ms());
        }
    }

    /// Takes what programs did to the file at `path` of the list, or to the files in that
    /// folder, before the user's action on it.
    fn look(&mut self, path: &str) -> Result<(), FilesError> {
        if path.split('/').any(super::public::is_own) {
            return Ok(());
        }
        let known: Vec<(String, Seen)> = self
            .st
            .files
            .iter()
            .filter(|(_, s)| s.at == path || below(&s.at, path))
            .map(|(l, s)| (l.clone(), s.clone()))
            .collect();
        let mut locals: Vec<String> = vec![];
        for (l, s) in &known {
            if self.stat(l).is_some_and(|x| !s.is(x) || s.fresh) {
                locals.push(l.clone());
            }
        }
        if known.is_empty() && self.unknown_at(path) {
            locals.push(path.into());
        }
        let mut found = vec![];
        for local in locals {
            if let Some((stat, hash)) = hash_file(&self.root.join(&local), &|| false)? {
                found.push(Found1 { local, stat, hash });
            }
        }
        match found.is_empty() {
            true => Ok(()),
            false => self.take(found, &BTreeMap::new(), None),
        }
    }

    /// Hands what was found to the engine. `disk`: every file that was there; `dirs`: every
    /// folder, when the whole disk was looked at: only then what is missing counts as removed.
    fn take(
        &mut self,
        mut found: Vec<Found1>,
        disk: &BTreeMap<String, Stat>,
        dirs: Option<&BTreeSet<String>>,
    ) -> Result<(), FilesError> {
        if self.st.engine.is_stopped() {
            return Err(FilesError::Unavailable);
        }
        // it may have changed since it was read, or was taken already
        found.retain(|f| {
            self.stat(&f.local) == Some(f.stat)
                && !self
                    .st
                    .files
                    .get(&f.local)
                    .is_some_and(|s| s.is(f.stat) && !s.fresh)
        });
        let kept = self.kept_on_disk()?;
        let mut missing: BTreeMap<String, Seen> = BTreeMap::new();
        let mut moved_by_us = vec![];
        for (l, s) in &self.st.files {
            if disk.contains_key(l) || self.stat(l).is_some() {
                continue;
            }
            // a move to the kept content that a crash cut off
            if kept.contains(&s.hash) && !self.st.kept.contains(&s.hash) {
                moved_by_us.push(l.clone());
            } else {
                missing.insert(l.clone(), s.clone());
            }
        }
        for l in moved_by_us {
            self.st.files.remove(&l);
        }
        // what the disk should show: files a crash kept from being noted are there already
        let shown: HashMap<String, Ref> = match found.is_empty() {
            true => HashMap::new(),
            false => {
                let places = self.st.engine.places(&self.net).into_iter();
                let shown = places.filter_map(|p| Some((p.item.path, p.show?)));
                shown.collect()
            }
        };
        let list = items(self.st.engine.records());
        let to_list = self.list_dirs(&list);
        let path_of = |local: &str| -> String {
            for d in above(local) {
                if let Some(p) = to_list.get(d) {
                    return format!("{p}{}", &local[d.len()..]);
                }
            }
            local.into()
        };
        let taken: HashSet<String> = self.st.files.values().map(|s| s.at.clone()).collect();
        let before = (self.st.dirs.clone(), self.st.hidden.clone());
        let mut news: Vec<Found> = vec![];
        let mut placed: Vec<(String, Stat, String)> = vec![];
        let mut dirs_moved: BTreeMap<String, String> = BTreeMap::new();
        for f in found {
            let path = path_of(&f.local);
            if !self.st.files.contains_key(&f.local)
                && let Some(r) = shown.get(&path)
                && !taken.contains(&path)
                && let Some(v) = self.st.engine.records().version(r)
                && v.hash == f.hash
            {
                let seen = Seen {
                    size: f.stat.size,
                    time: f.stat.time,
                    hash: f.hash,
                    item: r.clone(),
                    at: path,
                    fresh: f.stat.is_fresh(),
                };
                self.st.files.insert(f.local, seen);
                continue;
            }
            let (path, base) = match self.st.files.get(&f.local) {
                Some(s) => (s.at.clone(), Some(s.item.clone())),
                None => {
                    // the same content went missing elsewhere: it was moved
                    let name = |p: &str| p.rsplit('/').next().map(String::from);
                    let same = || missing.iter().filter(|(_, s)| s.hash == f.hash);
                    let from = same()
                        .find(|(l, _)| name(l) == name(&f.local))
                        .or_else(|| same().next())
                        .map(|(l, _)| l.clone());
                    let from = from.and_then(|l| missing.remove(&l).map(|s| (l, s)));
                    if let Some((l, s)) = from {
                        self.st.files.remove(&l);
                        note_moved_dirs(&s.at, &path, &mut dirs_moved);
                        (path, Some(s.item))
                    } else {
                        let was = self.st.removed.remove(&path).filter(|r| {
                            let same = |x: &&Item| x.path == path && !x.is_dir();
                            let x = list.iter().find(same);
                            x.is_some_and(|x| x.heads[0].file_id == r.file_id)
                        });
                        (path, was)
                    }
                }
            };
            news.push(Found {
                path: path.clone(),
                content: Content {
                    hash: f.hash.clone(),
                    size: f.stat.size,
                    modified: f.stat.modified_ms(),
                },
                base,
                id: new_id(),
            });
            placed.push((f.local, f.stat, f.hash));
        }
        if let Some(dirs) = dirs {
            // Octo may have made or removed some since the disk was looked at
            let blind =
                |d: &str| self.blind.contains(d) || above(d).any(|p| self.blind.contains(p));
            let is_dir = |d: &&String| self.is_dir(d) || (self.st.dirs.contains(*d) && blind(d));
            let now = dirs.union(&self.st.dirs).filter(is_dir).cloned().collect();
            let holds: BTreeSet<&str> = disk.keys().flat_map(|l| above(l)).collect();
            self.take_dirs(&now, &holds, &list, &to_list, &dirs_moved, &mut news);
        }
        if !news.is_empty() {
            let made = self.st.engine.found(&news, now_ms())?;
            for ((local, stat, hash), (r, f)) in placed.into_iter().zip(made.iter().zip(&news)) {
                self.st.files.insert(
                    local,
                    Seen {
                        size: stat.size,
                        time: stat.time,
                        hash,
                        item: r.clone(),
                        at: f.path.clone(),
                        fresh: stat.is_fresh(),
                    },
                );
            }
        }
        if dirs.is_some() {
            let gone: Vec<(String, Ref)> = missing
                .iter()
                .map(|(l, s)| {
                    self.st.files.remove(l);
                    (s.at.clone(), s.item.clone())
                })
                .collect();
            if !gone.is_empty() {
                self.st.removed.extend(gone.iter().cloned());
                self.st.engine.gone(&gone, now_ms());
            }
            self.st.kept = kept;
            let mut have: BTreeSet<String> = self.st.kept.clone();
            have.extend(self.st.files.values().map(|s| s.hash.clone()));
            let scan = match have.is_empty() {
                true => Scan::Emptied, // `present` knows the folder
                false => Scan::Found(have),
            };
            self.st.engine.scan(&scan, now_ms());
        }
        let same = before == (self.st.dirs.clone(), self.st.hidden.clone());
        self.settle_changes(!same || !news.is_empty())
    }

    /// Local folder -> its path in the list, where the two differ.
    fn list_dirs(&self, list: &[Item]) -> HashMap<String, String> {
        let current: BTreeMap<String, String> = self.locals();
        let mut out = HashMap::new();
        for (path, local) in local_paths(list, self.rules(), &current) {
            if path == local {
                continue;
            }
            let (mut p, mut l) = (path.as_str(), local.as_str());
            if list.iter().any(|x| x.path == path && x.is_dir()) {
                out.insert(local.clone(), path.clone());
            }
            while let (Some(a), Some(b)) = (parent(p), parent(l)) {
                (p, l) = (a, b);
                if p != l {
                    out.insert(l.to_string(), p.to_string());
                }
            }
        }
        out
    }

    fn locals(&self) -> BTreeMap<String, String> {
        let f = self.st.files.iter();
        f.map(|(l, s)| (s.at.clone(), l.clone())).collect()
    }

    /// Folders programs made, moved or removed. `holds`: those with a file in them, perhaps
    /// one still being written.
    fn take_dirs(
        &mut self,
        dirs: &BTreeSet<String>,
        holds: &BTreeSet<&str>,
        list: &[Item],
        to_list: &HashMap<String, String>,
        moved: &BTreeMap<String, String>,
        news: &mut Vec<Found>,
    ) {
        let path_of = |d: &str| to_list.get(d).cloned().unwrap_or_else(|| d.to_string());
        let there: HashSet<String> = dirs.iter().map(|d| path_of(d)).collect();
        let was: HashSet<String> = self.st.dirs.iter().map(|d| path_of(d)).collect();
        let dir = |path: &str, base: Option<Ref>| Found {
            path: path.into(),
            content: Content {
                hash: String::new(),
                size: 0,
                modified: 0,
            },
            base,
            id: new_id(),
        };
        let mut made: HashSet<String> = HashSet::new();
        for x in list.iter().filter(|x| x.is_dir()) {
            if there.contains(&x.path) {
                self.st.hidden.remove(&x.path);
            } else if was.contains(&x.path) {
                match moved.get(&x.path) {
                    Some(to) => {
                        made.insert(to.clone());
                        news.push(dir(to, Some(x.heads[0].clone())));
                    }
                    None => {
                        self.st.hidden.insert(x.path.clone());
                    }
                }
            }
        }
        // an empty folder Octo did not know; others are there by their files
        let known: HashSet<&str> = list
            .iter()
            .flat_map(|x| above(&x.path).chain(x.is_dir().then_some(x.path.as_str())))
            .collect();
        // folders with something in them
        let mut full: HashSet<String> = HashSet::new();
        for d in dirs {
            full.extend(above(d).map(path_of));
        }
        full.extend(holds.iter().map(|d| path_of(d)));
        for l in self.st.files.keys() {
            full.extend(above(l).map(path_of));
        }
        for f in news.iter() {
            full.extend(above(&f.path).map(String::from));
        }
        for d in dirs {
            let path = path_of(d);
            if !full.contains(&path)
                && !self.st.dirs.contains(d)
                && !known.contains(path.as_str())
                && !made.contains(&path)
                && normalize(&path).is_ok_and(|n| n == path)
            {
                news.push(dir(&path, None));
            }
        }
        self.st.dirs = dirs.clone();
    }

    // ------------------------------------------------------------ kept content

    fn kept_on_disk(&self) -> Result<BTreeSet<String>, FilesError> {
        let rd = match fs::read_dir(self.root.join(KEPT_DIR)) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeSet::new()),
            r => r?,
        };
        let mut out = BTreeSet::new();
        for e in rd {
            if let Ok(name) = e?.file_name().into_string()
                && crate::shares::is_hash(&name)
            {
                out.insert(name);
            }
        }
        Ok(out)
    }

    /// Moves the complete file `from`, which hashes to `hash`, to the kept content.
    fn keep(&mut self, from: &Path, hash: &str) -> Result<(), FilesError> {
        let to = self.root.join(KEPT_DIR).join(hash);
        match move_new(from, &to) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists => fs::remove_file(from)?,
            r => r?,
        }
        self.st.kept.insert(hash.into());
        Ok(())
    }

    /// The content on the disk, if the file there is as it was seen.
    fn where_is(&self, hash: &str) -> Option<PathBuf> {
        let mut files = self.st.files.iter().filter(|(_, s)| s.hash == hash);
        let file = files.find_map(|(l, s)| {
            let same = self.stat(l).filter(|x| s.is(*x));
            same.map(|_| self.root.join(l))
        });
        file.or_else(|| {
            let p = self.root.join(KEPT_DIR).join(hash);
            (crate::shares::is_hash(hash) && Stat::at(&p).is_some()).then_some(p)
        })
    }

    // ------------------------------------------------------------ from the engine to the disk

    /// Saves the state, then makes the folder show what the engine says, then removes content
    /// it let go. A file that is not as it was seen stays untouched until the next scan.
    fn settle(&mut self) -> Result<(), FilesError> {
        self.settle_changes(true)
    }

    /// [`Self::settle`] after regular work, which mostly changes nothing. `changed`: something
    /// the revision of the engine does not tell.
    fn settle_changes(&mut self, changed: bool) -> Result<(), FilesError> {
        let saved = *self.sp.saved.lock().unwrap_or_else(|e| e.into_inner());
        let is_saved =
            |(rev, at): (u64, Instant)| rev == self.st.engine.rev() && at.elapsed() < SAVE_EVERY;
        if changed || !saved.is_some_and(is_saved) {
            self.save()?;
        }
        if self.st.engine.is_stopped() || !self.present()? {
            return Ok(());
        }
        let before = (
            self.st.files.clone(),
            self.st.dirs.clone(),
            self.st.kept.clone(),
        );
        self.arrange()?;
        let after = (&self.st.files, &self.st.dirs, &self.st.kept);
        if (&before.0, &before.1, &before.2) != after {
            self.save()?;
        }
        Ok(())
    }

    fn arrange(&mut self) -> Result<(), FilesError> {
        let places = self.st.engine.places(&self.net);
        let list: Vec<Item> = places.iter().map(|p| p.item.clone()).collect();
        let names = local_paths(&list, self.rules(), &self.locals());
        struct Want {
            at: String,
            item: Ref,
            hash: String,
            modified: i64,
        }
        let mut want: BTreeMap<String, Want> = BTreeMap::new();
        // a path another device made up must not reach Octo's own files
        let own = |p: &str| p.split('/').any(super::public::is_own);
        for p in places.iter().filter(|p| !p.item.is_dir()) {
            if own(&p.item.path) {
                continue;
            }
            let (Some(r), Some(local)) = (&p.show, names.get(&p.item.path)) else {
                continue;
            };
            if let Some(v) = self.st.engine.records().version(r) {
                want.insert(
                    local.clone(),
                    Want {
                        at: p.item.path.clone(),
                        item: r.clone(),
                        hash: v.hash.clone(),
                        modified: v.modified,
                    },
                );
            }
        }
        // 1. away with what is not to be shown
        let locals: Vec<String> = self.st.files.keys().cloned().collect();
        for l in locals {
            let Some(s) = self.st.files.get(&l).cloned() else {
                continue;
            };
            if let Some(w) = want.get(&l).filter(|w| w.hash == s.hash) {
                let (item, at) = (w.item.clone(), w.at.clone());
                self.st.files.insert(l, Seen { item, at, ..s });
                continue;
            }
            let p = self.root.join(&l);
            match self.stat(&l) {
                None => {
                    // a program removed it: the next scan takes that, unless it is over anyway
                    self.stale = true;
                    if !self.st.engine.has(&s.hash) {
                        self.st.files.remove(&l);
                    }
                    continue;
                }
                Some(x) if !s.is(x) => {
                    self.stale = true;
                    continue;
                }
                Some(_) => {}
            }
            let r = match self.st.engine.has(&s.hash) {
                true => self.keep(&p, &s.hash),
                false => fs::remove_file(&p).map_err(FilesError::from),
            };
            if self.went_well(&l, r)? {
                self.st.files.remove(&l);
            }
        }
        self.recase_dirs(&names);
        // 2. show what is missing
        for (l, w) in want {
            if self.st.files.contains_key(&l) {
                continue;
            }
            let p = self.root.join(&l);
            if let Ok(md) = fs::symlink_metadata(&p) {
                // something a program put there; a scan does not see a link
                self.stale |= md.is_file() || md.is_dir();
                continue;
            }
            let Some(from) = self.where_is(&w.hash) else {
                self.stale = true;
                continue;
            };
            if let Some(d) = parent(&l).map(String::from)
                && !self.make_dir(&d)?
            {
                continue;
            }
            let kept = from == self.root.join(KEPT_DIR).join(&w.hash);
            let put = match kept {
                true => move_new(&from, &p).map_err(FilesError::from),
                false => copy_new(&from, &p, &self.root.join(KEPT_DIR)),
            };
            match put {
                Err(FilesError::Io(e)) if e.kind() == ErrorKind::AlreadyExists => {
                    self.stale = true;
                    continue;
                }
                r => {
                    if !self.went_well(&l, r)? {
                        continue;
                    }
                }
            }
            if kept {
                self.st.kept.remove(&w.hash);
            }
            set_modified(&p, w.modified);
            let Some(stat) = Stat::at(&p) else {
                self.stale = true;
                continue;
            };
            self.st.files.insert(
                l,
                Seen {
                    size: stat.size,
                    time: stat.time,
                    hash: w.hash,
                    item: w.item,
                    at: w.at,
                    fresh: false,
                },
            );
        }
        // 3. kept content that is over, or in a file as well
        let kept = &self.st.kept;
        let files = self.st.files.iter().filter(|(_, s)| kept.contains(&s.hash));
        // a file a program changed meanwhile does not have it any more
        let files = files.filter(|(l, s)| !s.fresh && self.stat(l).is_some_and(|x| s.is(x)));
        let shown: HashSet<&String> = files.map(|(_, s)| &s.hash).collect();
        let drop: Vec<String> = self
            .st
            .kept
            .iter()
            .filter(|h| shown.contains(h) || !self.st.engine.has(h))
            .cloned()
            .collect();
        for h in drop {
            let r = match fs::remove_file(self.root.join(KEPT_DIR).join(&h)) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            };
            if self.went_well(&h, r)? {
                self.st.kept.remove(&h);
            }
        }
        self.arrange_dirs(&list, &names)
    }

    /// Something that cannot be written does not hold up the rest: it is tried again with the
    /// next round, and logged once.
    fn went_well(&self, what: &str, r: Result<(), FilesError>) -> Result<bool, FilesError> {
        let mut blocked = self.sp.blocked.lock().unwrap_or_else(|e| e.into_inner());
        match r {
            Ok(()) => {
                blocked.remove(what);
                Ok(true)
            }
            Err(FilesError::Io(e)) => {
                self.disk.dir()?; // unless the whole folder is gone
                if blocked.insert(what.into()) {
                    eprintln!("octo: a Public file cannot be changed on the disk: {e}");
                }
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    /// Makes the folder `local`; false if something is in the way.
    fn make_dir(&mut self, local: &str) -> Result<bool, FilesError> {
        match self.disk.make_dirs(&self.root.join(local)) {
            Err(FilesError::NotDir) => {
                // a file; a scan does not see a link
                self.stale |= self.disk.resolve(local).is_ok();
                Ok(false)
            }
            r => self.went_well(local, r),
        }
    }

    fn arrange_dirs(
        &mut self,
        list: &[Item],
        names: &BTreeMap<String, String>,
    ) -> Result<(), FilesError> {
        let mut stay: BTreeSet<String> = BTreeSet::new();
        for x in list {
            let Some(local) = names.get(&x.path) else {
                continue;
            };
            if local.split('/').any(super::public::is_own) {
                continue;
            }
            stay.extend(above(local).map(String::from));
            if x.is_dir() {
                stay.insert(local.clone());
                // one that was there and is not any more: a program did that, for the next scan
                if !self.st.hidden.contains(&x.path) && !self.st.dirs.contains(local) {
                    self.make_dir(local)?;
                }
            }
        }
        // deepest first; one that is not empty is no longer only ours
        let over: Vec<String> = self.st.dirs.difference(&stay).cloned().collect();
        for d in over.iter().rev() {
            if self.is_dir(d) {
                let _ = fs::remove_dir(self.root.join(d));
            }
        }
        self.st.dirs = stay
            .into_iter()
            .filter(|d| self.st.dirs.contains(d) || self.is_dir(d))
            .collect();
        let there: HashSet<&str> = list.iter().map(|x| x.path.as_str()).collect();
        self.st.hidden.retain(|d| there.contains(d.as_str()));
        let shown: HashSet<&str> = self.st.files.values().map(|s| s.at.as_str()).collect();
        self.st
            .removed
            .retain(|p, _| there.contains(p.as_str()) && !shown.contains(p.as_str()));
        Ok(())
    }
}

/// `a/b/x -> c/b/x`: the folders `a/b` and `a` moved to `c/b` and `c`.
fn note_moved_dirs(from: &str, to: &str, out: &mut BTreeMap<String, String>) {
    let (mut a, mut b) = (from, to);
    while let (Some(pa), Some(pb)) = (parent(a), parent(b)) {
        if a[pa.len()..] != b[pb.len()..] {
            return;
        }
        if pa == pb {
            return;
        }
        out.entry(pa.into()).or_insert_with(|| pb.into());
        (a, b) = (pa, pb);
    }
}

/// Copies through a temp file in `tmp_dir`; never replaces a file.
fn copy_new(from: &Path, to: &Path, tmp_dir: &Path) -> Result<(), FilesError> {
    let tmp = tmp_dir.join(format!("{PART_PREFIX}{}", uuid::Uuid::new_v4().simple()));
    let copy = || -> std::io::Result<()> {
        let mut f = fs::File::create_new(&tmp)?;
        std::io::copy(&mut fs::File::open(from)?, &mut f)?;
        f.sync_all()?;
        move_new(&tmp, to)
    };
    let r = copy();
    let _ = fs::remove_file(&tmp);
    Ok(r?)
}

/// The time the file was changed, not the time it came here. Best effort.
fn set_modified(p: &Path, ms: i64) {
    let Some(t) = u64::try_from(ms)
        .ok()
        .and_then(|ms| UNIX_EPOCH.checked_add(Duration::from_millis(ms)))
    else {
        return;
    };
    if let Ok(f) = fs::File::options().write(true).open(p) {
        let _ = f.set_modified(t);
    }
}

#[cfg(test)]
#[path = "space_tests.rs"]
mod tests;
