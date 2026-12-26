//! Private on a storage device that cannot read it (`docs/files.md`): content and records
//! sealed by devices with access, under keys derived from the master key. The storage device
//! sees sizes, counts and which device wrote records; ids of content are keyed, so it cannot
//! test a guess either.
//!
//! On its disk: `state.json` ([`Storage`], without the records themselves), `blobs/<id>` and
//! `records/<device>.<rev>`. Files are written before the state that mentions them and deleted
//! after the state that does not.
use super::FilesError;
use super::engine::{Changed, Purge, Records, Storage};
use crate::crypto::Key;
use crate::crypto::stream::{Decryptor, Encryptor};
use crate::recovery::MasterKey;
use blake2::{Blake2s256, Digest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use zeroize::Zeroizing;

/// Keys of what storage devices keep.
pub struct SealKeys {
    seal: Key,
    ids: Zeroizing<[u8; 32]>,
    /// Names the master key, so that content under another one is told apart.
    pub key_id: String,
}

/// Signs a message as this device; the proof says who it is.
pub type Sign<'a> = &'a dyn Fn(&[u8]) -> Vec<u8>;
/// Whether the device of the first argument signed the message (second) with this proof.
pub type Signed<'a> = &'a dyn Fn(&str, &[u8], &[u8]) -> bool;

/// What a device keeps of its records on a storage device. Everyone who ever had the master key
/// can seal; the proof says who wrote them.
#[derive(Serialize, Deserialize)]
struct Written {
    proof: Vec<u8>,
    records: String,
}

fn aad(what: &str, id: &str) -> Vec<u8> {
    format!("octo-private-{what}-v1:{id}").into_bytes()
}

impl SealKeys {
    pub fn from_master(m: &MasterKey) -> Self {
        Self {
            seal: Key::from_bytes(*m.derive(b"private-store-seal-v1")),
            ids: m.derive(b"private-store-id-v1"),
            key_id: m.id(),
        }
    }

    /// The id content is kept under: 64 lowercase hex digits.
    pub fn id_of(&self, hash: &str) -> String {
        let mut h = Blake2s256::new();
        h.update(b"octo-private-store-id-v1");
        h.update(&self.ids[..]);
        h.update(hash.as_bytes());
        h.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn seal<W: Write>(&self, id: &str, w: W) -> io::Result<Encryptor<W>> {
        Encryptor::new(&self.seal, &aad("content", id), w)
    }

    /// A read error of kind `InvalidData` means another key or id, or changed data.
    pub fn open<R: Read>(&self, id: &str, r: R) -> io::Result<Decryptor<R>> {
        Decryptor::new(&self.seal, &aad("content", id), r)
    }

    /// The records of `node`; bound to it and to `rev`, so that the storage device cannot pass
    /// off old ones as new.
    pub fn seal_records(
        &self,
        node: &str,
        rev: u64,
        r: &Records,
        sign: Sign<'_>,
    ) -> Result<Vec<u8>, FilesError> {
        let records = serde_json::to_string(r).map_err(|_| FilesError::Serialize)?;
        let proof = sign(&self.to_sign(node, rev, &records));
        let w = Written { proof, records };
        let plain = Zeroizing::new(serde_json::to_vec(&w).map_err(|_| FilesError::Serialize)?);
        let ad = aad("records", &format!("{node}:{rev}"));
        let mut e = Encryptor::new(&self.seal, &ad, vec![])?;
        e.write_all(&plain)?;
        Ok(e.finish()?)
    }

    fn to_sign(&self, node: &str, rev: u64, records: &str) -> Vec<u8> {
        let hash = Blake2s256::digest(records.as_bytes());
        let mut m = format!("private-records:{}:{node}:{rev}:", self.key_id).into_bytes();
        m.extend(hash);
        m
    }

    pub fn open_records(
        &self,
        node: &str,
        rev: u64,
        b: &[u8],
        signed: Signed<'_>,
    ) -> Result<Records, FilesError> {
        let ad = aad("records", &format!("{node}:{rev}"));
        let mut plain = Zeroizing::new(vec![]);
        Decryptor::new(&self.seal, &ad, b)
            .and_then(|mut d| d.read_to_end(&mut plain))
            .map_err(super::private::stream_err)?;
        let w: Written = serde_json::from_slice(&plain).map_err(|_| FilesError::Corrupt)?;
        if !signed(node, &self.to_sign(node, rev, &w.records), &w.proof) {
            return Err(FilesError::Corrupt);
        }
        serde_json::from_str(&w.records).map_err(|_| FilesError::Corrupt)
    }

    /// Copies sealed content from `r` to `w`; true if it is what `hash` says. Otherwise `w`
    /// never gets the last byte: whoever counts cannot take it for complete.
    pub fn copy_checked(
        &self,
        hash: &str,
        r: &mut dyn Read,
        w: &mut dyn Write,
    ) -> io::Result<bool> {
        struct Tee<'a>(&'a mut dyn Read, &'a mut dyn Write, Option<u8>);
        impl Read for Tee<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let n = self.0.read(buf)?;
                if let Some((last, rest)) = buf[..n].split_last() {
                    if let Some(b) = self.2.replace(*last) {
                        self.1.write_all(&[b])?;
                    }
                    self.1.write_all(rest)?;
                }
                Ok(n)
            }
        }
        let mut tee = Tee(r, w, None);
        let mut plain = self.open(&self.id_of(hash), &mut tee)?;
        let mut h = Blake2s256::new();
        let mut buf = Zeroizing::new(vec![0; 64 * 1024]);
        loop {
            match plain.read(&mut buf)? {
                0 => break,
                n => h.update(&buf[..n]),
            }
        }
        drop(plain);
        let rest = io::copy(&mut tee, &mut io::sink())?;
        let got: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
        let good = rest == 0 && got == hash;
        if let (true, Some(b)) = (good, tee.2) {
            tee.1.write_all(&[b])?;
        }
        Ok(good)
    }
}

/// What a storage device answers when asked what it has.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Kept {
    pub state: Storage,
    /// Names the store: another one after it was deleted.
    pub run: String,
}

pub struct SealedStore {
    root: PathBuf,
    me: String,
    state: Mutex<Option<Kept>>,
}

pub fn is_id(s: &str) -> bool {
    crate::ids::is_hash(s)
}

fn now_ms() -> u64 {
    super::space::now_ms()
}

impl SealedStore {
    /// `root` is made with the first thing stored.
    pub fn new(root: &Path, me: &str) -> Self {
        Self {
            root: root.into(),
            me: me.into(),
            state: Mutex::new(None),
        }
    }

    pub(super) fn blob(&self, id: &str) -> PathBuf {
        self.root.join("blobs").join(id)
    }

    fn records_at(&self, node: &str, rev: u64) -> PathBuf {
        self.root.join("records").join(format!("{node}.{rev}"))
    }

    fn lock(&self) -> Result<MutexGuard<'_, Option<Kept>>, FilesError> {
        let mut g = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = Some(self.load()?);
        }
        Ok(g)
    }

    fn load(&self) -> Result<Kept, FilesError> {
        let mut k = match fs::read(self.root.join("state.json")) {
            Ok(b) => serde_json::from_slice::<Kept>(&b).map_err(|e| {
                eprintln!("octo: sealed Private: {e}");
                FilesError::Corrupt
            })?,
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return Ok(Kept {
                    state: Storage::started(&self.me, now_ms()),
                    run: super::engine::new_id(),
                });
            }
            Err(e) => return Err(e.into()),
        };
        // devices send again what is gone
        let contents = k.state.contents().iter();
        let lost: Vec<String> = contents
            .filter(|id| !self.blob(id).is_file())
            .cloned()
            .collect();
        k.state.lost(&lost, now_ms());
        let records = k.state.records().iter();
        let lost: Vec<String> = records
            .filter(|(n, r)| !self.records_at(n, r.rev).is_file())
            .map(|(n, _)| n.clone())
            .collect();
        lost.iter().for_each(|n| k.state.lost_records(n));
        self.sweep(&k)?;
        Ok(k)
    }

    /// Removes what interrupted writes left, by a state that was read.
    fn sweep(&self, k: &Kept) -> Result<(), FilesError> {
        let list = |d: &str| match fs::read_dir(self.root.join(d)) {
            Ok(rd) => Ok(rd.flatten().collect::<Vec<_>>()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(e),
        };
        for e in list("blobs")? {
            let n = e.file_name().to_string_lossy().into_owned();
            if n.ends_with(".part") || (is_id(&n) && !k.state.contents().contains(&n)) {
                let _ = fs::remove_file(e.path());
            }
        }
        for e in list("records")? {
            let n = e.file_name().to_string_lossy().into_owned();
            let used = k.state.records().iter();
            if !used.into_iter().any(|(d, r)| n == format!("{d}.{}", r.rev)) {
                let _ = fs::remove_file(e.path());
            }
        }
        Ok(())
    }

    fn save(&self, k: &Kept) -> Result<(), FilesError> {
        let b = serde_json::to_vec(k).map_err(|_| FilesError::Serialize)?;
        self.put(&self.root.join("state.json"), &mut &b[..], b.len() as u64)
    }

    /// Changes the state if it can be saved.
    fn with<T, E: From<FilesError>>(
        &self,
        f: impl FnOnce(&mut Storage) -> Result<T, E>,
    ) -> Result<T, E> {
        let mut g = self.lock()?;
        let Some(k) = g.as_mut() else {
            return Err(FilesError::Corrupt.into());
        };
        let mut next = k.clone();
        let r = f(&mut next.state)?;
        self.save(&next)?;
        *k = next;
        Ok(r)
    }

    /// Writes exactly `size` bytes to a temp file and renames it into place.
    fn put(&self, at: &Path, src: &mut dyn Read, size: u64) -> Result<(), FilesError> {
        let dir = at.parent().ok_or(FilesError::Invalid)?;
        fs::create_dir_all(dir)?;
        let tmp = dir.join(format!("{}.part", uuid::Uuid::new_v4().simple()));
        let mut write = || -> Result<(), FilesError> {
            let mut f = crate::fsutil::create_new_private(&tmp)?;
            let n = io::copy(&mut src.take(size.saturating_add(1)), &mut f)?;
            if n != size {
                return Err(FilesError::HashMismatch);
            }
            f.sync_all()?;
            Ok(fs::rename(&tmp, at)?)
        };
        let r = write();
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        r
    }

    pub fn kept(&self) -> Result<Kept, FilesError> {
        self.lock()?.clone().ok_or(FilesError::Corrupt)
    }

    pub fn put_blob(&self, id: &str, src: &mut dyn Read, size: u64) -> Result<(), FilesError> {
        if !is_id(id) {
            return Err(FilesError::Invalid);
        }
        self.put(&self.blob(id), src, size)?;
        self.took(id)
    }

    fn took(&self, id: &str) -> Result<(), FilesError> {
        self.with(|s| {
            // purged by another device while it came
            if !self.blob(id).is_file() {
                return Err(FilesError::Busy);
            }
            s.stored(id, now_ms());
            Ok(())
        })?;
        let _ = fs::remove_file(self.aside(id));
        Ok(())
    }

    /// Seals content of this device and keeps it.
    pub fn seal_blob(
        &self,
        keys: &SealKeys,
        id: &str,
        src: &mut dyn Read,
    ) -> Result<(), FilesError> {
        let dir = self.root.join("blobs");
        fs::create_dir_all(&dir)?;
        let tmp = dir.join(format!("{}.part", uuid::Uuid::new_v4().simple()));
        let mut write = || -> Result<(), FilesError> {
            let mut e = keys.seal(id, crate::fsutil::create_new_private(&tmp)?)?;
            io::copy(src, &mut e).map_err(super::private::stream_err)?;
            e.finish()?.sync_all()?;
            Ok(fs::rename(&tmp, self.blob(id))?)
        };
        let r = write();
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        r?;
        self.took(id)
    }

    /// See [`Storage::take_turn`].
    pub(super) fn take_turn(&self, last: u64) -> Result<(), FilesError> {
        let mut g = self.lock()?;
        let k = g.as_mut().ok_or(FilesError::Corrupt)?;
        k.state.take_turn(last, now_ms());
        // an empty one leaves nothing on the disk: it starts by the clock anyway
        match k.state.contents().is_empty() && k.state.records().is_empty() {
            true => Ok(()),
            false => self.save(k),
        }
    }

    /// Tells one copy of content from a later one under the same id.
    pub fn stamp(&self, id: &str) -> Result<u64, FilesError> {
        use std::hash::{Hash, Hasher};
        let m = self.open_blob(id)?.1.metadata()?;
        let mut h = std::hash::DefaultHasher::new();
        (m.len(), m.modified()?).hash(&mut h);
        Ok(h.finish())
    }

    /// A device with access could not open the copy with this stamp: devices send it again.
    /// It is kept beside until then. False: another copy is here by now.
    pub fn damaged(&self, id: &str, stamp: u64) -> Result<bool, FilesError> {
        if self.stamp(id)? != stamp {
            return Ok(false);
        }
        fs::rename(self.blob(id), self.aside(id))?;
        // a new one that came right now is not listed here, and sent again
        self.lose(&[id.to_string()])?;
        Ok(true)
    }

    fn aside(&self, id: &str) -> PathBuf {
        self.root.join("blobs").join(format!("{id}.damaged"))
    }

    /// The state no longer counts on `ids`.
    pub(super) fn lose(&self, ids: &[String]) -> Result<(), FilesError> {
        self.with(|s| {
            s.lost(ids, now_ms());
            Ok(())
        })
    }

    pub fn open_blob(&self, id: &str) -> Result<(u64, fs::File), FilesError> {
        let g = self.lock()?;
        if !is_id(id) || !g.as_ref().is_some_and(|k| k.state.contents().contains(id)) {
            return Err(FilesError::NotFound);
        }
        let f = fs::File::open(self.blob(id)).map_err(|e| match e.kind() {
            ErrorKind::NotFound => FilesError::NotFound,
            _ => e.into(),
        })?;
        Ok((f.metadata()?.len(), f))
    }

    /// Takes the records of `node`, which alone may write them. A newer revision that is here
    /// is the answer.
    pub fn put_records(
        &self,
        node: &str,
        rev: u64,
        src: &mut dyn Read,
        size: u64,
    ) -> Result<Result<(), u64>, FilesError> {
        if !crate::ids::valid_node(node) {
            return Err(FilesError::Invalid);
        }
        let have = |k: &Option<Kept>| {
            let k = k.as_ref()?;
            k.state.records().get(node).map(|r| r.rev)
        };
        let old = have(&*self.lock()?);
        match old {
            Some(r) if r > rev => return Ok(Err(r)),
            Some(r) if r == rev => return Ok(Ok(())),
            _ => {}
        }
        self.put(&self.records_at(node, rev), src, size)?;
        let r = self.with(|s| Ok::<_, FilesError>(s.put_records(node, rev, vec![])))?;
        // the one that is not mentioned any more
        let gone = if r.is_ok() { old } else { Some(rev) };
        if let Some(x) = gone {
            let _ = fs::remove_file(self.records_at(node, x));
        }
        Ok(r)
    }

    /// The sealed records of `node` and their revision.
    pub fn records(&self, node: &str) -> Result<(u64, Vec<u8>), FilesError> {
        let mut g = self.lock()?;
        let k = g.as_mut().ok_or(FilesError::Corrupt)?;
        let rev = k.state.records().get(node).ok_or(FilesError::NotFound)?.rev;
        match fs::read(self.records_at(node, rev)) {
            Err(e) if e.kind() == ErrorKind::NotFound => {
                // as when it starts: its device sends them again
                let mut next = k.clone();
                next.state.lost_records(node);
                self.save(&next)?;
                *k = next;
                Err(FilesError::NotFound)
            }
            r => Ok((rev, r?)),
        }
    }

    pub fn confirm(&self, id: &str, node: &str, rev: u64) -> Result<bool, FilesError> {
        let on_disk = is_id(id) && self.blob(id).is_file();
        let g = self.lock()?;
        Ok(g.as_ref()
            .is_some_and(|k| k.state.confirm(id, node, rev, on_disk)))
    }

    /// None: the records changed since `seen`, read them again.
    pub fn purge(&self, what: &[Purge], seen: u64) -> Result<Option<()>, FilesError> {
        let mut g = self.lock()?;
        let k = g.as_mut().ok_or(FilesError::Corrupt)?;
        let mut next = k.clone();
        let Ok(gone) = next.state.purge(what, seen, now_ms()) else {
            return Ok(None);
        };
        self.save(&next)?;
        *k = next;
        // under the lock: the same content may be coming again
        for id in gone.iter().filter(|id| is_id(id)) {
            let _ = fs::remove_file(self.blob(id));
        }
        Ok(Some(()))
    }

    pub fn forget_records(&self, node: &str, seen: u64) -> Result<Option<()>, FilesError> {
        let rev = self.kept()?.state.records().get(node).map(|r| r.rev);
        let r = self.with(|s| match s.forget_records(node, seen) {
            Ok(()) => Ok(Some(())),
            Err(Changed) => Ok::<_, FilesError>(None),
        })?;
        if let (Some(()), Some(rev)) = (r, rev) {
            let _ = fs::remove_file(self.records_at(node, rev));
        }
        Ok(r)
    }

    /// Bytes it takes on the disk.
    pub fn used(&self) -> Result<u64, FilesError> {
        let k = self.kept()?;
        let blobs = k.state.contents().iter().map(|id| self.blob(id));
        let records = k.state.records().iter();
        let records = records.map(|(n, r)| self.records_at(n, r.rev));
        let len = |p: PathBuf| fs::metadata(p).map_or(0, |m| m.len());
        Ok(blobs.chain(records).map(len).sum())
    }

    pub fn free(&self) -> Result<u64, FilesError> {
        let there = self.root.ancestors().find(|d| d.is_dir());
        Ok(fs4::available_space(there.unwrap_or(&self.root))?)
    }

    /// Deletes everything stored; the user asked for it.
    pub fn clear(&self) -> Result<(), FilesError> {
        let mut g = self.lock()?;
        *g = None;
        match fs::remove_dir_all(&self.root) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    /// Revisions of the records here, by device.
    pub fn revisions(&self) -> Result<BTreeMap<String, u64>, FilesError> {
        let k = self.kept()?;
        let r = k.state.records().iter();
        Ok(r.map(|(n, r)| (n.clone(), r.rev)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(n: u8) -> SealKeys {
        SealKeys::from_master(&MasterKey::from_hex(&format!("{n:02x}").repeat(32)).unwrap())
    }

    fn sealed(k: &SealKeys, id: &str, text: &str) -> Vec<u8> {
        let mut e = k.seal(id, vec![]).unwrap();
        e.write_all(text.as_bytes()).unwrap();
        e.finish().unwrap()
    }

    fn put(s: &SealedStore, k: &SealKeys, text: &str) -> String {
        let id = k.id_of(&crate::files::private::content_hash(text.as_bytes()));
        let b = sealed(k, &id, text);
        s.put_blob(&id, &mut &b[..], b.len() as u64).unwrap();
        id
    }

    #[test]
    fn content_opens_only_with_its_key_and_id() {
        let (a, b) = (keys(1), keys(2));
        let x = sealed(&a, "x", "secret");
        let read = |k: &SealKeys, id: &str| {
            let mut out = String::new();
            let r = k
                .open(id, &x[..])
                .and_then(|mut d| d.read_to_string(&mut out));
            r.ok().map(|_| out)
        };
        assert_eq!(read(&a, "x").as_deref(), Some("secret"));
        assert_eq!(read(&a, "y"), None);
        assert_eq!(read(&b, "x"), None);
        assert_ne!(a.id_of("h"), b.id_of("h"));
        assert!(is_id(&a.id_of("h")));
    }

    #[test]
    fn old_records_do_not_pass_for_new_ones() {
        let k = keys(1);
        let sign = |m: &[u8]| [b"aaaa", m].concat();
        let signed = |n: &str, m: &[u8], p: &[u8]| p == [n.as_bytes(), m].concat();
        let b = k
            .seal_records("aaaa", 1, &Records::default(), &sign)
            .unwrap();
        assert!(k.open_records("aaaa", 1, &b, &signed).is_ok());
        assert!(k.open_records("aaaa", 2, &b, &signed).is_err());
        assert!(k.open_records("bbbb", 1, &b, &signed).is_err());
        // sealed with the key, but not by the device it names
        let b = k
            .seal_records("bbbb", 1, &Records::default(), &sign)
            .unwrap();
        assert!(k.open_records("bbbb", 1, &b, &signed).is_err());
    }

    #[test]
    fn only_the_right_content_is_passed_on() {
        let k = keys(7);
        let text = "x".repeat(200_000);
        let hash = |t: &str| -> String {
            let h = Blake2s256::digest(t.as_bytes());
            h.iter().map(|b| format!("{b:02x}")).collect()
        };
        let good = sealed(&k, &k.id_of(&hash(&text)), &text);
        let copy = |b: &[u8]| {
            let mut out = vec![];
            let ok = k.copy_checked(&hash(&text), &mut &b[..], &mut out);
            (ok.unwrap_or(false), out)
        };
        assert_eq!(copy(&good), (true, good.clone()));
        let mut bad = good.clone();
        bad[150_000] ^= 1;
        assert!(!copy(&bad).0);
        let mut bad = good.clone();
        *bad.last_mut().unwrap() ^= 1;
        let (ok, out) = copy(&bad);
        assert!(!ok && out.len() < good.len());
        assert!(!copy(&good[..good.len() - 1]).0);
        assert!(!copy(&[&good[..], b"more"].concat()).0);
        // sealed with the key under this id, but something else
        let other = sealed(&k, &k.id_of(&hash(&text)), "other");
        let (ok, out) = copy(&other);
        assert!(!ok && out.len() < other.len());
    }

    #[test]
    fn what_is_stored_survives_a_restart_and_leftovers_do_not() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("store");
        let s = SealedStore::new(&root, "cccc");
        let k = keys(1);
        let id = put(&s, &k, "one");
        s.put_records("aaaa", 5, &mut &b"r5"[..], 2)
            .unwrap()
            .unwrap();
        s.put_records("aaaa", 6, &mut &b"r6"[..], 2)
            .unwrap()
            .unwrap();
        assert_eq!(
            s.put_records("aaaa", 4, &mut &b"r4"[..], 2).unwrap(),
            Err(6)
        );
        fs::write(root.join("blobs/x.part"), "half").unwrap();
        fs::write(root.join("blobs").join("f".repeat(64)), "nobody knows").unwrap();
        let s = SealedStore::new(&root, "cccc");
        assert_eq!(s.kept().unwrap().state.contents().len(), 1);
        assert_eq!(s.records("aaaa").unwrap(), (6, b"r6".to_vec()));
        assert_eq!(fs::read_dir(root.join("blobs")).unwrap().count(), 1);
        assert_eq!(fs::read_dir(root.join("records")).unwrap().count(), 1);
        assert!(s.confirm(&id, "aaaa", 6).unwrap());
        assert!(!s.confirm(&id, "aaaa", 7).unwrap());
        assert!(!s.confirm(&id, "bbbb", 1).unwrap());
    }

    #[test]
    fn a_damaged_copy_is_kept_until_a_new_one_comes() {
        let tmp = tempfile::tempdir().unwrap();
        let s = SealedStore::new(tmp.path(), "cccc");
        let id = put(&s, &keys(1), "one");
        let old = s.stamp(&id).unwrap();
        assert!(s.damaged(&id, old).unwrap());
        assert!(matches!(s.open_blob(&id), Err(FilesError::NotFound)));
        let s = SealedStore::new(tmp.path(), "cccc");
        assert!(s.kept().unwrap().state.contents().is_empty());
        assert!(s.aside(&id).is_file());
        std::thread::sleep(std::time::Duration::from_millis(20));
        put(&s, &keys(1), "one");
        assert!(!s.aside(&id).exists());
        // a late report is about the copy before
        assert!(!s.damaged(&id, old).unwrap());
        assert!(s.open_blob(&id).is_ok());
    }

    #[test]
    fn lost_records_are_taken_again() {
        let tmp = tempfile::tempdir().unwrap();
        let s = SealedStore::new(tmp.path(), "cccc");
        let put = |s: &SealedStore| {
            s.put_records("aaaa", 5, &mut &b"r5"[..], 2)
                .unwrap()
                .unwrap()
        };
        put(&s);
        fs::remove_file(s.records_at("aaaa", 5)).unwrap();
        let s = SealedStore::new(tmp.path(), "cccc");
        assert!(s.kept().unwrap().state.records().is_empty());
        put(&s);
        assert_eq!(s.records("aaaa").unwrap(), (5, b"r5".to_vec()));
    }

    #[test]
    fn records_that_vanish_while_it_runs_are_taken_again() {
        let tmp = tempfile::tempdir().unwrap();
        let s = SealedStore::new(tmp.path(), "cccc");
        let put = || s.put_records("aaaa", 5, &mut &b"r5"[..], 2).unwrap();
        put().unwrap();
        let seen = s.kept().unwrap().state;
        fs::remove_file(s.records_at("aaaa", 5)).unwrap();
        assert!(matches!(s.records("aaaa"), Err(FilesError::NotFound)));
        let now = s.kept().unwrap().state;
        assert!(now.records().is_empty());
        assert!(now.rev() > seen.rev(), "the others look again");
        put().unwrap();
        assert_eq!(s.records("aaaa").unwrap(), (5, b"r5".to_vec()));
    }

    #[test]
    fn lost_content_is_not_claimed() {
        let tmp = tempfile::tempdir().unwrap();
        let s = SealedStore::new(tmp.path(), "cccc");
        let id = put(&s, &keys(1), "one");
        fs::remove_file(tmp.path().join("blobs").join(&id)).unwrap();
        s.put_records("aaaa", 1, &mut &b"r"[..], 1)
            .unwrap()
            .unwrap();
        assert!(!s.confirm(&id, "aaaa", 1).unwrap());
        let s = SealedStore::new(tmp.path(), "cccc");
        assert!(s.kept().unwrap().state.contents().is_empty());
        assert!(matches!(s.open_blob(&id), Err(FilesError::NotFound)));
    }

    #[test]
    fn a_purge_needs_the_records_as_they_are_now() {
        let tmp = tempfile::tempdir().unwrap();
        let s = SealedStore::new(tmp.path(), "cccc");
        let id = put(&s, &keys(1), "one");
        let seen = s.kept().unwrap().state.rev();
        s.put_records("aaaa", 1, &mut &b"r"[..], 1)
            .unwrap()
            .unwrap();
        let what = [Purge {
            id: id.clone(),
            up_to: 9,
        }];
        assert_eq!(s.purge(&what, seen).unwrap(), None);
        assert!(s.open_blob(&id).is_ok());
        let seen = s.kept().unwrap().state.rev();
        assert_eq!(s.purge(&what, seen).unwrap(), Some(()));
        assert!(s.open_blob(&id).is_err());
        assert_eq!(fs::read_dir(tmp.path().join("blobs")).unwrap().count(), 0);
    }

    #[test]
    fn cut_or_too_long_uploads_and_bad_names_leave_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let s = SealedStore::new(tmp.path(), "cccc");
        let id = "a".repeat(64);
        assert!(s.put_blob(&id, &mut &b"short"[..], 9).is_err());
        assert!(s.put_blob(&id, &mut &b"too long"[..], 3).is_err());
        assert!(s.put_blob("../../x", &mut &b"x"[..], 1).is_err());
        assert!(s.put_records("../x", 1, &mut &b"x"[..], 1).is_err());
        assert!(s.open_blob("../state.json").is_err());
        assert!(s.kept().unwrap().state.contents().is_empty());
        assert_eq!(fs::read_dir(tmp.path().join("blobs")).unwrap().count(), 0);
    }

    #[test]
    fn cleared_it_is_another_store() {
        let tmp = tempfile::tempdir().unwrap();
        let s = SealedStore::new(&tmp.path().join("s"), "cccc");
        put(&s, &keys(1), "one");
        let run = s.kept().unwrap().run;
        s.clear().unwrap();
        assert!(!tmp.path().join("s").exists());
        let k = s.kept().unwrap();
        assert!(k.run != run && k.state.contents().is_empty());
    }
}
