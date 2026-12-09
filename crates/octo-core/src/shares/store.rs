//! On-disk store of the units this device is in: `<root>/<id>/index.bin` (encrypted with the
//! device's at-rest key) and `<root>/<id>/blobs/<hash>` (content of the versions held here,
//! encrypted with the same key). Index changes happen under one lock; a blob is streamed in
//! (to `<random>.part`, then renamed to its hash) outside it under a lease that keeps the
//! collection of unused blobs away from it until it is held or dropped.
//!
//! Blobs are written in segments (`crypto::stream`, AD `octo-share-blob-v2|<unit>`) and read
//! back with their content hash checked at the end, so a blob swapped for another one fails.
//! One-shot blobs (`nonce || ciphertext`, AD `octo-share-blob-v1|<hash>`) written before stay
//! readable; they are told apart by the stream magic at the start.
use super::*;
use crate::crypto::stream::{Decryptor, Encryptor, is_stream};
use crate::crypto::{Key, decrypt, encrypt};
use crate::files::path::normalize;
use crate::files::private::{
    BlobReader, Hasher, PrivateFiles, content_hash, copy_hashed, stream_err,
};
use crate::fsutil::now_ms;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

const INDEX_AAD: &str = "octo-share-index-v1|";
const BLOB_AAD: &str = "octo-share-blob-v1|";
const BLOB_V2_AAD: &str = "octo-share-blob-v2|";
const SEAL_AAD: &str = "octo-share-seal-v1|";
/// How far above the highest epoch seen a received key may be.
const MAX_EPOCH_JUMP: u64 = 1_000_000;
/// Largest one-shot sealed blob taken from an older member (they sent at most 50 MB).
const ONE_SHOT_MAX: u64 = 64 * 1024 * 1024;

type Leases = Arc<Mutex<HashMap<String, usize>>>;

pub struct Shares {
    root: PathBuf,
    key: Key,
    me: String,
    private: Arc<PrivateFiles>,
    units: Mutex<BTreeMap<String, Index>>,
    /// Blob file names being written or waiting to be held: never collected.
    leases: Leases,
    /// Held through a whole `share_path` or the keeping of a departed unit's files (they
    /// stream outside `units`), so two never overlap.
    moving: Mutex<()>,
}

/// Keeps one blob file name out of collection while alive.
struct Lease {
    leases: Leases,
    name: String,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut g = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = g.get_mut(&self.name) {
            *n -= 1;
            if *n == 0 {
                g.remove(&self.name);
            }
        }
    }
}

/// A blob stored by [`Shares::put`]: kept on disk while this lives, so `hold`, `update` or
/// `save_copy` can take it (with no data passed).
pub struct Stored {
    pub hash: String,
    pub size: u64,
    _lease: Lease,
}

/// Checks the plaintext hash once the reader reaches the end. The last byte is held back
/// until then: a reader of exactly the announced length never sees content that does not
/// match as complete.
struct Verified<R> {
    inner: R,
    h: Option<Hasher>,
    want: String,
    held: Option<u8>,
}

impl<R> Verified<R> {
    fn new(inner: R, want: &str) -> Self {
        Self {
            inner,
            h: Some(Hasher::default()),
            want: want.to_string(),
            held: None,
        }
    }
}

impl<R: Read> Read for Verified<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            let Some(h) = self.h.as_mut() else {
                // checked: only the held byte is left
                return Ok(self.held.take().map_or(0, |b| {
                    buf[0] = b;
                    1
                }));
            };
            let mut one = [0u8; 1];
            // with one byte held and room for one, read into a side buffer
            let (off, dst): (usize, &mut [u8]) = match self.held {
                Some(_) if buf.len() == 1 => (0, &mut one),
                Some(b) => {
                    buf[0] = b;
                    self.held = None;
                    (1, &mut buf[1..])
                }
                None => (0, &mut buf[..]),
            };
            let n = self.inner.read(dst)?;
            if n == 0 {
                if off == 1 {
                    self.held = Some(buf[0]);
                }
                if let Some(h) = self.h.take()
                    && h.finish() != self.want
                {
                    self.held = None;
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "blob does not match its hash",
                    ));
                }
                continue;
            }
            h.update(&dst[..n]);
            if dst.len() == 1 && off == 0 && self.held.is_some() {
                // the side buffer: hand out the held byte, hold the new one
                buf[0] = self.held.replace(one[0]).unwrap_or(one[0]);
                return Ok(1);
            }
            let total = off + n;
            self.held = Some(buf[total - 1]);
            if total > 1 {
                return Ok(total - 1);
            }
        }
    }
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
            leases: Arc::default(),
            moving: Mutex::new(()),
        };
        for idx in s.lock().values() {
            s.gc(idx);
        }
        s.finish_keeping();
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

    /// Runs `f` on a copy of an active unit; saved and kept only if it succeeds. Blob writes
    /// belong inside `f`: they then happen under the same lock as the collection afterwards.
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

    fn lease(&self, name: &str) -> Lease {
        let mut g = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        *g.entry(name.to_string()).or_default() += 1;
        Lease {
            leases: self.leases.clone(),
            name: name.to_string(),
        }
    }

    fn leased(&self, name: &str) -> bool {
        let g = self.leases.lock().unwrap_or_else(|e| e.into_inner());
        g.contains_key(name)
    }

    /// Streams `src` into a chunked blob of unit `id` (refused unless its hash is `expect`).
    /// Written to `<random>.part`, synced and renamed to its hash: nothing partial is kept.
    /// Safe with or without the lock held.
    fn store_blob_from(&self, id: &str, src: &mut dyn Read, expect: Option<&str>) -> Res<Stored> {
        let dir = self.dir(id).join("blobs");
        std::fs::create_dir_all(&dir).map_err(FilesError::from)?;
        let part = format!("{}.part", uuid::Uuid::new_v4().simple());
        let _writing = self.lease(&part);
        let tmp = dir.join(&part);
        let written = (|| -> Result<(String, u64), FilesError> {
            let mut f = crate::fsutil::create_new_private(&tmp)?;
            let w = std::io::BufWriter::with_capacity(256 * 1024, &mut f);
            let aad = format!("{BLOB_V2_AAD}{id}");
            let mut enc = Encryptor::new(&self.key, aad.as_bytes(), w)?;
            let (hash, len) = copy_hashed(src, &mut enc).map_err(stream_err)?;
            drop(enc.finish()?);
            f.sync_all()?;
            Ok((hash, len))
        })();
        let (hash, size) = match written {
            Ok(x) => x,
            Err(e) => {
                let _ = std::fs::remove_file(&tmp);
                return Err(e.into());
            }
        };
        if expect.is_some_and(|h| h != hash) {
            let _ = std::fs::remove_file(&tmp);
            return Err(FilesError::HashMismatch.into());
        }
        let lease = self.lease(&hash);
        let path = dir.join(&hash);
        if path.exists() {
            let _ = std::fs::remove_file(&tmp);
        } else if let Err(e) = std::fs::rename(&tmp, &path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(FilesError::from(e).into());
        }
        Ok(Stored {
            hash,
            size,
            _lease: lease,
        })
    }

    /// Stores `data` as a blob; returns its hash. Call with the lock held (inside `mutate`, or
    /// while holding the guard), so the blob is referenced before the next collection.
    fn store_blob(&self, id: &str, data: &[u8]) -> Res<String> {
        Ok(self.store_blob_from(id, &mut &data[..], None)?.hash)
    }

    /// A reader of blob `hash` of unit `id`: chunked blobs are decrypted as they are read and
    /// fail at the end unless the content matches `hash`; one-shot blobs are decrypted whole.
    fn open_blob(&self, id: &str, hash: &str) -> Res<BlobReader> {
        if !is_hash(hash) {
            return Err(ShareError::NotFound);
        }
        let f = std::fs::File::open(self.blob_path(id, hash)).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => ShareError::NotFound,
            _ => ShareError::Files(e.into()),
        })?;
        let mut r = std::io::BufReader::with_capacity(128 * 1024, f);
        let mut head = [0u8; 8];
        r.read_exact(&mut head).map_err(|_| FilesError::Corrupt)?;
        let r = std::io::Cursor::new(head).chain(r);
        if is_stream(&head) {
            let aad = format!("{BLOB_V2_AAD}{id}");
            let d = Decryptor::new(&self.key, aad.as_bytes(), r).map_err(stream_err)?;
            return Ok(Box::new(Verified::new(d, hash)));
        }
        let mut ct = Vec::new();
        let mut r = r;
        r.read_to_end(&mut ct).map_err(FilesError::from)?;
        let plain = decrypt(&self.key, &ct, format!("{BLOB_AAD}{hash}").as_bytes())?;
        Ok(Box::new(std::io::Cursor::new(plain)))
    }

    fn read_blob(&self, id: &str, hash: &str) -> Res<Vec<u8>> {
        let mut out = Vec::new();
        self.open_blob(id, hash)?
            .read_to_end(&mut out)
            .map_err(stream_err)?;
        Ok(out)
    }

    /// Makes sure blob `hash` is here: from `data` (verified and stored), else it must be
    /// stored already (by `put`). Called with the lock held.
    fn ensure_content(&self, id: &str, hash: &str, data: Option<&[u8]>) -> Res<()> {
        if hash.is_empty() {
            return Ok(());
        }
        match data {
            Some(d) if content_hash(d) == hash => {
                self.store_blob(id, d)?;
                Ok(())
            }
            Some(_) => Err(FilesError::HashMismatch.into()),
            None if is_hash(hash) && self.blob_path(id, hash).exists() => Ok(()),
            None => Err(ShareError::NotFound),
        }
    }

    /// Streams `src` into a blob of active unit `id` (refused unless its hash is `expect`).
    /// The blob stays on disk while the returned [`Stored`] lives; `hold`, `update` and
    /// `save_copy` with no data take it.
    pub fn put(&self, id: &str, src: &mut dyn Read, expect: Option<&str>) -> Res<Stored> {
        self.read(id, |_| Ok(()))?;
        self.store_blob_from(id, src, expect)
    }

    /// Removes blob files no version held here refers to (and leftovers of interrupted writes).
    /// Called with the lock held.
    fn gc(&self, idx: &Index) {
        let used: HashSet<&str> = idx
            .mine(&self.me)
            .into_iter()
            .flatten()
            .filter_map(|(fid, ver)| version(idx.entry(fid)?, ver))
            .map(|v| v.hash.as_str())
            .chain(idx.keep.iter().map(|k| k.hash.as_str()))
            .collect();
        let Ok(dir) = std::fs::read_dir(self.dir(&idx.unit.id).join("blobs")) else {
            return;
        };
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if !used.contains(name.as_str()) && !self.leased(&name) {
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

    /// Mount of a unit joined here: its name (` (2)` on a clash) for a folder, the unit id when
    /// the name is not one safe path component; the top level for a file.
    fn join_mount(&self, g: &BTreeMap<String, Index>, unit: &Unit) -> Res<String> {
        Ok(match unit.kind {
            UnitKind::Folder if valid_name(&unit.name) => {
                let taken = self.taken(g)?;
                free_name(&unit.name, &|c| taken.contains(c))
            }
            UnitKind::Folder => unit.id.clone(),
            UnitKind::File => String::new(),
        })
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
            key: Some(UnitKey::generate(1, &self.me, vec![self.me.clone()])),
            local: Local {
                mount,
                ..Default::default()
            },
            departed: false,
            epoch_seen: 1,
            vouched: vec![],
            presented: vec![],
            refused: BTreeMap::new(),
            keep: vec![],
        }
    }

    /// Shares an existing Private folder or file in place: its files move into a new unit
    /// held entirely here. When the originals cannot all be removed, the ones removed are
    /// written back and the unit is dropped.
    pub fn share_path(&self, from_path: &str, p: &Peers) -> Res<UnitView> {
        let path = normalize(from_path)?;
        if path.is_empty() {
            return Err(ShareError::Invalid("cannot share the whole Private space"));
        }
        // The files stream into the new unit outside the units lock, which stays free for
        // everything else; the unit is added once they are in and the originals are gone.
        let _moving = self.moving.lock().unwrap_or_else(|e| e.into_inner());
        Self::nested(&self.lock(), &path, p)?;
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
        let mut hashes = HashMap::new();
        let built = (|| -> Res<()> {
            for (rel, e) in &items {
                let ver = Ver {
                    ts: idx.unit.created_ts,
                    by: self.me.clone(),
                };
                let hash = match e.kind {
                    FileKind::File => {
                        let (_, mut r) = self.private.open_read(&e.path)?;
                        self.store_blob_from(&id, &mut r, None)?.hash
                    }
                    FileKind::Dir => String::new(),
                };
                hashes.insert(e.path.clone(), hash.clone());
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
            self.save(&idx)
        })();
        if let Err(e) = built {
            let _ = std::fs::remove_dir_all(self.dir(&id));
            return Err(e);
        }
        // The unit holds everything now: remove the originals, deepest first.
        let mut moved: Vec<&str> = items.iter().map(|(_, e)| e.path.as_str()).collect();
        if target.kind == FileKind::Dir {
            moved.insert(0, &path);
        }
        let mut removed: Vec<&str> = vec![];
        let mut failed = None;
        for path in moved.into_iter().rev() {
            if let Err(err) = self.private.delete(path) {
                failed = Some(ShareError::from(err));
                break;
            }
            removed.push(path);
        }
        let mut g = self.lock();
        let failed = match failed {
            Some(e) => Some(e),
            None => Self::nested(&g, &path, p).err(),
        };
        if let Some(err) = failed {
            drop(g);
            // Undo: write back what was removed (parents first), drop the unit.
            for back in removed.iter().rev() {
                let restored = match hashes.get(*back) {
                    Some(h) if !h.is_empty() => self
                        .open_blob(&id, h)
                        .and_then(|mut r| Ok(self.private.write_from(back, &mut r).map(|_| ())?)),
                    _ => Ok(self.private.mkdir(back)?),
                };
                if let Err(e) = restored {
                    eprintln!("octo: undoing a share: cannot restore a file: {e}");
                }
            }
            let _ = std::fs::remove_dir_all(self.dir(&id));
            return Err(err);
        }
        let view = idx.view(p);
        g.insert(id, idx);
        Ok(view)
    }

    /// Refuses sharing `path` when it is inside a unit or holds one (no nested shares).
    fn nested(g: &BTreeMap<String, Index>, path: &str, p: &Peers) -> Res<()> {
        for i in g.values().filter(|i| !i.departed) {
            let at = match i.unit.kind {
                UnitKind::Folder => i.local.mount.clone(),
                UnitKind::File => {
                    let shown = i.listed(p).into_iter().next().map(|l| l.path);
                    let first = || Some(i.entries.first()?.versions.first()?.path.clone());
                    match shown.or_else(first) {
                        Some(f) => join(&i.local.mount, &f),
                        None => continue,
                    }
                }
            };
            if at.is_empty() {
                continue;
            }
            if under(path, &at) {
                return Err(ShareError::Conflict("already shared"));
            }
            if under(&at, path) {
                return Err(ShareError::Conflict(
                    "a shared folder or file is inside this folder",
                ));
            }
        }
        Ok(())
    }

    /// A new empty folder unit at the top level.
    pub fn create(&self, name: &str, p: &Peers) -> Res<UnitView> {
        if !valid_name(name) {
            return Err(ShareError::Invalid("invalid name"));
        }
        let mut g = self.lock();
        let taken = self.taken(&g)?;
        let mount = free_name(name, &|c| taken.contains(c));
        let idx = self.new_index(UnitKind::Folder, name, mount);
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
        if !valid_name(name) {
            return Err(ShareError::Invalid("invalid name"));
        }
        self.mutate(id, |i| {
            let ts = now_u64().max(i.unit.name_ver.ts.saturating_add(1));
            i.unit.name = name.into();
            i.unit.name_ver = Ver {
                ts,
                by: self.me.clone(),
            };
            Ok(Broadcast {
                log: i.log(),
                to: i.others(p),
                notice: vec![],
                key: None,
                key_to: vec![],
            })
        })
    }

    /// Adds a device that is `full` here; it joins the whole unit and gets the current key.
    pub fn add_member(&self, id: &str, node: &str, p: &Peers) -> Res<Broadcast> {
        if node == self.me || !p.full.contains(node) || !valid_node(node) {
            return Err(ShareError::Invalid("only devices in Private can be added"));
        }
        self.mutate(id, |i| {
            if !i.is_member(node) {
                i.local_rec(node, RecState::Member, &self.me);
            }
            if let Some(k) = i.key.as_mut()
                && !k.members.iter().any(|m| m == node)
            {
                k.members.push(node.to_string());
            }
            Ok(Broadcast {
                log: i.log(),
                to: i.others(p),
                notice: vec![],
                key: i.key.clone(),
                key_to: vec![node.to_string()],
            })
        })
    }

    /// Removes a device from the unit on every device; the key is rotated here (so this device
    /// needs the current key).
    pub fn remove_member(&self, id: &str, node: &str, p: &Peers) -> Res<Broadcast> {
        if node == self.me {
            return self.leave(id, p);
        }
        self.mutate(id, |i| {
            if !i.is_member(node) {
                return Err(ShareError::NotFound);
            }
            if i.key.is_none() {
                return Err(ShareError::Conflict("the share key has not arrived yet"));
            }
            i.local_rec(node, RecState::Removed, &self.me);
            i.holdings.retain(|h| h.node_id != node);
            let key = i.rotate(p).ok_or(ShareError::Key)?;
            let others = i.others(p);
            Ok(Broadcast {
                log: i.log(),
                to: others.clone(),
                notice: vec![(node.to_string(), i.notice(node))],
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
        drop(g);
        self.finish_keeping();
        Ok(Broadcast {
            log,
            to,
            notice: vec![],
            key: None,
            key_to: vec![],
        })
    }

    /// Keeps only the unit and member records. The folders held here are made in the Private
    /// tree at the mount (the top level when the mount is not a valid path) and the files are
    /// listed in `keep`: `finish_keeping` writes them there once the units lock is released.
    fn depart(&self, idx: &mut Index) -> Res<()> {
        let mount = normalize(&idx.local.mount).unwrap_or_default();
        let mut held: Vec<(FileKind, Version)> = idx
            .mine(&self.me)
            .into_iter()
            .flatten()
            .filter_map(|(fid, ver)| {
                let e = idx.entry(fid)?;
                Some((e.kind, version(e, ver)?.clone()))
            })
            .collect();
        // folders first, then files, each by path
        held.sort_by(|a, b| {
            (a.0 == FileKind::File, &a.1.path).cmp(&(b.0 == FileKind::File, &b.1.path))
        });
        let mut keep = idx.keep.clone();
        for (kind, v) in held {
            let path = join(&mount, &v.path);
            match kind {
                FileKind::Dir => {
                    if let Err(e) = self.private.mkdir(&path) {
                        eprintln!("octo: leaving a share: cannot keep a folder: {e}");
                    }
                }
                FileKind::File => keep.push(Keep { path, hash: v.hash }),
            }
        }
        if keep.is_empty() {
            let _ = std::fs::remove_dir_all(self.dir(&idx.unit.id).join("blobs"));
        }
        idx.keep = keep;
        idx.entries.clear();
        idx.holdings.clear();
        idx.key = None;
        idx.local = Local::default();
        idx.departed = true;
        self.save(idx)
    }

    /// Writes the files of left units to the Private tree, streamed outside the units lock,
    /// each under a free name (never replacing a file). A blob missing on disk is skipped
    /// (logged): the rest is kept. Afterwards a still departed unit's blobs are removed.
    fn finish_keeping(&self) {
        let _moving = self.moving.lock().unwrap_or_else(|e| e.into_inner());
        let pending: Vec<(String, Vec<Keep>)> = self
            .lock()
            .iter()
            .filter(|(_, i)| !i.keep.is_empty())
            .map(|(id, i)| (id.clone(), i.keep.clone()))
            .collect();
        for (id, keep) in pending {
            for k in &keep {
                if let Err(e) = self.keep_one(&id, k) {
                    eprintln!("octo: leaving a share: cannot keep a file: {e}");
                }
            }
            let mut g = self.lock();
            // a unit joined and left again meanwhile has a new list: left for the next call
            let Some(cur) = g.get(&id).filter(|i| i.keep == keep) else {
                continue;
            };
            let mut next = cur.clone();
            next.keep.clear();
            if let Err(e) = self.save(&next) {
                eprintln!("octo: leaving share {id}: cannot save its index: {e}");
                continue;
            }
            if next.departed {
                let _ = std::fs::remove_dir_all(self.dir(&id).join("blobs"));
            } else {
                self.gc(&next);
            }
            g.insert(id, next);
        }
    }

    fn keep_one(&self, id: &str, k: &Keep) -> Res<()> {
        let mut r = self.open_blob(id, &k.hash)?;
        let taken: HashSet<String> = self.private.list()?.into_iter().map(|e| e.path).collect();
        let path = free_name(&k.path, &|c| taken.contains(c));
        self.private.write_new_from(&path, &mut r)?;
        Ok(())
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
        drop(g);
        self.finish_keeping();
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

    /// Active units `peer` is an effective member of, or a member not confirmed here yet (a
    /// pull is how it presents itself, see `merge`).
    pub fn units_with(&self, peer: &str, p: &Peers) -> Vec<String> {
        self.lock()
            .values()
            .filter(|i| !i.departed && i.pullable(peer, p) && i.is_member(&self.me))
            .map(|i| i.unit.id.clone())
            .collect()
    }

    /// A pull of `id` from `peer` failed. A member only vouched for is left alone after a few
    /// failures (see `units_with`) until a record about it changes.
    pub fn pull_failed(&self, id: &str, peer: &str, p: &Peers) {
        if let Some(i) = self.lock().get_mut(id)
            && !i.is_effective(peer, p)
            && i.vouched_member(peer, p)
        {
            let n = i.refused.entry(peer.to_string()).or_insert(0);
            *n = n.saturating_add(1);
        }
    }

    /// Catch-up for `peer` when a session opens, for every unit it has a record in: the whole
    /// log when it is an effective member here, else only its own record (no name).
    pub fn logs_for(&self, peer: &str, p: &Peers) -> Vec<UnitLog> {
        self.lock()
            .values()
            .filter(|i| i.rec(peer).is_some())
            .map(|i| {
                if i.is_effective(peer, p) {
                    i.log()
                } else {
                    i.notice(peer)
                }
            })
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

    /// A unit log from `from`. Only records `from` wrote are taken, and only while it is an
    /// effective member here; joining a unit needs a log from a member that added this device.
    pub fn apply_log(&self, log: UnitLog, from: &str, p: &Peers) -> Res<LogOutcome> {
        let out = self.take_log(log, from, p)?;
        if out.departed {
            self.finish_keeping();
        }
        Ok(out)
    }

    fn take_log(&self, log: UnitLog, from: &str, p: &Peers) -> Res<LogOutcome> {
        let id = log.unit.id.clone();
        if !valid_id(&id) || from == self.me || !p.is_full(from) || !valid_node(from) {
            return Ok(LogOutcome::default());
        }
        let mut g = self.lock();
        let (next, out) = match g.get(&id) {
            None => {
                let added_me = log
                    .members
                    .iter()
                    .any(|r| r.node_id == self.me && r.state == RecState::Member && r.by == from);
                // the sender's own membership is taken as it claims (it is `full` here and
                // just added this device); every other record must be its own
                let sender = log
                    .members
                    .iter()
                    .find(|r| r.node_id == from && r.state == RecState::Member);
                let (true, Some(sender)) = (added_me, sender) else {
                    return Ok(LogOutcome::default());
                };
                let mut unit = log.unit.clone();
                if !valid_name(&unit.name) {
                    unit.name = unit.id.clone();
                }
                let mount = self.join_mount(&g, &unit)?;
                let mut idx = Index {
                    unit,
                    members: vec![],
                    entries: vec![],
                    holdings: vec![],
                    key: None,
                    local: Local {
                        mount,
                        ..Default::default()
                    },
                    departed: false,
                    epoch_seen: 0,
                    vouched: vec![],
                    presented: vec![],
                    refused: BTreeMap::new(),
                    keep: vec![],
                };
                if !idx.put_rec(sender) {
                    return Ok(LogOutcome::default());
                }
                idx.take_log(&log.members, from, p);
                if !idx.is_member(&self.me) {
                    return Ok(LogOutcome::default());
                }
                idx.hold_mut(&self.me, |_| {});
                // every member known so far, confirmed or not: a pull from one that is not
                // confirmed yet is how it presents itself when its own log went missing
                let mut pull = idx.others(p);
                pull.extend(
                    idx.vouched
                        .iter()
                        .filter(|r| idx.vouched_member(&r.node_id, p) && r.node_id != self.me)
                        .map(|r| r.node_id.clone()),
                );
                (
                    idx,
                    LogOutcome {
                        joined: true,
                        pull,
                        ..Default::default()
                    },
                )
            }
            Some(cur) => {
                let mut next = cur.clone();
                let out = self.merge_log(&g, &mut next, &log, from, p)?;
                (next, out)
            }
        };
        self.save(&next)?;
        g.insert(id, next);
        Ok(out)
    }

    /// Merges `from`'s member records and unit name into `idx` and acts on what changed for
    /// this device (leave, rejoin) and for others (drop holdings, replace the key).
    fn merge_log(
        &self,
        g: &BTreeMap<String, Index>,
        idx: &mut Index,
        log: &UnitLog,
        from: &str,
        p: &Peers,
    ) -> Res<LogOutcome> {
        let mut out = LogOutcome::default();
        if log.unit.id != idx.unit.id {
            return Ok(out);
        }
        let was_effective = idx.is_effective(from, p);
        let taken = idx.take_log(&log.members, from, p);
        // (a sender that just left was effective when it wrote that)
        if !was_effective {
            if !idx.is_effective(from, p) {
                return Ok(out);
            }
            out.pull.push(from.to_string());
        }
        let name_ok = valid_name(&log.unit.name)
            && log.unit.name_ver.by == from
            && log.unit.name_ver.ts <= max_ts();
        if name_ok && log.unit.name_ver > idx.unit.name_ver {
            idx.unit.name = log.unit.name.clone();
            idx.unit.name_ver = log.unit.name_ver.clone();
        }
        let was_departed = idx.departed;
        let others = |r: &&MemberRec| r.node_id != self.me && r.node_id != from;
        let gone: Vec<&MemberRec> = taken
            .iter()
            .filter(|r| r.node_id != self.me && r.state != RecState::Member)
            .collect();
        // members added by others: this device tells them about itself (its own records)
        // (only those still effective once the whole log is taken)
        let mut added: Vec<String> = taken
            .iter()
            .filter(others)
            .filter(|r| r.state == RecState::Member)
            .map(|r| r.node_id.clone())
            .collect();
        added.sort();
        added.dedup();
        added.retain(|n| idx.is_effective(n, p));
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
            idx.departed = false;
            idx.local = Local {
                mount: self.join_mount(g, &idx.unit)?,
                ..Default::default()
            };
            idx.hold_mut(&self.me, |_| {});
            out.joined = true;
            return Ok(out);
        }
        if !was_departed {
            let left = gone.iter().any(|r| r.state == RecState::Left);
            let rotated = self.rerotate(idx, left, p);
            out.broadcast = introduce(idx, rotated, &added);
        }
        Ok(out)
    }

    /// After a leave, or when the current key reached a device that is no longer an effective
    /// member (concurrent removals), the effective member with the smallest id mints a new key
    /// above every epoch seen, for the current members only.
    fn rerotate(&self, idx: &mut Index, left: bool, p: &Peers) -> Option<Broadcast> {
        if !(left || idx.stale_key(p)) || idx.effective(p).first() != Some(&self.me) {
            return None;
        }
        let key = idx.rotate(p)?;
        Some(Broadcast {
            log: idx.log(),
            to: vec![],
            notice: vec![],
            key: Some(key),
            key_to: idx.others(p),
        })
    }

    /// A unit key from `from`. Taken from an effective member, with a minter that is the
    /// sender or an effective member, and only if newer (and not absurdly far ahead).
    pub fn apply_key(&self, id: &str, key: UnitKey, from: &str, p: &Peers) -> Res<KeyOutcome> {
        let well_formed = key.bytes().is_some()
            && valid_node(&key.minter)
            && key.members.len() <= 4096
            && key.members.iter().all(|m| valid_node(m));
        if !well_formed {
            return Ok(KeyOutcome::default());
        }
        let mut g = self.lock();
        let Some(cur) = g.get(id).filter(|i| !i.departed) else {
            return Ok(KeyOutcome::default());
        };
        let floor = cur.key.as_ref().map_or(0, |k| k.epoch).max(cur.epoch_seen);
        let acceptable = from != self.me
            && cur.is_effective(from, p)
            && cur.is_member(&self.me)
            && (key.minter == from
                || cur.is_effective(&key.minter, p)
                || cur.vouched_member(&key.minter, p))
            && key.epoch <= floor.saturating_add(MAX_EPOCH_JUMP);
        if !acceptable {
            return Ok(KeyOutcome::default());
        }
        let mut next = cur.clone();
        next.epoch_seen = next.epoch_seen.max(key.epoch);
        let adopted = next.key.as_ref().is_none_or(|k| key.order() > k.order());
        if adopted {
            next.key = Some(key);
        }
        let broadcast = if adopted {
            self.rerotate(&mut next, false, p)
        } else {
            None
        };
        self.save(&next)?;
        g.insert(id.to_string(), next);
        Ok(KeyOutcome { adopted, broadcast })
    }

    /// `node` is no longer `full` here (downgraded or removed from the network): in every unit
    /// where it was a member and this device is the effective member with the smallest id (and
    /// has the key), write its `removed` record and rotate.
    pub fn trust_lost(&self, node: &str, p: &Peers) -> Res<Vec<Broadcast>> {
        if p.is_full(node) {
            return Ok(vec![]);
        }
        let ids: Vec<String> = self
            .lock()
            .values()
            .filter(|i| !i.departed && i.is_member(node) && i.key.is_some())
            .filter(|i| i.effective(p).first() == Some(&self.me))
            .map(|i| i.unit.id.clone())
            .collect();
        let mut out = vec![];
        for id in ids {
            out.push(self.mutate(&id, |i| {
                i.local_rec(node, RecState::Removed, &self.me);
                i.holdings.retain(|h| h.node_id != node);
                let key = i.rotate(p).ok_or(ShareError::Key)?;
                let others = i.others(p);
                Ok(Broadcast {
                    log: i.log(),
                    to: others.clone(),
                    notice: vec![(node.to_string(), i.notice(node))],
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

    /// Adopts another member's metadata: its own member records and the unit name, entries,
    /// holdings.
    pub fn merge(&self, id: &str, m: Manifest, from: &str, p: &Peers) -> Res<LogOutcome> {
        if m.unit.id != id {
            return Err(ShareError::Invalid("manifest of another unit"));
        }
        let mut g = self.lock();
        let cur = g
            .get(id)
            .filter(|i| !i.departed)
            .ok_or(ShareError::NotFound)?;
        if from == self.me {
            return Err(ShareError::NotMember);
        }
        let mut next = cur.clone();
        let log = UnitLog {
            unit: m.unit,
            members: m.members,
        };
        // a member not confirmed here yet presents itself with its own manifest
        let was_effective = cur.is_effective(from, p);
        let out = self.merge_log(&g, &mut next, &log, from, p)?;
        if !was_effective && !next.is_effective(from, p) {
            return Err(ShareError::NotMember);
        }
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
        let (_, mut r) = self.blob_reader_for(id, peer, hash, p)?;
        let mut out = Vec::new();
        r.read_to_end(&mut out).map_err(stream_err)?;
        Ok(out)
    }

    /// The size and a reader of the content with `hash` of a version held here, for `peer`
    /// (an effective member).
    pub fn blob_reader_for(
        &self,
        id: &str,
        peer: &str,
        hash: &str,
        p: &Peers,
    ) -> Res<(u64, BlobReader)> {
        let size = self.read(id, |i| {
            if !i.is_effective(peer, p) || peer == self.me {
                return Err(ShareError::NotMember);
            }
            i.mine(&self.me)
                .into_iter()
                .flatten()
                .filter_map(|(fid, ver)| version(i.entry(fid)?, ver))
                .find(|v| v.hash == hash && !hash.is_empty())
                .map(|v| v.size)
                .ok_or(ShareError::NotFound)
        })?;
        Ok((size, self.open_blob(id, hash)?))
    }

    /// The sealed-stream prefix for unit `id`: `epoch u64 BE || minter len u8 || minter`.
    fn seal_prefix(k: &UnitKey) -> Res<Vec<u8>> {
        let minter = k.minter.as_bytes();
        let len = u8::try_from(minter.len()).map_err(|_| ShareError::Key)?;
        let mut out = Vec::with_capacity(9 + minter.len());
        out.extend_from_slice(&k.epoch.to_be_bytes());
        out.push(len);
        out.extend_from_slice(minter);
        Ok(out)
    }

    /// Seals what is written to the returned writer for unit `id` in segments
    /// (`crypto::stream`) after the same prefix as [`Shares::seal`]; AD = unit, epoch, minter
    /// and `label`. `finish` it to write the last segment.
    pub fn seal_writer<W: Write>(&self, id: &str, label: &str, mut w: W) -> Res<Encryptor<W>> {
        let k = self.key(id).ok_or(ShareError::Key)?;
        let bytes = k.bytes().ok_or(ShareError::Key)?;
        w.write_all(&Self::seal_prefix(&k)?)
            .map_err(FilesError::from)?;
        let ad = seal_ad(id, &k, label);
        Ok(Encryptor::new(&Key::from_bytes(bytes), ad.as_bytes(), w).map_err(FilesError::from)?)
    }

    /// Opens data sealed by another member for `label`, read from `r`: segments (as
    /// `seal_writer` writes them) are opened as they are read, and a read fails on any
    /// tampering, truncation or extra data; a one-shot seal from an older member (at most
    /// `ONE_SHOT_MAX`) is opened whole. Fails unless sealed with the current unit key.
    pub fn unseal_reader<R: Read + Send + 'static>(
        &self,
        id: &str,
        label: &str,
        mut r: R,
    ) -> Res<BlobReader> {
        let k = self.key(id).ok_or(ShareError::Key)?;
        let want = Self::seal_prefix(&k)?;
        let mut got = vec![0u8; want.len()];
        r.read_exact(&mut got).map_err(|_| ShareError::Key)?;
        if got != want {
            return Err(ShareError::Key);
        }
        let key = Key::from_bytes(k.bytes().ok_or(ShareError::Key)?);
        let ad = seal_ad(id, &k, label);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic).map_err(|_| ShareError::Key)?;
        let r = std::io::Cursor::new(magic).chain(r);
        if is_stream(&magic) {
            let d = Decryptor::new(&key, ad.as_bytes(), r).map_err(|_| ShareError::Key)?;
            return Ok(Box::new(d));
        }
        let mut ct = Vec::new();
        r.take(ONE_SHOT_MAX + 1)
            .read_to_end(&mut ct)
            .map_err(FilesError::from)?;
        if ct.len() as u64 > ONE_SHOT_MAX {
            return Err(ShareError::Invalid("sealed data too large"));
        }
        let plain = decrypt(&key, &ct, ad.as_bytes()).map_err(|_| ShareError::Key)?;
        Ok(Box::new(std::io::Cursor::new(plain)))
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

    /// Effective membership check for a given node in `id`.
    pub fn is_effective_member(&self, id: &str, node: &str, p: &Peers) -> bool {
        if !valid_id(id) {
            return false;
        }
        self.lock()
            .get(id)
            .filter(|i| !i.departed)
            .is_some_and(|i| i.is_effective(node, p))
    }

    fn attach_version<'a>(
        &self,
        g: &'a BTreeMap<String, Index>,
        id: &str,
        fid: &str,
    ) -> Res<&'a Version> {
        if !valid_id(id) {
            return Err(ShareError::NotMember);
        }
        let i = g
            .get(id)
            .filter(|i| !i.departed && i.is_member(&self.me))
            .ok_or(ShareError::NotMember)?;
        let e = i.entry(fid).ok_or(ShareError::NotFound)?;
        let v = i
            .held_here(fid, &self.me)
            .ok_or(ShareError::Conflict("not on this device"))?;
        if e.kind == FileKind::Dir || v.hash.is_empty() {
            return Err(FilesError::IsDir.into());
        }
        Ok(v)
    }

    /// Returns `(path, size)` for a shared file held here, enforcing unit membership.
    pub fn attach_info(&self, id: &str, fid: &str) -> Res<(String, u64)> {
        let g = self.lock();
        let v = self.attach_version(&g, id, fid)?;
        Ok((v.path.clone(), v.size))
    }

    /// Reads and decrypts a shared file held here, enforcing unit membership.
    pub fn attach_read(&self, id: &str, fid: &str) -> Res<Vec<u8>> {
        let g = self.lock();
        let v = self.attach_version(&g, id, fid)?;
        self.read_blob(id, &v.hash)
    }

    /// Content of the version held here.
    pub fn content(&self, id: &str, fid: &str) -> Res<Vec<u8>> {
        let (_, mut r) = self.content_reader(id, fid)?;
        let mut out = Vec::new();
        r.read_to_end(&mut out).map_err(stream_err)?;
        Ok(out)
    }

    /// The size and a reader of the version held here (decrypted as it is read).
    pub fn content_reader(&self, id: &str, fid: &str) -> Res<(u64, BlobReader)> {
        let g = self.lock();
        let i = g
            .get(id)
            .filter(|i| !i.departed)
            .ok_or(ShareError::NotFound)?;
        i.entry(fid).ok_or(ShareError::NotFound)?;
        let v = i
            .held_here(fid, &self.me)
            .ok_or(ShareError::Conflict("not on this device"))?;
        if v.hash.is_empty() {
            return Err(FilesError::IsDir.into());
        }
        Ok((v.size, self.open_blob(id, &v.hash)?))
    }

    /// Next version stamp for an entry: later than every version it has.
    fn next_ver(&self, e: Option<&Entry>) -> Ver {
        let after = e
            .into_iter()
            .flat_map(|e| &e.versions)
            .map(|v| v.ver.ts.saturating_add(1))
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

    /// The listed file `path` replaces (`None`: a new file), or why it cannot be written.
    fn target(i: &Index, path: &str, new_only: bool, p: &Peers) -> Res<Option<String>> {
        match i.listed(p).iter().find(|l| l.path == path) {
            Some(l) if l.kind == FileKind::Dir => Err(FilesError::IsDir.into()),
            Some(_) if new_only => Err(FilesError::Exists.into()),
            Some(l) => Ok(Some(l.file_id.clone())),
            None if i.unit.kind == UnitKind::File => Err(ShareError::Invalid(
                "a shared file only takes new versions of itself",
            )),
            None => Ok(None),
        }
    }

    /// A new file, or a new version when `path` is a listed file and `new_only` is false, with
    /// the content of blob `hash` (stored already). Runs under the lock (inside `mutate`).
    fn add_file(
        &self,
        i: &mut Index,
        path: &str,
        (hash, size): (&str, u64),
        new_only: bool,
        p: &Peers,
    ) -> Res<String> {
        let existing = Self::target(i, path, new_only, p)?;
        let version_of = |parent: Option<Ver>, ver: Ver| Version {
            ver,
            parent,
            path: path.to_string(),
            size,
            modified: now_ms(),
            hash: hash.to_string(),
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
                self.ensure_parents(i, path, p)?;
                let fid = new_id();
                let ver = self.next_ver(None);
                i.entries.push(Entry {
                    file_id: fid.clone(),
                    kind: FileKind::File,
                    versions: vec![version_of(None, ver.clone())],
                });
                i.hold_mut(&self.me, |h| {
                    h.insert(fid.clone(), ver);
                });
                fid
            }
        };
        i.local.skip.remove(&fid);
        Ok(fid)
    }

    /// A new file, or a new version when `path` is a listed file (its parent is the version
    /// held here, else the newest held one).
    pub fn upload(&self, id: &str, path: &str, data: &[u8], p: &Peers) -> Res<Listed> {
        self.upload_from(id, path, &mut &data[..], p)
    }

    /// `upload` streamed from `src`: checked first, then written to a blob outside the lock,
    /// then added. A cut stream leaves nothing.
    pub fn upload_from(&self, id: &str, path: &str, src: &mut dyn Read, p: &Peers) -> Res<Listed> {
        let path = normalize(path)?;
        if path.is_empty() {
            return Err(ShareError::Invalid("invalid path"));
        }
        self.read(id, |i| Self::target(i, &path, false, p).map(|_| ()))?;
        let s = self.put(id, src, None)?;
        let fid = self.mutate(id, |i| self.add_file(i, &path, (&s.hash, s.size), false, p))?;
        drop(s);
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
    /// `data` may be left out when the content is already here (held, or stored by `put`).
    /// Returns whether it was taken.
    pub fn hold(
        &self,
        id: &str,
        f: &Fetch,
        data: Option<&[u8]>,
        explicit: bool,
        p: &Peers,
    ) -> Res<bool> {
        if let Some(d) = data
            && content_hash(d) != f.hash
        {
            return Err(FilesError::HashMismatch.into());
        }
        self.mutate(id, |i| {
            let e = i.entry(&f.file_id).ok_or(ShareError::NotFound)?;
            let v = version(e, &f.ver).ok_or(ShareError::NotFound)?.clone();
            if v.hash != f.hash {
                return Err(FilesError::HashMismatch.into());
            }
            if i.held_here(&f.file_id, &self.me).is_some()
                || (!explicit && i.local.skip.contains(&f.file_id))
            {
                return Ok(false);
            }
            self.ensure_content(id, &v.hash, data)?;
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
        self.mutate(id, |i| {
            i.held_here(fid, &self.me)
                .ok_or(ShareError::Conflict("not on this device"))?;
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            let v = version(e, ver).ok_or(ShareError::NotFound)?.clone();
            self.ensure_content(id, &v.hash, data)?;
            if v.path.contains('/') {
                self.ensure_parents(i, &v.path, p)?;
            }
            i.hold_mut(&self.me, |h| {
                h.insert(fid.to_string(), ver.clone());
            });
            Ok(())
        })
    }

    /// Save as copy: `ver` next to the local file as `<name> (<device>).<ext>`; a new entry
    /// held here in a folder unit (its free name chosen and taken under one lock), an unshared
    /// Private file for a file unit (streamed outside the lock, created only: never replacing).
    pub fn save_copy(
        &self,
        id: &str,
        fid: &str,
        ver: &Ver,
        data: Option<&[u8]>,
        p: &Peers,
    ) -> Res<String> {
        let file_unit = self.read(id, |i| {
            if i.unit.kind != UnitKind::File {
                return Ok(None);
            }
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            if e.kind == FileKind::Dir {
                return Err(FilesError::IsDir.into());
            }
            let v = version(e, ver).ok_or(ShareError::NotFound)?;
            let base = i.held_here(fid, &self.me).unwrap_or(v).path.clone();
            let mount = normalize(&i.local.mount).unwrap_or_default();
            Ok(Some((v.hash.clone(), base, mount)))
        })?;
        if let Some((hash, base, mount)) = file_unit {
            let (dir, name) = match base.rsplit_once('/') {
                Some((d, n)) => (format!("{d}/"), n),
                None => (String::new(), base.as_str()),
            };
            let copy = format!("{dir}{}", copy_name(name, &p.name(&ver.by)));
            let taken: HashSet<String> = self.private.list()?.into_iter().map(|e| e.path).collect();
            let path = free_name(&join(&mount, &copy), &|c| taken.contains(c));
            let mut slice: &[u8];
            let mut blob: Option<BlobReader> = None;
            let src: &mut dyn Read = match data {
                Some(d) if content_hash(d) != hash => return Err(FilesError::HashMismatch.into()),
                Some(d) => {
                    slice = d;
                    &mut slice
                }
                // stored by `put` (its lease held by the caller) or a version held here
                None => blob.insert(self.open_blob(id, &hash)?),
            };
            self.private
                .write_new_from(&path, src)
                .map_err(|e| match e {
                    FilesError::Io(e) => stream_err(e),
                    e => e,
                })?;
            return Ok(path);
        }
        let mut out = String::new();
        self.mutate(id, |i| {
            let e = i.entry(fid).ok_or(ShareError::NotFound)?;
            if e.kind == FileKind::Dir {
                return Err(FilesError::IsDir.into());
            }
            let v = version(e, ver).ok_or(ShareError::NotFound)?;
            let (hash, size) = (v.hash.clone(), v.size);
            let base = i.held_here(fid, &self.me).unwrap_or(v).path.clone();
            self.ensure_content(id, &hash, data)?;
            let (dir, name) = match base.rsplit_once('/') {
                Some((d, n)) => (format!("{d}/"), n.to_string()),
                None => (String::new(), base.clone()),
            };
            let copy = format!("{dir}{}", copy_name(&name, &p.name(&ver.by)));
            if i.unit.kind == UnitKind::File {
                return Err(ShareError::Conflict("a shared file changed kind"));
            }
            let taken: HashSet<String> = i.listed(p).into_iter().map(|l| l.path).collect();
            let path = free_name(&copy, &|c| taken.contains(c));
            self.add_file(i, &path, (&hash, size), true, p)?;
            out = path;
            Ok(())
        })?;
        Ok(out)
    }
}

/// Adds to `b` (or a new broadcast) this device's log and current key for members just added
/// by others: they take this device's own records only from itself (see `Index::confirm`).
fn introduce(idx: &Index, b: Option<Broadcast>, added: &[String]) -> Option<Broadcast> {
    if added.is_empty() {
        return b;
    }
    let mut b = b.unwrap_or_else(|| Broadcast {
        log: idx.log(),
        to: vec![],
        notice: vec![],
        key: idx.key.clone(),
        key_to: vec![],
    });
    b.log = idx.log();
    for n in added {
        if !b.to.contains(n) {
            b.to.push(n.clone());
        }
        if !b.key_to.contains(n) {
            b.key_to.push(n.clone());
        }
    }
    Some(b)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn verified(data: &[u8], want: String) -> Verified<std::io::Cursor<Vec<u8>>> {
        Verified::new(std::io::Cursor::new(data.to_vec()), &want)
    }

    /// Reads `r` in `step`-byte reads; returns the bytes delivered and whether it failed.
    fn drain(r: &mut impl Read, step: usize) -> (Vec<u8>, bool) {
        let mut out = vec![];
        let mut buf = vec![0u8; step];
        loop {
            match r.read(&mut buf) {
                Ok(0) => return (out, false),
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => return (out, true),
            }
        }
    }

    #[test]
    fn a_blob_that_does_not_match_its_hash_never_delivers_all_its_bytes() {
        // A response announcing the length must not look complete before the hash is checked.
        let data: Vec<u8> = (0..5000u32).map(|i| i as u8).collect();
        for step in [1, 2, 7, 4096, 8192] {
            let (got, failed) = drain(&mut verified(&data, content_hash(&data)), step);
            assert!(!failed, "step {step}");
            assert_eq!(got, data, "step {step}");

            let (got, failed) = drain(&mut verified(&data, content_hash(b"other")), step);
            assert!(failed, "step {step}");
            assert!(got.len() < data.len(), "step {step}: {} bytes", got.len());
        }
        let (got, failed) = drain(&mut verified(b"", content_hash(b"")), 4);
        assert!(got.is_empty() && !failed);
        let (got, failed) = drain(&mut verified(b"", content_hash(b"x")), 4);
        assert!(got.is_empty() && failed);
    }
}
