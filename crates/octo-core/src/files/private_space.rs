//! Private on this device, kept by the file engine (`docs/files.md`): one list for all devices
//! with Private access.
//!
//! Only Octo writes here, so there is no folder to look at. Content is in `blobs/<random id>`,
//! everything else (names, records, which blob is which) in `state.bin`; both are encrypted
//! with the key of this device. Content is written before the state that mentions it and
//! deleted after the state that does not: a crash leaves at most a file that nothing mentions,
//! removed at the next start.
use super::changes::Journal;
use super::engine::{
    Ask, Content, Engine, Fetch, Found, Item, Net, OnlyOn, Purge, Records, Ref, Removal, Scan,
    Storage, items, new_id,
};
use super::path::normalize;
use super::private::{BlobReader, copy_hashed, stream_err};
use super::space::{
    Changes, Line, Old, Removed, Since, above, below, current, deleted, head, held, holders, kind,
    now_ms, parent, progress, versions, with_folders,
};
use super::{FileKind, FilesError, OpenFile};
use crate::crypto::stream::{Decryptor, Encryptor};
use crate::crypto::{Key, decrypt, encrypt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, RwLock};
use tokio::sync::watch;

const STATE_AAD: &[u8] = b"octo-private-state-v1";

/// How a content is stored; its id is the name of the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Blob {
    pub id: String,
    pub size: u64,
    /// As one piece (`nonce || ciphertext`), written by an early Octo.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub whole: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct State {
    engine: Engine,
    /// By content hash.
    blobs: BTreeMap<String, Blob>,
}

pub struct PrivateSpace {
    root: PathBuf,
    key: Key,
    me: String,
    state: Mutex<State>,
    journal: Mutex<Journal>,
    net: RwLock<Net>,
    /// Content that arrived and is not in the state yet, by hash.
    arrived: Mutex<HashMap<String, Blob>>,
    changed: watch::Sender<u64>,
}

fn is_blob_id(n: &str) -> bool {
    n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit())
}

impl PrivateSpace {
    pub fn open(root: &Path, key: Key, me: &str) -> Result<Self, FilesError> {
        fs::create_dir_all(root.join("blobs"))?;
        let _ = fs::remove_file(root.join("state.bin.tmp"));
        let mut st = match fs::read(root.join("state.bin")) {
            // Never started anew over a state that does not open: the files would be lost.
            Ok(b) => {
                let st = parse(&key, &b)?;
                sweep(root, &st)?;
                st
            }
            Err(e) if e.kind() == ErrorKind::NotFound => State {
                engine: Engine::new(me, "octo"),
                blobs: BTreeMap::new(),
            },
            Err(e) => return Err(e.into()),
        };
        let at = |b: &Blob| root.join("blobs").join(&b.id);
        st.blobs.retain(|_, b| at(b).is_file());
        // The state is beside the content, so what is missing is really gone, not unplugged.
        let there: BTreeSet<String> = st.blobs.keys().cloned().collect();
        let scan = match there.is_empty() {
            true => Scan::Emptied,
            false => Scan::Found(there),
        };
        st.engine.start(&scan, now_ms());
        let mine: BTreeSet<String> = [me.to_string()].into();
        let mut journal = Journal::new();
        journal.note(st.engine.records());
        Ok(Self {
            root: root.into(),
            key,
            me: me.into(),
            state: Mutex::new(st),
            journal: Mutex::new(journal),
            net: RwLock::new(Net {
                members: mine.clone(),
                online: mine,
                storage: BTreeSet::new(),
                period_ms: 30 * super::engine::DAY_MS,
            }),
            arrived: Mutex::default(),
            changed: watch::Sender::new(0),
        })
    }

    /// Changes after every change of the records.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    pub fn set_net(&self, net: Net) {
        *self.net.write().unwrap_or_else(|e| e.into_inner()) = net;
    }

    pub fn net(&self) -> Net {
        self.net.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn save(&self, st: &State) -> Result<(), FilesError> {
        let plain =
            zeroize::Zeroizing::new(serde_json::to_vec(st).map_err(|_| FilesError::Serialize)?);
        let ct = encrypt(&self.key, &plain, STATE_AAD)?;
        let tmp = self.root.join("state.bin.tmp");
        let _ = fs::remove_file(&tmp);
        let mut f = crate::fsutil::create_new_private(&tmp)?;
        f.write_all(&ct)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, self.root.join("state.bin"))?;
        Ok(())
    }

    /// Runs `f` on a copy of the state. The copy counts only once it is saved; content the
    /// engine let go of is deleted after that.
    fn with<T>(
        &self,
        f: impl FnOnce(&mut State, &Net) -> Result<T, FilesError>,
    ) -> Result<T, FilesError> {
        let mut g = self.lock();
        let mut next = g.clone();
        let out = f(&mut next, &self.net())?;
        let mut gone = vec![];
        next.blobs.retain(|h, b| {
            let keep = next.engine.has(h);
            if !keep {
                gone.push(b.id.clone());
            }
            keep
        });
        self.save(&next)?;
        let changed = next.engine.rev() != g.engine.rev();
        *g = next;
        for id in gone {
            // one that is being read on Windows stays until the next start
            let _ = fs::remove_file(self.blob(&id));
        }
        if changed {
            self.journal().note(g.engine.records());
            drop(g);
            self.changed.send_modify(|n| *n += 1);
        }
        Ok(out)
    }

    fn read<T>(&self, f: impl FnOnce(&State, &Net) -> T) -> T {
        f(&self.lock(), &self.net())
    }

    fn journal(&self) -> MutexGuard<'_, Journal> {
        self.journal.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn arrivals(&self) -> MutexGuard<'_, HashMap<String, Blob>> {
        self.arrived.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ------------------------------------------------------------ content

    fn blob(&self, id: &str) -> PathBuf {
        self.root.join("blobs").join(id)
    }

    /// Encrypts `src` into a new blob; its hash comes with it.
    fn store(&self, src: &mut dyn Read) -> Result<(String, Blob), FilesError> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let tmp = self.blob(&format!("{id}.part"));
        let mut write = || -> Result<(String, u64), FilesError> {
            let mut f = crate::fsutil::create_new_private(&tmp)?;
            let w = std::io::BufWriter::with_capacity(256 * 1024, &mut f);
            let mut enc = Encryptor::new(&self.key, id.as_bytes(), w)?;
            let r = copy_hashed(src, &mut enc)?;
            enc.finish()?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, self.blob(&id))?;
            Ok(r)
        };
        match write() {
            Ok((hash, size)) => Ok((
                hash,
                Blob {
                    id,
                    size,
                    whole: false,
                },
            )),
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                Err(e)
            }
        }
    }

    /// Like `store`, of a source that is decrypted on the way: damage is told from a full disk.
    fn store_from(&self, src: &mut dyn Read) -> Result<(String, Blob), FilesError> {
        self.store(src).map_err(|e| match e {
            FilesError::Io(e) => stream_err(e),
            e => e,
        })
    }

    fn open_blob(&self, b: &Blob, at: u64) -> Result<BlobReader, FilesError> {
        let f = fs::File::open(self.blob(&b.id))?;
        if b.whole {
            let mut ct = vec![];
            std::io::BufReader::new(f).read_to_end(&mut ct)?;
            let mut r = std::io::Cursor::new(decrypt(&self.key, &ct, b.id.as_bytes())?);
            r.set_position(at);
            return Ok(Box::new(r));
        }
        let r = std::io::BufReader::with_capacity(128 * 1024, f);
        let mut r = Decryptor::new(&self.key, b.id.as_bytes(), r).map_err(stream_err)?;
        if at > 0 {
            r.skip_to(at).map_err(stream_err)?;
        }
        Ok(Box::new(r))
    }

    /// Size and plain content of `hash`.
    pub fn content(&self, hash: &str) -> Result<(u64, BlobReader), FilesError> {
        self.content_from(hash, &|_| 0)
    }

    /// As [`PrivateSpace::content`], from the byte `start` picks by the size.
    pub(super) fn content_from(
        &self,
        hash: &str,
        start: &dyn Fn(u64) -> u64,
    ) -> Result<(u64, BlobReader), FilesError> {
        let g = self.lock(); // held while it is opened, so that it is not deleted meanwhile
        let b = g.blobs.get(hash).ok_or(FilesError::NotFound)?;
        Ok((b.size, self.open_blob(b, start(b.size))?))
    }

    /// Private is in Octo's own folder, always there.
    pub fn available(&self) -> Result<bool, FilesError> {
        Ok(true)
    }

    /// Auto-sync of Private comes with step 6 of `docs/files.md`; the engine has it already.
    pub fn set_autosync(&self, on: bool) -> Result<(), FilesError> {
        self.with(|st, _| {
            st.engine.set_autosync(on);
            Ok(())
        })
    }

    /// The file at `path`, read from the byte `start` picks. While an update is on its way it
    /// is the version that is here.
    pub fn open_from(
        &self,
        path: &str,
        start: impl Fn(u64, &str) -> u64,
    ) -> Result<OpenFile, FilesError> {
        let path = normalize(path)?;
        let g = self.lock();
        let b = present(&g, &path)?;
        let start = start(b.size, &b.id).min(b.size);
        Ok(OpenFile {
            size: b.size,
            version: b.id.clone(),
            start,
            reader: self.open_blob(b, start)?,
        })
    }

    pub fn size(&self, path: &str) -> Result<u64, FilesError> {
        let path = normalize(path)?;
        present(&self.lock(), &path).map(|b| b.size)
    }

    // ------------------------------------------------------------ the list

    pub fn list(&self) -> Result<Vec<Line>, FilesError> {
        Ok(self.read(|st, net| {
            let l = st.engine.list(net).into_iter();
            let mut out: Vec<Line> = l
                .filter(|l| {
                    l.item.is_dir() || !l.holders.is_empty() || held(&st.engine, &l.item, net)
                })
                .map(|l| Line {
                    kind: kind(&l.item.hash),
                    size: l.item.size,
                    modified: l.item.modified,
                    shown: (!l.item.is_dir()).then(|| l.item.heads[0].clone()),
                    here: l.here,
                    local: None,
                    holders: l.holders,
                    path: l.item.path,
                })
                .collect();
            // a folder is here if something in it is, or nothing is in it
            let here: HashMap<String, bool> =
                out.iter()
                    .filter(|l| l.kind == FileKind::File)
                    .fold(HashMap::new(), |mut m, l| {
                        for d in above(&l.path) {
                            *m.entry(d.into()).or_default() |= l.here;
                        }
                        m
                    });
            for l in out.iter_mut().filter(|l| l.kind == FileKind::Dir) {
                l.here = here.get(&l.path).copied().unwrap_or(true);
            }
            with_folders(&mut out);
            out
        }))
    }

    /// The version of the file at `path` in the list.
    pub fn shown(&self, path: &str) -> Option<Ref> {
        self.read(|st, _| head(&st.engine, path))
    }

    pub fn deleted(&self) -> Vec<Old> {
        self.read(|st, net| deleted(&st.engine, net))
    }

    /// The current version of the file at `path`, then the earlier ones someone still has.
    pub fn versions(&self, path: &str) -> Result<Vec<Old>, FilesError> {
        self.read(|st, net| versions(&st.engine, path, net))
    }

    pub fn lost_with(&self, period_ms: u64) -> usize {
        self.read(|st, net| st.engine.lost_with(period_ms, net))
    }

    /// What would be lost with everything `node` has.
    pub fn only_on(&self, node: &str) -> OnlyOn {
        self.read(|st, net| st.engine.only_on(node, net))
    }

    /// Whether `node` has any content, as far as this device knows.
    pub fn has_any(&self, node: &str) -> bool {
        self.read(|st, _| {
            let h = st.engine.records().holdings.get(node);
            h.is_some_and(|h| !h.files.is_empty())
        })
    }

    /// Bytes `node` has of what a storage device must keep, and those in all.
    pub fn progress(&self, node: &str) -> (u64, u64) {
        self.read(|st, net| progress(&st.engine, node, net))
    }

    // ------------------------------------------------------------ what the user does

    pub fn set_device(&self, name: &str) -> Result<(), FilesError> {
        self.with(|st, _| {
            st.engine.set_device(name);
            Ok(())
        })
    }

    pub fn leave_network(&self) -> Result<(), FilesError> {
        self.with(|st, _| {
            st.engine.leave_network(now_ms());
            // entries that went are not told as changes
            *self.journal() = Journal::new();
            Ok(())
        })
    }

    /// Streams `src` into the file at `path`. `new`: only if nothing is there.
    pub fn write(&self, path: &str, src: &mut dyn Read, new: bool) -> Result<Line, FilesError> {
        let path = file_path(path)?;
        // before the content is taken
        self.read(|st, net| free_for(&st.engine, net, &path, new))?;
        let (hash, blob) = self.store(src)?;
        let id = blob.id.clone();
        let r = self.with(|st, net| {
            free_for(&st.engine, net, &path, new)?;
            let modified = crate::fsutil::now_ms();
            let c = Content {
                hash: hash.clone(),
                size: blob.size,
                modified,
            };
            let base = st.engine.present(&path);
            let r = st
                .engine
                .write(&path, &c, base.as_ref(), &new_id(), now_ms())?;
            st.blobs.entry(hash).or_insert(blob);
            Ok(Line {
                path: path.clone(),
                kind: FileKind::File,
                size: c.size,
                modified,
                shown: Some(r),
                here: true,
                local: None,
                holders: vec![self.me.clone()],
            })
        });
        self.drop_unused(&id);
        r
    }

    /// Deletes a new blob that the state did not take: refused, or the same content was here.
    fn drop_unused(&self, id: &str) {
        let g = self.lock();
        if !g.blobs.values().any(|b| b.id == id) {
            let _ = fs::remove_file(self.blob(id));
        }
    }

    pub fn mkdir(&self, path: &str) -> Result<(), FilesError> {
        let path = file_path(path)?;
        self.with(|st, _| {
            let list = items(st.engine.records());
            match list.iter().find(|x| x.path == path) {
                Some(x) if !x.is_dir() => Err(FilesError::Exists),
                Some(_) => Ok(()),
                None if list.iter().any(|x| below(&x.path, &path)) => Ok(()),
                None => Ok(st.engine.mkdir(&path, &new_id(), now_ms()).map(|_| ())?),
            }
        })
    }

    /// Renames or moves a file or a folder. `shown`: the version the user saw, for a file.
    pub fn rename(&self, from: &str, shown: Option<&Ref>, to: &str) -> Result<(), FilesError> {
        let (from, to) = (file_path(from)?, file_path(to)?);
        if to == from || below(&to, &from) {
            return Err(FilesError::Invalid);
        }
        self.with(|st, _| {
            let shown = current(&st.engine, &from, shown)?;
            st.engine.rename(&from, shown.as_ref(), &to, now_ms())?;
            keep_parent(&mut st.engine, &from);
            Ok(())
        })
    }

    /// Delete everywhere.
    pub fn delete(&self, path: &str, shown: Option<&Ref>) -> Result<(), FilesError> {
        let path = file_path(path)?;
        self.with(|st, _| {
            let shown = current(&st.engine, &path, shown)?;
            st.engine.delete(&path, shown.as_ref(), now_ms())?;
            keep_parent(&mut st.engine, &path);
            Ok(())
        })
    }

    /// Deletes a folder only if nothing is in it.
    pub fn delete_empty(&self, path: &str) -> Result<(), FilesError> {
        let path = file_path(path)?;
        let full = self.read(|st, _| {
            let l = items(st.engine.records());
            l.iter().any(|x| below(&x.path, &path))
        });
        match full {
            true => Err(FilesError::NotEmpty),
            false => self.delete(&path, None),
        }
    }

    /// Remove from this device: a file, or everything in a folder. The answers of the holders
    /// asked go to [`PrivateSpace::answered`].
    pub fn remove(&self, path: &str, shown: Option<&Ref>) -> Result<Removed, FilesError> {
        let path = normalize(path)?;
        self.with(|st, net| {
            current(&st.engine, &path, shown)?;
            let mut asks = vec![];
            for x in files_at(&st.engine, &path)? {
                let r = st.engine.remove(&x.path, &x.heads[0], net, now_ms())?;
                if let Removal::Ask(a) = r {
                    asks.push(a);
                }
            }
            // several questions, one state of the records
            let rev = st.engine.rev();
            asks.iter_mut().for_each(|a| a.rev = rev);
            Ok(match asks.is_empty() {
                true => Removed::Done,
                false => Removed::Ask(asks),
            })
        })
    }

    /// The holders' answers: content and `seq` of the question, and whether one confirmed.
    /// Returns how many copies stay.
    pub fn answered(&self, answers: &[(String, u64, bool)]) -> Result<usize, FilesError> {
        self.with(|st, net| {
            let mut stay = 0;
            for (hash, seq, yes) in answers {
                if !*yes {
                    st.engine.refused(hash, *seq, now_ms());
                    stay += 1;
                } else if !st.engine.confirmed(hash, *seq, net, now_ms()) {
                    stay += 1;
                }
            }
            Ok(stay)
        })
    }

    /// Get: the file, or everything in the folder, belongs on this device from now on.
    pub fn get(&self, path: &str, shown: Option<&Ref>) -> Result<Vec<Fetch>, FilesError> {
        let path = normalize(path)?;
        self.with(|st, net| {
            current(&st.engine, &path, shown)?;
            let files = files_at(&st.engine, &path)?;
            for x in &files {
                st.engine.get(&x.path, &x.heads[0], now_ms())?;
            }
            let hashes: HashSet<&str> = files.iter().map(|x| x.hash.as_str()).collect();
            let mut f = st.engine.fetches(net);
            f.retain(|f| hashes.contains(f.hash.as_str()));
            Ok(f)
        })
    }

    /// Undoes [`PrivateSpace::get`] of a file whose content did not come.
    pub fn unwant(&self, path: &str) -> Result<(), FilesError> {
        let path = normalize(path)?;
        self.with(|st, net| {
            // a version before is here and waits for this one
            if net.storage.contains(&self.me) || present(st, &path).is_ok() {
                return Ok(());
            }
            if let Some(x) = head(&st.engine, &path) {
                st.engine.remove(&path, &x, net, now_ms())?;
            }
            Ok(())
        })
    }

    /// Brings back a deleted file, or an earlier version of the file at `onto`; its content
    /// must be here.
    pub fn restore(&self, what: &[Ref], onto: Option<(&str, &Ref)>) -> Result<(), FilesError> {
        self.with(|st, _| {
            // folders first, outer ones before inner ones: else a file in one takes its name
            let mut what: Vec<&Ref> = what.iter().collect();
            what.sort_by_key(|r| {
                let v = st.engine.records().version(r);
                v.map(|v| (!v.is_dir(), v.path.len()))
            });
            for r in what {
                st.engine.restore(r, onto, now_ms())?;
            }
            Ok(())
        })
    }

    // ------------------------------------------------------------ other devices

    pub fn since(&self, s: &Since) -> Result<Changes, FilesError> {
        Ok(self.read(|st, _| self.journal().since(s, st.engine.records())))
    }

    /// The `seq` of every holding known here, for [`Since`].
    pub fn known(&self) -> BTreeMap<String, u64> {
        self.read(|st, _| {
            let h = st.engine.records().holdings.iter();
            h.map(|(n, h)| (n.clone(), h.seq)).collect()
        })
    }

    /// Takes what another device answered, if it `still` may write here: asked under the lock,
    /// so that nothing comes in after [`PrivateSpace::leave_network`].
    pub fn merge(&self, c: Changes, still: &dyn Fn() -> bool) -> Result<(), FilesError> {
        let mut g = self.lock();
        if !still() {
            return Err(FilesError::Invalid);
        }
        let r = c.onto(g.engine.records());
        if r.entries.is_empty() && r.holdings.is_empty() {
            return Ok(());
        }
        let mut next = g.clone();
        next.engine.merge(&r, now_ms());
        if next.engine.rev() == g.engine.rev() {
            return Ok(());
        }
        self.save(&next)?;
        *g = next;
        self.journal().note(g.engine.records());
        drop(g);
        self.changed.send_modify(|n| *n += 1);
        Ok(())
    }

    pub fn confirm(&self, ask: &Ask) -> Result<bool, FilesError> {
        self.with(|st, _| {
            let b = st.blobs.get(&ask.hash);
            let there = b.is_some_and(|b| self.blob(&b.id).is_file());
            Ok(st.engine.confirm(ask, there, now_ms()))
        })
    }

    /// Content to bring here now.
    pub fn fetches(&self) -> Vec<Fetch> {
        self.read(|st, net| st.engine.fetches(net))
    }

    pub fn holders(&self, hash: &str) -> Vec<String> {
        self.read(|st, net| holders(&st.engine, hash, net))
    }

    pub fn version(&self, r: &Ref) -> Option<(String, u64)> {
        self.read(|st, _| {
            let v = st.engine.records().version(r);
            v.map(|v| (v.hash.clone(), v.size))
        })
    }

    pub fn has(&self, hash: &str) -> bool {
        self.read(|st, _| st.engine.has(hash))
    }

    /// Streams fetched content in; it must hash to `hash`. [`PrivateSpace::stored`] then takes
    /// it.
    pub fn arrived(&self, hash: &str, src: &mut dyn Read) -> Result<(), FilesError> {
        if !crate::ids::is_hash(hash) {
            return Err(FilesError::Invalid);
        }
        let (got, blob) = self.store_from(src)?;
        if got != hash {
            let _ = fs::remove_file(self.blob(&blob.id));
            return Err(FilesError::HashMismatch);
        }
        if let Some(old) = self.arrivals().insert(hash.into(), blob) {
            let _ = fs::remove_file(self.blob(&old.id));
        }
        Ok(())
    }

    /// The content that arrived counts as here.
    pub fn stored(&self, hashes: &[String]) -> Result<(), FilesError> {
        let got: Vec<(String, Blob)> = {
            let mut a = self.arrivals();
            let l = hashes.iter();
            l.filter_map(|h| a.remove(h).map(|b| (h.clone(), b)))
                .collect()
        };
        if got.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = got.iter().map(|(_, b)| b.id.clone()).collect();
        let r = self.with(|st, net| {
            let hashes: Vec<String> = got.iter().map(|(h, _)| h.clone()).collect();
            for (h, b) in got {
                st.blobs.entry(h).or_insert(b);
            }
            st.engine.stored(&hashes, net, now_ms());
            Ok(())
        });
        ids.iter().for_each(|id| self.drop_unused(id));
        r
    }

    // ------------------------------------------------------------ sealed storage devices

    /// The records of this device and their revision, for a storage device that cannot read
    /// them.
    pub fn records(&self) -> (u64, Records) {
        self.read(|st, _| (st.engine.rev(), st.engine.records().clone()))
    }

    /// Takes what a storage device keeps: the records of `others` and what it has. Those of a
    /// device without access (which is named) only add files. False: this
    /// device may not write here any more (`still`, as in [`PrivateSpace::merge`]).
    pub fn merge_storage(
        &self,
        others: &[(Records, Option<String>)],
        s: &Storage,
        id_of: &dyn Fn(&str) -> String,
        still: &dyn Fn() -> bool,
    ) -> Result<bool, FilesError> {
        let mut g = self.lock();
        if !still() {
            return Ok(false);
        }
        let mut next = g.clone();
        for (r, _) in others.iter().filter(|x| x.1.is_none()) {
            next.engine.merge(r, now_ms());
        }
        for (r, node) in others {
            let Some(node) = node else { continue };
            let new = next.engine.records().only_new(node, r);
            next.engine.merge(&new, now_ms());
        }
        next.engine.merge_storage(s, id_of, now_ms());
        if next.engine.rev() != g.engine.rev() {
            self.save(&next)?;
            *g = next;
            self.journal().note(g.engine.records());
            drop(g);
            self.changed.send_modify(|n| *n += 1);
        }
        Ok(true)
    }

    /// The storage device has records of this device at `rev`, which is above or cannot be
    /// read: go on above.
    pub fn rev_above(&self, rev: u64) -> Result<(), FilesError> {
        self.with(|st, _| {
            st.engine.rev_above(rev);
            Ok(())
        })
    }

    /// Content the storage device lacks, and what it can purge, see [`Engine::to_store`] and
    /// [`Engine::purgeable`].
    pub fn storage_work(
        &self,
        s: &Storage,
        id_of: &dyn Fn(&str) -> String,
    ) -> (Vec<Fetch>, Vec<Purge>) {
        self.read(|st, net| {
            (
                st.engine.to_store(s, id_of, net),
                st.engine.purgeable(s, id_of, net),
            )
        })
    }

    // ------------------------------------------------------------ what was here before

    /// Whether a version, current or not, had this content (none: a folder) at `path`.
    pub(super) fn knows(&self, path: &str, hash: &str) -> bool {
        self.read(|st, _| {
            let mut all = st.engine.records().entries.values();
            all.any(|e| e.versions.iter().any(|v| v.path == path && v.hash == hash))
        })
    }

    pub(super) fn content_size(&self, hash: &str) -> Option<u64> {
        self.lock().blobs.get(hash).map(|b| b.size)
    }

    /// See [`Engine::listed`].
    pub(super) fn listed(&self, path: &str, hash: &str) -> Option<bool> {
        self.read(|st, _| st.engine.listed(path, hash))
    }

    /// See [`Engine::keep_here`].
    pub(super) fn keep_here(&self, hashes: &[String]) -> Result<(), FilesError> {
        self.with(|st, _| {
            st.engine.keep_here(hashes, now_ms());
            Ok(())
        })
    }

    pub fn seq(&self) -> u64 {
        self.read(|st, _| st.engine.seq())
    }

    /// Takes the encrypted file as it is, without a second copy where the disk can.
    pub(super) fn adopt_blob(&self, from: &Path, b: &Blob) -> Result<(), FilesError> {
        let to = self.blob(&b.id);
        match fs::hard_link(from, &to) {
            Ok(()) => return Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(e.into()),
            // left by a start that was cut off, or no hard links here
            Err(_) => {}
        }
        let part = self.blob(&format!("{}.part", b.id));
        fs::copy(from, &part)?;
        fs::OpenOptions::new().write(true).open(&part)?.sync_all()?;
        Ok(fs::rename(&part, &to)?)
    }

    pub(super) fn store_checked(&self, hash: &str, src: &mut dyn Read) -> Result<Blob, FilesError> {
        let (got, blob) = self.store_from(src)?;
        if got != hash {
            let _ = fs::remove_file(self.blob(&blob.id));
            return Err(FilesError::HashMismatch);
        }
        Ok(blob)
    }

    /// These files join the list, all in one write of the state.
    pub(super) fn take_over(
        &self,
        files: &[Found],
        blobs: BTreeMap<String, Blob>,
    ) -> Result<(), FilesError> {
        self.with(|st, net| {
            let hashes: Vec<String> = blobs.keys().cloned().collect();
            for (h, b) in blobs {
                st.blobs.entry(h).or_insert(b);
            }
            st.engine.found(files, now_ms())?;
            // also what is an earlier version by now
            st.engine.stored(&hashes, net, now_ms());
            Ok(())
        })
    }

    /// Reads the state back from the disk: it knows these paths with their content, has the
    /// content of `here`, and all content it has is there.
    pub(super) fn check_saved(
        &self,
        files: &[(String, String)],
        here: &[String],
    ) -> Result<(), FilesError> {
        let _g = self.lock();
        let st = parse(&self.key, &fs::read(self.root.join("state.bin"))?)?;
        let there = |b: &Blob| {
            // nonce and tag of a content in one piece
            let len = match b.whole {
                true => b.size + 24 + 16,
                false => crate::crypto::stream::encrypted_len(b.size),
            };
            fs::metadata(self.blob(&b.id)).is_ok_and(|m| m.len() == len)
        };
        let all = st.engine.records().entries.values();
        let known: HashSet<(&str, &str)> = all
            .flat_map(|e| e.versions.iter().map(|v| (&v.path[..], &v.hash[..])))
            .collect();
        let known = files.iter().all(|(p, h)| known.contains(&(&p[..], &h[..])));
        let has = |h: &String| st.engine.has(h) && st.blobs.contains_key(h);
        match known && here.iter().all(has) && st.blobs.values().all(there) {
            true => Ok(()),
            false => Err(FilesError::Corrupt),
        }
    }

    /// Regular work: lets go of what is over, and asks for what others keep as well.
    pub fn upkeep(&self) -> Result<Vec<Ask>, FilesError> {
        self.with(|st, net| {
            st.engine.purge(net, now_ms());
            Ok(st.engine.release(net, now_ms()))
        })
    }
}

fn file_path(path: &str) -> Result<String, FilesError> {
    match normalize(path)? {
        p if p.is_empty() => Err(FilesError::Invalid),
        p => Ok(p),
    }
}

/// The content of the file at `path` that is here.
fn present<'a>(st: &'a State, path: &str) -> Result<&'a Blob, FilesError> {
    let l = items(st.engine.records());
    if l.iter()
        .any(|x| below(&x.path, path) || (x.path == path && x.is_dir()))
    {
        return Err(FilesError::IsDir);
    }
    if !l.iter().any(|x| x.path == path) {
        return Err(FilesError::NotFound);
    }
    let r = st.engine.present(path).ok_or(FilesError::NotHere)?;
    let v = st.engine.records().version(&r).ok_or(FilesError::NotHere)?;
    st.blobs.get(&v.hash).ok_or(FilesError::NotHere)
}

fn files_at(e: &Engine, path: &str) -> Result<Vec<Item>, FilesError> {
    let mut l = items(e.records());
    l.retain(|x| !x.is_dir() && (x.path == path || below(&x.path, path)));
    match l.is_empty() {
        true => Err(FilesError::NotFound),
        false => Ok(l),
    }
}

fn free_for(e: &Engine, net: &Net, path: &str, new: bool) -> Result<(), FilesError> {
    let list = items(e.records());
    let on_the_way = |x: &Item| !x.is_dir() && above(path).any(|p| p == x.path);
    if list.iter().any(on_the_way) {
        return Err(FilesError::NotDir);
    }
    let at = list.iter().find(|x| x.path == path);
    if at.is_some_and(Item::is_dir) || list.iter().any(|x| below(&x.path, path)) {
        return Err(FilesError::IsDir);
    }
    match new && at.is_some_and(|x| held(e, x, net)) {
        true => Err(FilesError::Exists),
        false => Ok(()),
    }
}

/// `path` is no longer in its folder: an empty one stays in the list by itself.
fn keep_parent(e: &mut Engine, path: &str) {
    if let Some(p) = parent(path) {
        // taken if something is still in it
        let _ = e.mkdir(p, &new_id(), now_ms());
    }
}

fn parse(key: &Key, b: &[u8]) -> Result<State, FilesError> {
    let plain = zeroize::Zeroizing::new(decrypt(key, b, STATE_AAD)?);
    serde_json::from_slice(&plain).map_err(|_| FilesError::Corrupt)
}

/// Removes what interrupted writes left. Files with other names are not Octo's. Only with a
/// state that was read: without one nothing here is known to be a leftover.
fn sweep(root: &Path, st: &State) -> Result<(), FilesError> {
    let used: HashSet<&str> = st.blobs.values().map(|b| b.id.as_str()).collect();
    for e in fs::read_dir(root.join("blobs"))?.flatten() {
        let name = e.file_name();
        let Some(name) = name.to_str() else { continue };
        let part = name.strip_suffix(".part").is_some_and(is_blob_id);
        if part || (is_blob_id(name) && !used.contains(name)) {
            let _ = fs::remove_file(e.path());
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "private_space_tests.rs"]
mod tests;
