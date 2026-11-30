//! On-disk store of the units this device is in: `<root>/<id>/index.bin` (encrypted with the
//! device's at-rest key) and `<root>/<id>/blobs/<hash>` (content of the versions held here,
//! encrypted with the same key).
use super::*;
use crate::crypto::{Key, decrypt, encrypt};
use crate::files::path::normalize;
use crate::files::private::{PrivateFiles, content_hash};
use crate::fsutil::now_ms;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

const INDEX_AAD: &str = "octo-share-index-v1|";
const BLOB_AAD: &str = "octo-share-blob-v1|";
const SEAL_AAD: &str = "octo-share-seal-v1|";

pub struct Shares {
    root: PathBuf,
    key: Key,
    me: String,
    private: Arc<PrivateFiles>,
    units: Mutex<BTreeMap<String, Index>>,
}

type Res<T> = Result<T, ShareError>;

impl Shares {
    /// Loads every unit under `root`. A unit whose index cannot be read is skipped (logged).
    pub fn open(root: &Path, key: Key, me: &str, private: Arc<PrivateFiles>) -> Res<Self> {
        std::fs::create_dir_all(root).map_err(FilesError::from)?;
        let mut units = BTreeMap::new();
        for e in std::fs::read_dir(root).map_err(FilesError::from)?.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !valid_id(&name) || !e.path().is_dir() {
                continue;
            }
            let _ = std::fs::remove_file(e.path().join("index.bin.tmp"));
            let loaded = std::fs::read(e.path().join("index.bin"))
                .map_err(FilesError::from)
                .and_then(|ct| Ok(decrypt(&key, &ct, format!("{INDEX_AAD}{name}").as_bytes())?))
                .and_then(|plain| {
                    serde_json::from_slice::<Index>(&plain).map_err(|_| FilesError::Corrupt)
                });
            match loaded {
                Ok(idx) if idx.unit.id == name => {
                    units.insert(name, idx);
                }
                Ok(_) => eprintln!("octo: share {name}: index names another unit, skipped"),
                Err(err) => eprintln!("octo: share {name}: cannot read its index: {err}"),
            }
        }
        let s = Self {
            root: root.into(),
            key,
            me: me.into(),
            private,
            units: Mutex::new(units),
        };
        for idx in s.lock().values() {
            s.gc(idx);
        }
        Ok(s)
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Index>> {
        self.units.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    fn save(&self, idx: &Index) -> Res<()> {
        let dir = self.dir(&idx.unit.id);
        std::fs::create_dir_all(&dir).map_err(FilesError::from)?;
        let plain = serde_json::to_vec(idx).map_err(|_| FilesError::Serialize)?;
        let ct = encrypt(
            &self.key,
            &plain,
            format!("{INDEX_AAD}{}", idx.unit.id).as_bytes(),
        )?;
        let tmp = dir.join("index.bin.tmp");
        let _ = std::fs::remove_file(&tmp);
        write_new(&tmp, &ct)?;
        std::fs::rename(&tmp, dir.join("index.bin")).map_err(FilesError::from)?;
        Ok(())
    }

    /// Runs `f` on a copy of an active unit; saved and kept only if it succeeds.
    fn mutate<T>(&self, id: &str, f: impl FnOnce(&mut Index) -> Res<T>) -> Res<T> {
        let mut g = self.lock();
        let cur = g
            .get(id)
            .filter(|i| !i.departed)
            .ok_or(ShareError::NotFound)?;
        let mut next = cur.clone();
        let out = f(&mut next)?;
        self.save(&next)?;
        self.gc(&next);
        g.insert(id.to_string(), next);
        Ok(out)
    }

    fn read<T>(&self, id: &str, f: impl FnOnce(&Index) -> Res<T>) -> Res<T> {
        let g = self.lock();
        let idx = g
            .get(id)
            .filter(|i| !i.departed)
            .ok_or(ShareError::NotFound)?;
        f(idx)
    }

    fn blob_path(&self, id: &str, hash: &str) -> PathBuf {
        self.dir(id).join("blobs").join(hash)
    }

    fn store_blob(&self, id: &str, data: &[u8]) -> Res<String> {
        let hash = content_hash(data);
        let path = self.blob_path(id, &hash);
        if path.exists() {
            return Ok(hash);
        }
        let dir = self.dir(id).join("blobs");
        std::fs::create_dir_all(&dir).map_err(FilesError::from)?;
        let ct = encrypt(&self.key, data, format!("{BLOB_AAD}{hash}").as_bytes())?;
        let tmp = dir.join(format!("{hash}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        write_new(&tmp, &ct)?;
        std::fs::rename(&tmp, &path).map_err(FilesError::from)?;
        Ok(hash)
    }

    fn read_blob(&self, id: &str, hash: &str) -> Res<Vec<u8>> {
        if !is_hash(hash) {
            return Err(ShareError::NotFound);
        }
        let ct = std::fs::read(self.blob_path(id, hash)).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ShareError::NotFound,
            _ => ShareError::Files(e.into()),
        })?;
        Ok(decrypt(
            &self.key,
            &ct,
            format!("{BLOB_AAD}{hash}").as_bytes(),
        )?)
    }

    /// Removes blob files no version held here refers to (and leftovers of interrupted writes).
    fn gc(&self, idx: &Index) {
        let used: HashSet<&str> = idx
            .mine(&self.me)
            .into_iter()
            .flatten()
            .filter_map(|(fid, ver)| version(idx.entry(fid)?, ver))
            .map(|v| v.hash.as_str())
            .collect();
        let Ok(dir) = std::fs::read_dir(self.dir(&idx.unit.id).join("blobs")) else {
            return;
        };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !used.contains(name.as_str()) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    // ------------------------------------------------------------ units

    /// Active units of this device.
    pub fn units(&self, p: &Peers) -> Vec<UnitView> {
        self.lock()
            .values()
            .filter(|i| !i.departed)
            .map(|i| i.view(p))
            .collect()
    }

    pub fn ids(&self) -> Vec<String> {
        self.lock()
            .values()
            .filter(|i| !i.departed)
            .map(|i| i.unit.id.clone())
            .collect()
    }

    /// Paths taken in the Private tree: unshared files and the mounts of folder units.
    fn taken(&self, g: &BTreeMap<String, Index>) -> Res<HashSet<String>> {
        let mut t: HashSet<String> = self.private.list()?.into_iter().map(|e| e.path).collect();
        for i in g.values().filter(|i| !i.departed) {
            if i.unit.kind == UnitKind::Folder {
                t.insert(i.local.mount.clone());
            }
        }
        Ok(t)
    }

    fn new_index(&self, kind: UnitKind, name: &str, mount: String) -> Index {
        let now = now_u64();
        let id = new_id();
        Index {
            unit: Unit {
                id: id.clone(),
                kind,
                name: name.into(),
                creator: self.me.clone(),
                created_ts: now,
                name_ver: Ver {
                    ts: now,
                    by: self.me.clone(),
                },
            },
            members: vec![MemberRec {
                unit: id,
                node_id: self.me.clone(),
                state: RecState::Member,
                ts: now,
                by: self.me.clone(),
            }],
            entries: vec![],
            holdings: vec![Holding {
                node_id: self.me.clone(),
                seq: now,
                files: BTreeMap::new(),
            }],
            key: Some(UnitKey::generate(1, &self.me)),
            local: Local {
                mount,
                ..Default::default()
            },
            departed: false,
        }
    }

    /// Shares an existing Private folder or file in place: its files move into a new unit
    /// held entirely here.
    pub fn share_path(&self, from_path: &str, p: &Peers) -> Res<UnitView> {
        let path = normalize(from_path)?;
        if path.is_empty() {
            return Err(ShareError::Invalid("cannot share the whole Private space"));
        }
        let mut g = self.lock();
        let list = self.private.list()?;
        let target = list
            .iter()
            .find(|e| e.path == path)
            .ok_or(ShareError::NotFound)?;
        let (dir, name) = match path.rsplit_once('/') {
            Some((d, n)) => (d.to_string(), n.to_string()),
            None => (String::new(), path.clone()),
        };
        let (kind, mount, items) = match target.kind {
            FileKind::File => (UnitKind::File, dir, vec![(name.clone(), target)]),
            FileKind::Dir => {
                let prefix = format!("{path}/");
                let items = list
                    .iter()
                    .filter_map(|e| Some((e.path.strip_prefix(&prefix)?.to_string(), e)))
                    .collect();
                (UnitKind::Folder, path.clone(), items)
            }
        };
        let mut idx = self.new_index(kind, &name, mount);
        let id = idx.unit.id.clone();
        let mut files = BTreeMap::new();
        for (rel, e) in &items {
            let ver = Ver {
                ts: idx.unit.created_ts,
                by: self.me.clone(),
            };
            let hash = match e.kind {
                FileKind::File => self.store_blob(&id, &self.private.read(&e.path)?)?,
                FileKind::Dir => String::new(),
            };
            let fid = new_id();
            files.insert(fid.clone(), ver.clone());
            idx.entries.push(Entry {
                file_id: fid,
                kind: e.kind,
                versions: vec![Version {
                    ver,
                    parent: None,
                    path: rel.clone(),
                    size: e.size,
                    modified: e.modified,
                    hash,
                }],
            });
        }
        idx.hold_mut(&self.me, |h| *h = files);
        if let Err(e) = self.save(&idx) {
            let _ = std::fs::remove_dir_all(self.dir(&id));
            return Err(e);
        }
        let view = idx.view(p);
        g.insert(id, idx);
        drop(g);
        // The unit holds everything now: remove the originals, deepest first.
        let mut moved: Vec<&str> = items.iter().map(|(_, e)| e.path.as_str()).collect();
        if target.kind == FileKind::Dir {
            moved.insert(0, &path);
        }
        for path in moved.into_iter().rev() {
            self.private.delete(path)?;
        }
        Ok(view)
    }

    /// A new empty folder unit at the top level.
    pub fn create(&self, name: &str, p: &Peers) -> Res<UnitView> {
        let name = normalize(name)?;
        if name.is_empty() || name.contains('/') {
            return Err(ShareError::Invalid("invalid name"));
        }
        let mut g = self.lock();
        let taken = self.taken(&g)?;
        let mount = free_name(&name, &|c| taken.contains(c));
        let idx = self.new_index(UnitKind::Folder, &name, mount);
        self.save(&idx)?;
        let view = idx.view(p);
        g.insert(idx.unit.id.clone(), idx);
        Ok(view)
    }

    /// Per-device settings.
    pub fn set_local(
        &self,
        id: &str,
        autosync: Option<bool>,
        mount: Option<String>,
        p: &Peers,
    ) -> Res<UnitView> {
        let mount = mount.map(|m| normalize(&m)).transpose()?;
        self.mutate(id, |i| {
            if let Some(a) = autosync {
                i.local.autosync = a;
            }
            if let Some(m) = mount {
                if m.is_empty() && i.unit.kind == UnitKind::Folder {
                    return Err(ShareError::Invalid("a shared folder needs a name"));
                }
                i.local.mount = m;
            }
            Ok(i.view(p))
        })
    }

    pub fn rename_unit(&self, id: &str, name: &str, p: &Peers) -> Res<Broadcast> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > 255 || name.chars().any(char::is_control) {
            return Err(ShareError::Invalid("invalid name"));
        }
        self.mutate(id, |i| {
            let ts = now_u64().max(i.unit.name_ver.ts + 1);
            i.unit.name = name.into();
            i.unit.name_ver = Ver {
                ts,
                by: self.me.clone(),
            };
            Ok(Broadcast {
                log: i.log(),
                to: i.others(p),
                key: None,
                key_to: vec![],
            })
        })
    }

    /// Adds a device that is `full` here; it joins the whole unit.
    pub fn add_member(&self, id: &str, node: &str, p: &Peers) -> Res<Broadcast> {
        if node == self.me || !p.full.contains(node) {
            return Err(ShareError::Invalid("only devices in Private can be added"));
        }
        self.mutate(id, |i| {
            if !i.is_member(node) {
                i.local_rec(node, RecState::Member, &self.me);
            }
            Ok(Broadcast {
                log: i.log(),
                to: i.others(p),
                key: i.key.clone(),
                key_to: vec![node.to_string()],
            })
        })
    }

    /// Removes a device from the unit on every device; the key is rotated here.
    pub fn remove_member(&self, id: &str, node: &str, p: &Peers) -> Res<Broadcast> {
        if node == self.me {
            return self.leave(id, p);
        }
        self.mutate(id, |i| {
            if !i.is_member(node) {
                return Err(ShareError::NotFound);
            }
            i.local_rec(node, RecState::Removed, &self.me);
            i.holdings.retain(|h| h.node_id != node);
            let key = i.rotate(&self.me);
            let others = i.others(p);
            let mut to = others.clone();
            to.push(node.to_string());
            Ok(Broadcast {
                log: i.log(),
                to,
                key: Some(key),
                key_to: others,
            })
        })
    }

    /// This device leaves: it keeps its held files as unshared Private files.
    pub fn leave(&self, id: &str, p: &Peers) -> Res<Broadcast> {
        let mut g = self.lock();
        let cur = g
            .get(id)
            .filter(|i| !i.departed)
            .ok_or(ShareError::NotFound)?;
        let mut next = cur.clone();
        let to = next.others(p);
        next.local_rec(&self.me, RecState::Left, &self.me);
        let log = next.log();
        self.depart(&mut next)?;
        g.insert(id.to_string(), next);
        Ok(Broadcast {
            log,
            to,
            key: None,
            key_to: vec![],
        })
    }

    /// Moves the files held here to the Private tree at the mount and keeps only the unit and
    /// member records.
    fn depart(&self, idx: &mut Index) -> Res<()> {
        let mut taken: HashSet<String> = self.private.list()?.into_iter().map(|e| e.path).collect();
        let mut held: Vec<Version> = idx
            .mine(&self.me)
            .into_iter()
            .flatten()
            .filter_map(|(fid, ver)| {
                let e = idx.entry(fid)?;
                Some((e.kind, version(e, ver)?.clone()))
            })
            .filter(|(k, _)| *k == FileKind::File)
            .map(|(_, v)| v)
            .collect();
        held.sort_by(|a, b| a.path.cmp(&b.path));
        let dirs: Vec<String> = idx
            .mine(&self.me)
            .into_iter()
            .flatten()
            .filter_map(|(fid, ver)| {
                let e = idx.entry(fid)?;
                (e.kind == FileKind::Dir).then(|| version(e, ver).map(|v| v.path.clone()))?
            })
            .collect();
        for d in dirs {
            let path = join(&idx.local.mount, &d);
            if let Err(e) = self.private.mkdir(&path) {
                eprintln!("octo: leaving a share: cannot keep folder: {e}");
            }
        }
        for v in held {
            let data = self.read_blob(&idx.unit.id, &v.hash)?;
            let want = join(&idx.local.mount, &v.path);
            let path = free_name(&want, &|c| taken.contains(c));
            self.private.write(&path, &data)?;
            taken.insert(path);
        }
        let _ = std::fs::remove_dir_all(self.dir(&idx.unit.id).join("blobs"));
        idx.entries.clear();
        idx.holdings.clear();
        idx.key = None;
        idx.local = Local::default();
        idx.departed = true;
        self.save(idx)
    }

    /// Leaves every unit (this device left or was removed from the network).
    pub fn depart_all(&self) {
        let mut g = self.lock();
        let ids: Vec<String> = g.keys().cloned().collect();
        for id in ids {
            let Some(cur) = g.get(&id).filter(|i| !i.departed) else {
                continue;
            };
            let mut next = cur.clone();
            match self.depart(&mut next) {
                Ok(()) => {
                    g.insert(id, next);
                }
                Err(e) => eprintln!("octo: leaving share {id} failed: {e}"),
            }
        }
    }

    // ------------------------------------------------------------ membership messages

    pub fn log(&self, id: &str) -> Res<UnitLog> {
        self.read(id, |i| Ok(i.log()))
    }

    pub fn key(&self, id: &str) -> Option<UnitKey> {
        self.read(id, |i| i.key.clone().ok_or(ShareError::Key)).ok()
    }

    pub fn key_epoch(&self, id: &str) -> Option<u64> {
        self.key(id).map(|k| k.epoch)
    }

    /// Effective members of a unit (this device included).
    pub fn effective(&self, id: &str, p: &Peers) -> Vec<String> {
        self.read(id, |i| Ok(i.effective(p))).unwrap_or_default()
    }

    /// Active units `peer` is an effective member of.
    pub fn units_with(&self, peer: &str, p: &Peers) -> Vec<String> {
        self.lock()
            .values()
            .filter(|i| !i.departed && i.is_effective(peer, p) && i.is_member(&self.me))
            .map(|i| i.unit.id.clone())
            .collect()
    }

    /// Catch-up for `peer` when a session opens: the log of every unit it has a record in
    /// (a device that is not `full` here only hears that it left or was removed).
    pub fn logs_for(&self, peer: &str, p: &Peers) -> Vec<UnitLog> {
        self.lock()
            .values()
            .filter(|i| match i.rec(peer) {
                Some(r) => p.is_full(peer) || r.state != RecState::Member,
                None => false,
            })
            .map(Index::log)
            .collect()
    }

    /// Current keys of the units `peer` is an effective member of.
    pub fn keys_for(&self, peer: &str, p: &Peers) -> Vec<(String, UnitKey)> {
        self.lock()
            .values()
            .filter(|i| !i.departed && i.is_effective(peer, p) && i.is_member(&self.me))
            .filter_map(|i| Some((i.unit.id.clone(), i.key.clone()?)))
            .collect()
    }

    /// A unit log from `from` (unit record and member records).
    pub fn apply_log(&self, log: UnitLog, from: &str, p: &Peers) -> Res<LogOutcome> {
        let id = log.unit.id.clone();
        if !valid_id(&id) || from == self.me || !p.is_full(from) {
            return Ok(LogOutcome::default());
        }
        let mut g = self.lock();
        let (next, out) = match g.get(&id) {
            None => {
                let mine = log.members.iter().any(|r| {
                    r.node_id == self.me && r.state == RecState::Member && r.by != self.me
                });
                let theirs = log
                    .members
                    .iter()
                    .any(|r| r.node_id == from && r.state == RecState::Member);
                if !mine || !theirs {
                    return Ok(LogOutcome::default());
                }
                let mount = match log.unit.kind {
                    UnitKind::Folder => {
                        let taken = self.taken(&g)?;
                        free_name(&log.unit.name, &|c| taken.contains(c))
                    }
                    UnitKind::File => String::new(),
                };
                let mut idx = Index {
                    unit: log.unit.clone(),
                    members: vec![],
                    entries: vec![],
                    holdings: vec![],
                    key: None,
                    local: Local {
                        mount,
                        ..Default::default()
                    },
                    departed: false,
                };
                for r in &log.members {
                    idx.put_rec(r);
                }
                if !idx.is_member(&self.me) || !idx.is_member(from) {
                    return Ok(LogOutcome::default());
                }
                idx.hold_mut(&self.me, |_| {});
                (
                    idx,
                    LogOutcome {
                        joined: true,
                        ..Default::default()
                    },
                )
            }
            Some(cur) => {
                if !cur.is_effective(from, p) {
                    return Ok(LogOutcome::default());
                }
                let mut next = cur.clone();
                let out = self.merge_log(&g, &mut next, &log, p)?;
                (next, out)
            }
        };
        self.save(&next)?;
        g.insert(id, next);
        Ok(out)
    }

    /// Merges member records and the unit name into `idx` and acts on what changed for this
    /// device (leave, rejoin) and for others (drop holdings, rotate after a leave).
    fn merge_log(
        &self,
        g: &BTreeMap<String, Index>,
        idx: &mut Index,
        log: &UnitLog,
        p: &Peers,
    ) -> Res<LogOutcome> {
        let mut out = LogOutcome::default();
        if log.unit.id != idx.unit.id {
            return Ok(out);
        }
        if log.unit.name_ver > idx.unit.name_ver && !log.unit.name.trim().is_empty() {
            idx.unit.name = log.unit.name.clone();
            idx.unit.name_ver = log.unit.name_ver.clone();
        }
        let was_departed = idx.departed;
        let mut gone = vec![];
        for r in &log.members {
            if idx.put_rec(r) && r.node_id != self.me && r.state != RecState::Member {
                gone.push(r.clone());
            }
        }
        for r in &gone {
            idx.holdings.retain(|h| h.node_id != r.node_id);
        }
        let member = idx.is_member(&self.me);
        if !was_departed && !member {
            self.depart(idx)?;
            out.departed = true;
            return Ok(out);
        }
        if was_departed && member {
            let mount = match idx.unit.kind {
                UnitKind::Folder => {
                    let taken = self.taken(g)?;
                    free_name(&idx.unit.name, &|c| taken.contains(c))
                }
                UnitKind::File => String::new(),
            };
            idx.departed = false;
            idx.local = Local {
                mount,
                ..Default::default()
            };
            idx.hold_mut(&self.me, |_| {});
            out.joined = true;
            return Ok(out);
        }
        // After a leave, the effective member with the smallest id rotates the key.
        let left = gone.iter().any(|r| r.state == RecState::Left);
        if !was_departed && left && idx.effective(p).first() == Some(&self.me) {
            let key = idx.rotate(&self.me);
            out.broadcast = Some(Broadcast {
                log: idx.log(),
                to: vec![],
                key: Some(key),
                key_to: idx.others(p),
            });
        }
        Ok(out)
    }

    /// A unit key from `from`; taken from an effective member and only if newer.
    pub fn apply_key(&self, id: &str, key: UnitKey, from: &str, p: &Peers) -> Res<bool> {
        if key.bytes().is_none() || key.minter.is_empty() {
            return Ok(false);
        }
        let ok = self.read(id, |i| {
            Ok(from != self.me
                && i.is_effective(from, p)
                && i.is_member(&self.me)
                && i.key.as_ref().is_none_or(|k| key.order() > k.order()))
        });
        if !ok.unwrap_or(false) {
            return Ok(false);
        }
        self.mutate(id, |i| {
            if i.key.as_ref().is_none_or(|k| key.order() > k.order()) {
                i.key = Some(key);
            }
            Ok(true)
        })
    }

    /// `node` is no longer `full` here (downgraded or removed from the network): in every unit
    /// where it was a member and this device is the effective member with the smallest id,
    /// write its `removed` record and rotate the key.
    pub fn trust_lost(&self, node: &str, p: &Peers) -> Res<Vec<Broadcast>> {
        if p.is_full(node) {
            return Ok(vec![]);
        }
        let ids: Vec<String> = self
            .lock()
            .values()
            .filter(|i| !i.departed && i.is_member(node))
            .filter(|i| i.effective(p).first() == Some(&self.me))
            .map(|i| i.unit.id.clone())
            .collect();
        let mut out = vec![];
        for id in ids {
            out.push(self.mutate(&id, |i| {
                i.local_rec(node, RecState::Removed, &self.me);
                i.holdings.retain(|h| h.node_id != node);
                let key = i.rotate(&self.me);
                let others = i.others(p);
                let mut to = others.clone();
                to.push(node.to_string());
                Ok(Broadcast {
                    log: i.log(),
                    to,
                    key: Some(key),
                    key_to: others,
                })
            })?);
        }
        Ok(out)
    }

    // ------------------------------------------------------------ manifests and blobs

    /// The manifest served to `peer` (an effective member).
    pub fn manifest_for(&self, id: &str, peer: &str, p: &Peers) -> Res<Manifest> {
        self.read(id, |i| {
            if !i.is_effective(peer, p) || peer == self.me {
                return Err(ShareError::NotMember);
            }
            Ok(Manifest {
                unit: i.unit.clone(),
                entries: i.entries.clone(),
                members: i.members.clone(),
                holdings: i.holdings.clone(),
            })
        })
    }

    /// Adopts another member's metadata: unit and member records, entries, holdings.
    pub fn merge(&self, id: &str, m: Manifest, from: &str, p: &Peers) -> Res<LogOutcome> {
        if m.unit.id != id {
            return Err(ShareError::Invalid("manifest of another unit"));
        }
        let mut g = self.lock();
        let cur = g
            .get(id)
            .filter(|i| !i.departed)
            .ok_or(ShareError::NotFound)?;
        if !cur.is_effective(from, p) || from == self.me {
            return Err(ShareError::NotMember);
        }
        let mut next = cur.clone();
        let log = UnitLog {
            unit: m.unit,
            members: m.members,
        };
        let out = self.merge_log(&g, &mut next, &log, p)?;
        if !next.departed {
            next.merge_entries(&m.entries);
            next.merge_holdings(&m.holdings, &self.me);
        }
        self.save(&next)?;
        g.insert(id.to_string(), next);
        Ok(out)
    }

    /// Content with `hash` of a version held here, for `peer` (an effective member).
    pub fn blob_for(&self, id: &str, peer: &str, hash: &str, p: &Peers) -> Res<Vec<u8>> {
        let held = self.read(id, |i| {
            if !i.is_effective(peer, p) || peer == self.me {
                return Err(ShareError::NotMember);
            }
            Ok(i.mine(&self.me).into_iter().flatten().any(|(fid, ver)| {
                i.entry(fid)
                    .and_then(|e| version(e, ver))
                    .is_some_and(|v| v.hash == hash)
            }))
        })?;
        if !held {
            return Err(ShareError::NotFound);
        }
        self.read_blob(id, hash)
    }

    /// Seals data served for a unit with its key: `epoch u64 BE || minter len u8 || minter ||
    /// nonce || ciphertext`, AD = unit, epoch, minter and `label` (content hash or "manifest").
    pub fn seal(&self, id: &str, label: &str, plain: &[u8]) -> Res<Vec<u8>> {
        let k = self.key(id).ok_or(ShareError::Key)?;
        let bytes = k.bytes().ok_or(ShareError::Key)?;
        let ad = seal_ad(id, &k, label);
        let ct = encrypt(&Key::from_bytes(bytes), plain, ad.as_bytes())?;
        let minter = k.minter.as_bytes();
        let len = u8::try_from(minter.len()).map_err(|_| ShareError::Key)?;
        let mut out = Vec::with_capacity(9 + minter.len() + ct.len());
        out.extend_from_slice(&k.epoch.to_be_bytes());
        out.push(len);
        out.extend_from_slice(minter);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Opens data sealed by another member; fails unless it was sealed with this device's
    /// current key of the unit.
    pub fn unseal(&self, id: &str, label: &str, data: &[u8]) -> Res<Vec<u8>> {
        let k = self.key(id).ok_or(ShareError::Key)?;
        let epoch = data
            .get(..8)
            .and_then(|b| <[u8; 8]>::try_from(b).ok())
            .map(u64::from_be_bytes)
            .ok_or(ShareError::Key)?;
        let len = usize::from(*data.get(8).ok_or(ShareError::Key)?);
        let minter = data.get(9..9 + len).ok_or(ShareError::Key)?;
        if epoch != k.epoch || minter != k.minter.as_bytes() {
            return Err(ShareError::Key);
        }
        let bytes = k.bytes().ok_or(ShareError::Key)?;
        decrypt(
            &Key::from_bytes(bytes),
            &data[9 + len..],
            seal_ad(id, &k, label).as_bytes(),
        )
        .map_err(|_| ShareError::Key)
    }

    // ------------------------------------------------------------ files

    pub fn files(&self, id: &str, p: &Peers) -> Res<Vec<Listed>> {
        self.read(id, |i| Ok(i.listed(p)))
    }

    pub fn details(&self, id: &str, fid: &str, p: &Peers) -> Res<Details> {
        self.read(id, |i| {
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            let held = i.held(e, p);
            if held.is_empty() {
                return Err(ShareError::NotFound);
            }
            let mut versions: Vec<VersionView> = e
                .versions
                .iter()
                .map(|v| {
                    let mut holders: Vec<String> = held
                        .iter()
                        .filter(|(_, x)| x.ver == v.ver)
                        .map(|(n, _)| n.to_string())
                        .collect();
                    holders.sort();
                    VersionView {
                        ver: v.ver.clone(),
                        parent: v.parent.clone(),
                        path: v.path.clone(),
                        size: v.size,
                        modified: v.modified,
                        hash: v.hash.clone(),
                        holders,
                    }
                })
                .collect();
            versions.sort_by(|a, b| a.ver.cmp(&b.ver));
            Ok(Details {
                file_id: e.file_id.clone(),
                kind: e.kind,
                here: i.held_here(fid, &self.me).map(|v| v.ver.clone()),
                versions,
            })
        })
    }

    /// Content of the version held here.
    pub fn content(&self, id: &str, fid: &str) -> Res<Vec<u8>> {
        let hash = self.read(id, |i| {
            let v = i.held_here(fid, &self.me).ok_or(ShareError::NotFound)?;
            if v.hash.is_empty() {
                return Err(FilesError::IsDir.into());
            }
            Ok(v.hash.clone())
        })?;
        self.read_blob(id, &hash)
    }

    /// Next version stamp for an entry: later than every version it has.
    fn next_ver(&self, e: Option<&Entry>) -> Ver {
        let after = e
            .into_iter()
            .flat_map(|e| &e.versions)
            .map(|v| v.ver.ts + 1)
            .max()
            .unwrap_or(0);
        Ver {
            ts: now_u64().max(after),
            by: self.me.clone(),
        }
    }

    /// Adds directory entries (held here) for the ancestors of `path` not listed yet.
    fn ensure_parents(&self, i: &mut Index, path: &str, p: &Peers) -> Res<()> {
        let listed = i.listed(p);
        let parts: Vec<&str> = path.split('/').collect();
        let mut cur = String::new();
        for part in &parts[..parts.len() - 1] {
            if !cur.is_empty() {
                cur.push('/');
            }
            cur.push_str(part);
            match listed.iter().find(|l| l.path == cur) {
                Some(l) if l.kind == FileKind::File => return Err(FilesError::NotDir.into()),
                Some(l) if l.here => {}
                Some(l) => {
                    // listed elsewhere: hold its shown version here too
                    let fid = l.file_id.clone();
                    let e = i.entry(&fid).ok_or(ShareError::NotFound)?;
                    let v = i.newest_held(e, p).ok_or(ShareError::NotFound)?.ver.clone();
                    i.hold_mut(&self.me, |h| {
                        h.insert(fid, v);
                    });
                }
                None => self.add_dir(i, &cur),
            }
        }
        Ok(())
    }

    fn add_dir(&self, i: &mut Index, path: &str) {
        let fid = new_id();
        let ver = self.next_ver(None);
        i.entries.push(Entry {
            file_id: fid.clone(),
            kind: FileKind::Dir,
            versions: vec![Version {
                ver: ver.clone(),
                parent: None,
                path: path.into(),
                size: 0,
                modified: now_ms(),
                hash: String::new(),
            }],
        });
        i.hold_mut(&self.me, |h| {
            h.insert(fid, ver);
        });
    }

    /// A new file, or a new version when `path` is a listed file (its parent is the version
    /// held here, else the newest held one).
    pub fn upload(&self, id: &str, path: &str, data: &[u8], p: &Peers) -> Res<Listed> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(ShareError::Invalid("invalid path"));
        }
        let hash = self.store_blob(id, data)?;
        let fid = self.mutate(id, |i| {
            let listed = i.listed(p);
            let existing = match listed.iter().find(|l| l.path == path) {
                Some(l) if l.kind == FileKind::Dir => return Err(FilesError::IsDir.into()),
                Some(l) => Some(l.file_id.clone()),
                None if i.unit.kind == UnitKind::File => {
                    return Err(ShareError::Invalid(
                        "a shared file only takes new versions of itself",
                    ));
                }
                None => None,
            };
            let version_of = |parent: Option<Ver>, ver: Ver| Version {
                ver,
                parent,
                path: path.clone(),
                size: data.len() as u64,
                modified: now_ms(),
                hash: hash.clone(),
            };
            let fid = match existing {
                Some(fid) => {
                    let e = i.entry(&fid).ok_or(ShareError::NotFound)?;
                    let parent = match i.held_here(&fid, &self.me) {
                        Some(v) => v.ver.clone(),
                        None => i.newest_held(e, p).ok_or(ShareError::NotFound)?.ver.clone(),
                    };
                    let ver = self.next_ver(Some(e));
                    let v = version_of(Some(parent), ver.clone());
                    if let Some(e) = i.entries.iter_mut().find(|e| e.file_id == fid) {
                        e.versions.push(v);
                    }
                    i.hold_mut(&self.me, |h| {
                        h.insert(fid.clone(), ver);
                    });
                    fid
                }
                None => {
                    self.ensure_parents(i, &path, p)?;
                    let fid = new_id();
                    let ver = self.next_ver(None);
                    let v = version_of(None, ver.clone());
                    i.entries.push(Entry {
                        file_id: fid.clone(),
                        kind: FileKind::File,
                        versions: vec![v],
                    });
                    i.hold_mut(&self.me, |h| {
                        h.insert(fid.clone(), ver);
                    });
                    fid
                }
            };
            i.local.skip.remove(&fid);
            Ok(fid)
        })?;
        self.listed_one(id, &fid, p)
    }

    fn listed_one(&self, id: &str, fid: &str, p: &Peers) -> Res<Listed> {
        self.files(id, p)?
            .into_iter()
            .find(|l| l.file_id == fid)
            .ok_or(ShareError::NotFound)
    }

    /// A folder in a folder unit (held here).
    pub fn mkdir(&self, id: &str, path: &str, p: &Peers) -> Res<()> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(ShareError::Invalid("invalid path"));
        }
        self.mutate(id, |i| {
            if i.unit.kind == UnitKind::File {
                return Err(ShareError::Invalid("a shared file has no folders"));
            }
            match i.listed(p).iter().find(|l| l.path == path) {
                Some(l) if l.kind == FileKind::File => return Err(FilesError::Exists.into()),
                Some(l) if l.here => return Ok(()),
                _ => {}
            }
            self.ensure_parents(i, &format!("{path}/x"), p)
        })
    }

    /// Rename or move: a new version with the same content (for a folder, of it and of every
    /// entry below it, all of which must be held here).
    pub fn rename(&self, id: &str, fid: &str, to: &str, p: &Peers) -> Res<()> {
        let to = normalize(to)?;
        if to.is_empty() {
            return Err(ShareError::Invalid("invalid path"));
        }
        self.mutate(id, |i| {
            if i.unit.kind == UnitKind::File && to.contains('/') {
                return Err(ShareError::Invalid("a shared file cannot move"));
            }
            let from = i
                .held_here(fid, &self.me)
                .ok_or(ShareError::Conflict("not on this device"))?
                .path
                .clone();
            if from == to {
                return Ok(());
            }
            if to.starts_with(&format!("{from}/")) {
                return Err(ShareError::Invalid("cannot move a folder into itself"));
            }
            let listed = i.listed(p);
            if listed.iter().any(|l| l.path == to) {
                return Err(FilesError::Exists.into());
            }
            let mut moving = vec![fid.to_string()];
            if i.entry(fid).is_some_and(|e| e.kind == FileKind::Dir) {
                for l in listed
                    .iter()
                    .filter(|l| l.path.starts_with(&format!("{from}/")))
                {
                    if !l.here {
                        return Err(ShareError::Conflict("get the whole folder first"));
                    }
                    moving.push(l.file_id.clone());
                }
            }
            self.ensure_parents(i, &to, p)?;
            for m in moving {
                let cur = i
                    .held_here(&m, &self.me)
                    .ok_or(ShareError::NotFound)?
                    .clone();
                let path = match cur.path.strip_prefix(&format!("{from}/")) {
                    Some(rest) => format!("{to}/{rest}"),
                    None => to.clone(),
                };
                let ver = self.next_ver(i.entry(&m));
                let v = Version {
                    ver: ver.clone(),
                    parent: Some(cur.ver.clone()),
                    path,
                    ..cur
                };
                if let Some(e) = i.entries.iter_mut().find(|e| e.file_id == m) {
                    e.versions.push(v);
                }
                i.hold_mut(&self.me, |h| {
                    h.insert(m.clone(), ver);
                });
            }
            Ok(())
        })
    }

    /// Deletes this device's copy only (a folder: with everything held below it).
    pub fn delete_local(&self, id: &str, fid: &str, _p: &Peers) -> Res<()> {
        self.mutate(id, |i| {
            let v = i
                .held_here(fid, &self.me)
                .ok_or(ShareError::NotFound)?
                .clone();
            let mut drop = vec![fid.to_string()];
            if v.hash.is_empty() {
                let prefix = format!("{}/", v.path);
                for (f, ver) in i.mine(&self.me).into_iter().flatten() {
                    if i.entry(f)
                        .and_then(|e| version(e, ver))
                        .is_some_and(|x| x.path.starts_with(&prefix))
                    {
                        drop.push(f.clone());
                    }
                }
            }
            i.hold_mut(&self.me, |h| {
                for f in &drop {
                    h.remove(f);
                }
            });
            i.local.skip.extend(drop);
            Ok(())
        })
    }

    /// Keep mine / Keep: dismisses `ver` of `fid` here.
    pub fn keep(&self, id: &str, fid: &str, ver: &Ver) -> Res<()> {
        self.mutate(id, |i| {
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            version(e, ver).ok_or(ShareError::NotFound)?;
            i.local.kept.insert((fid.to_string(), ver.clone()));
            Ok(())
        })
    }

    fn plan(&self, i: &Index, e: &Entry, v: &Version, p: &Peers) -> Fetch {
        let mut holders: Vec<String> = i
            .held(e, p)
            .into_iter()
            .filter(|(n, x)| x.ver == v.ver && *n != self.me)
            .map(|(n, _)| n.to_string())
            .collect();
        holders.sort_by_key(|n| !p.is_online(n));
        let local = v.hash.is_empty() || self.blob_path(&i.unit.id, &v.hash).exists();
        Fetch {
            file_id: e.file_id.clone(),
            ver: v.ver.clone(),
            hash: v.hash.clone(),
            size: v.size,
            holders,
            local,
        }
    }

    /// What to download to get `fid` here: `ver`, or the newest held version. `None` when
    /// nothing is needed (that version, or with no `ver` any version, is held here).
    pub fn fetch_plan(
        &self,
        id: &str,
        fid: &str,
        ver: Option<&Ver>,
        p: &Peers,
    ) -> Res<Option<Fetch>> {
        self.read(id, |i| {
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            let target = match ver {
                Some(ver) => i
                    .held(e, p)
                    .into_iter()
                    .map(|(_, v)| v)
                    .find(|v| &v.ver == ver)
                    .ok_or(ShareError::NotFound)?,
                None => i.newest_held(e, p).ok_or(ShareError::NotFound)?,
            };
            let mine = i.held_here(fid, &self.me);
            if mine.is_some_and(|m| m.ver == target.ver) || (ver.is_none() && mine.is_some()) {
                return Ok(None);
            }
            Ok(Some(self.plan(i, e, target, p)))
        })
    }

    /// Listed entries at or below `path` not held here (Get all).
    pub fn fetch_plans_under(&self, id: &str, path: &str, p: &Peers) -> Res<Vec<Fetch>> {
        let path = normalize(path)?;
        self.read(id, |i| {
            Ok(self.missing(i, p, |l| under(&l.path, &path), false))
        })
    }

    /// Autosync: listed entries not held here and not deleted here (none when it is off).
    pub fn autosync_plans(&self, id: &str, p: &Peers) -> Res<Vec<Fetch>> {
        self.read(id, |i| {
            if !i.local.autosync {
                return Ok(vec![]);
            }
            Ok(self.missing(i, p, |_| true, true))
        })
    }

    fn missing(
        &self,
        i: &Index,
        p: &Peers,
        pick: impl Fn(&Listed) -> bool,
        skip: bool,
    ) -> Vec<Fetch> {
        let mut out = vec![];
        for l in i.listed(p) {
            if l.here || !pick(&l) || (skip && i.local.skip.contains(&l.file_id)) {
                continue;
            }
            if let Some(e) = i.entry(&l.file_id)
                && let Some(v) = i.newest_held(e, p)
            {
                out.push(self.plan(i, e, v, p));
            }
        }
        out
    }

    /// Takes a fetched version as this device's copy, unless it already holds one (a held file
    /// is never replaced here). `explicit` (Get) clears the skip set; autosync respects it.
    /// `data` may be left out when the content is already here. Returns whether it was taken.
    pub fn hold(
        &self,
        id: &str,
        f: &Fetch,
        data: Option<&[u8]>,
        explicit: bool,
        p: &Peers,
    ) -> Res<bool> {
        if !f.hash.is_empty() {
            match data {
                Some(d) => {
                    if content_hash(d) != f.hash {
                        return Err(FilesError::HashMismatch.into());
                    }
                    self.store_blob(id, d)?;
                }
                None => {
                    self.read_blob(id, &f.hash)?;
                }
            }
        }
        self.mutate(id, |i| {
            let e = i.entry(&f.file_id).ok_or(ShareError::NotFound)?;
            let v = version(e, &f.ver).ok_or(ShareError::NotFound)?.clone();
            if i.held_here(&f.file_id, &self.me).is_some()
                || (!explicit && i.local.skip.contains(&f.file_id))
            {
                return Ok(false);
            }
            i.hold_mut(&self.me, |h| {
                h.insert(f.file_id.clone(), f.ver.clone());
            });
            if explicit {
                i.local.skip.remove(&f.file_id);
            }
            if v.path.contains('/') {
                self.ensure_parents(i, &v.path, p)?;
            }
            Ok(true)
        })
    }

    /// What Update / Apply / Save as copy needs for `ver` of `fid` (`local`: nothing to
    /// download).
    pub fn update_needs(&self, id: &str, fid: &str, ver: &Ver, p: &Peers) -> Res<Fetch> {
        self.read(id, |i| {
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            let v = version(e, ver).ok_or(ShareError::NotFound)?;
            Ok(self.plan(i, e, v, p))
        })
    }

    /// Update / Apply: replaces or renames this device's copy to `ver`.
    pub fn update(
        &self,
        id: &str,
        fid: &str,
        ver: &Ver,
        data: Option<&[u8]>,
        p: &Peers,
    ) -> Res<()> {
        let (hash, path) = self.read(id, |i| {
            i.held_here(fid, &self.me)
                .ok_or(ShareError::Conflict("not on this device"))?;
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            let v = version(e, ver).ok_or(ShareError::NotFound)?;
            Ok((v.hash.clone(), v.path.clone()))
        })?;
        self.content_for(id, &hash, data)?;
        self.mutate(id, |i| {
            if path.contains('/') {
                self.ensure_parents(i, &path, p)?;
            }
            i.hold_mut(&self.me, |h| {
                h.insert(fid.to_string(), ver.clone());
            });
            Ok(())
        })
    }

    /// Makes sure the content with `hash` is stored here (from `data`, verified) and returns it.
    fn content_for(&self, id: &str, hash: &str, data: Option<&[u8]>) -> Res<Vec<u8>> {
        if hash.is_empty() {
            return Ok(vec![]);
        }
        match data {
            Some(d) if content_hash(d) == hash => {
                self.store_blob(id, d)?;
                Ok(d.to_vec())
            }
            Some(_) => Err(FilesError::HashMismatch.into()),
            None => self.read_blob(id, hash),
        }
    }

    /// Save as copy: `ver` next to the local file as `<name> (<device>).<ext>`; a new entry
    /// held here in a folder unit, an unshared Private file for a file unit.
    pub fn save_copy(
        &self,
        id: &str,
        fid: &str,
        ver: &Ver,
        data: Option<&[u8]>,
        p: &Peers,
    ) -> Res<String> {
        let (kind, hash, base, mount) = self.read(id, |i| {
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            if e.kind == FileKind::Dir {
                return Err(FilesError::IsDir.into());
            }
            let v = version(e, ver).ok_or(ShareError::NotFound)?;
            let base = i.held_here(fid, &self.me).unwrap_or(v).path.clone();
            Ok((i.unit.kind, v.hash.clone(), base, i.local.mount.clone()))
        })?;
        let bytes = self.content_for(id, &hash, data)?;
        let (dir, name) = match base.rsplit_once('/') {
            Some((d, n)) => (format!("{d}/"), n.to_string()),
            None => (String::new(), base.clone()),
        };
        let copy = format!("{dir}{}", copy_name(&name, &p.name(&ver.by)));
        match kind {
            UnitKind::File => {
                let taken: HashSet<String> =
                    self.private.list()?.into_iter().map(|e| e.path).collect();
                let path = free_name(&join(&mount, &copy), &|c| taken.contains(c));
                self.private.write(&path, &bytes)?;
                Ok(path)
            }
            UnitKind::Folder => {
                let taken: HashSet<String> =
                    self.files(id, p)?.into_iter().map(|l| l.path).collect();
                let path = free_name(&copy, &|c| taken.contains(c));
                self.upload(id, &path, &bytes, p)?;
                Ok(path)
            }
        }
    }
}

fn seal_ad(id: &str, k: &UnitKey, label: &str) -> String {
    format!("{SEAL_AAD}{id}|{}|{}|{label}", k.epoch, k.minter)
}

fn write_new(path: &Path, data: &[u8]) -> Res<()> {
    let mut f = crate::fsutil::create_new_private(path).map_err(FilesError::from)?;
    f.write_all(data).map_err(FilesError::from)?;
    f.sync_all().map_err(FilesError::from)?;
    Ok(())
}
