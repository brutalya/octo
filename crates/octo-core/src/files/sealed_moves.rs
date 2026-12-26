//! A storage device gets access to Private, or loses it: what it has moves between its sealed
//! store and its own Private, or the only copy of a file could be left where no device looks.
use super::FilesError;
use super::private_space::PrivateSpace;
use super::sealed::{SealKeys, SealedStore};
use crate::crypto::stream::encrypted_len;
use std::io::ErrorKind;

/// Files moved before the list takes them.
const BATCH: usize = 64;

impl SealedStore {
    fn ensure_space(&self, size: u64, reserve: u64) -> Result<(), FilesError> {
        let (needed, free) = (size.saturating_add(reserve), self.free()?);
        match free < needed {
            true => Err(FilesError::NoSpace { needed, free }),
            false => Ok(()),
        }
    }

    /// This device keeps storing Private and loses access to it: seals what it has, so that the
    /// others find it here.
    pub fn take_from(
        &self,
        keys: &SealKeys,
        sp: &PrivateSpace,
        reserve: u64,
    ) -> Result<(), FilesError> {
        let (rev, records) = sp.records();
        let kept = self.kept()?.state;
        for hash in records.by_hash().into_keys() {
            let id = keys.id_of(hash);
            if !sp.has(hash) || kept.contents().contains(&id) {
                continue;
            }
            let (size, mut r) = sp.content(hash)?;
            self.ensure_space(encrypted_len(size), reserve)?;
            self.seal_blob(keys, &id, &mut r)?;
        }
        let me = kept.node().to_string();
        let b = keys.seal_records(&me, rev, &records)?;
        // newer ones are from a time this device forgot: they are kept
        let _ = self.put_records(&me, rev, &mut &b[..], b.len() as u64)?;
        Ok(())
    }

    /// This device got access to Private: what it stored becomes its own copy. True once
    /// nothing is left here; what does not open with these keys stays.
    pub fn give_to(
        &self,
        keys: &SealKeys,
        sp: &PrivateSpace,
        reserve: u64,
    ) -> Result<bool, FilesError> {
        let kept = self.kept()?.state;
        let mut all = true;
        let mut read = vec![];
        for (node, r) in kept.records() {
            let (rev, b) = self.records(node)?;
            match keys.open_records(node, rev, &b) {
                Ok(records) if rev == r.rev => read.push(records),
                _ => all = false,
            }
        }
        sp.merge_storage(&read, &kept, &|h| keys.id_of(h), &|| true)?;
        let (_, records) = sp.records();
        let mut todo: Vec<(String, String)> = records
            .by_hash()
            .into_keys()
            .map(|h| (h.into(), keys.id_of(h)))
            .collect();
        todo.retain(|(_, id)| kept.contents().contains(id));
        all &= todo.len() == kept.contents().len();
        for part in todo.chunks(BATCH) {
            let mut got = vec![];
            let mut moved = vec![];
            for (hash, id) in part {
                if !sp.has(hash) {
                    let (size, f) = self.open_blob(id)?;
                    self.ensure_space(size, reserve)?;
                    let opened = keys.open(id, f).map_err(super::private::stream_err);
                    match opened.and_then(|mut r| sp.arrived(hash, &mut r)) {
                        Ok(()) => got.push(hash.clone()),
                        Err(FilesError::Crypto(_) | FilesError::HashMismatch) => {
                            all = false;
                            continue;
                        }
                        Err(e) => return Err(e),
                    }
                }
                moved.push(id.clone());
            }
            sp.stored(&got)?;
            self.drop_blobs(&moved)?;
        }
        if all {
            self.clear()?;
        }
        Ok(all)
    }

    /// Removes content that has another place now.
    fn drop_blobs(&self, ids: &[String]) -> Result<(), FilesError> {
        self.lose(ids)?;
        for id in ids {
            match std::fs::remove_file(self.blob(id)) {
                Err(e) if e.kind() != ErrorKind::NotFound => return Err(e.into()),
                _ => {}
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Key;
    use crate::files::engine::Net;
    use crate::recovery::MasterKey;
    use std::io::Read;
    use std::path::Path;

    fn keys(n: &str) -> SealKeys {
        SealKeys::from_master(&MasterKey::from_hex(&n.repeat(32)).unwrap())
    }

    fn space(dir: &Path, me: &str) -> PrivateSpace {
        let sp = PrivateSpace::open(&dir.join(me), Key::from_bytes([1; 32]), me).unwrap();
        let ids = ["aaaa", "bbbb"].map(String::from);
        sp.set_net(Net {
            members: ids.clone().into(),
            online: ids.into(),
            ..sp.net()
        });
        sp
    }

    fn text(sp: &PrivateSpace, path: &str) -> Option<String> {
        let mut out = String::new();
        let mut r = sp.open_from(path, |_, _| 0).ok()?.reader;
        r.read_to_string(&mut out).ok().map(|_| out)
    }

    /// Device `aaaa` with files, of which `bbbb` has one version, sealed by `aaaa`.
    fn filled(dir: &Path, k: &SealKeys) -> (PrivateSpace, SealedStore) {
        let a = space(dir, "aaaa");
        a.write("notes/one.txt", &mut &b"one"[..], false).unwrap();
        a.write("two.txt", &mut &b"two"[..], false).unwrap();
        let s = SealedStore::new(&dir.join("store"), "bbbb");
        let (rev, records) = a.records();
        for h in records.by_hash().into_keys() {
            s.seal_blob(k, &k.id_of(h), &mut a.content(h).unwrap().1)
                .unwrap();
        }
        let b = k.seal_records("aaaa", rev, &records).unwrap();
        s.put_records("aaaa", rev, &mut &b[..], b.len() as u64)
            .unwrap()
            .unwrap();
        (a, s)
    }

    #[test]
    fn what_a_device_stored_becomes_its_own_with_access() {
        let tmp = tempfile::tempdir().unwrap();
        let k = keys("07");
        let (_, s) = filled(tmp.path(), &k);
        let b = space(tmp.path(), "bbbb");
        b.write("own.txt", &mut &b"mine"[..], false).unwrap();
        assert!(s.give_to(&k, &b, 0).unwrap());
        assert_eq!(text(&b, "notes/one.txt").as_deref(), Some("one"));
        assert_eq!(text(&b, "two.txt").as_deref(), Some("two"));
        assert_eq!(text(&b, "own.txt").as_deref(), Some("mine"));
        assert!(!tmp.path().join("store").exists());
        // its list says so to the others
        let l = b.list().unwrap();
        let on = |p: &str| l.iter().find(|x| x.path == p).unwrap().holders.clone();
        assert_eq!(on("two.txt"), ["aaaa", "bbbb"]);
    }

    #[test]
    fn what_does_not_open_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, s) = filled(tmp.path(), &keys("07"));
        let b = space(tmp.path(), "bbbb");
        assert!(!s.give_to(&keys("08"), &b, 0).unwrap());
        assert_eq!(s.kept().unwrap().state.contents().len(), 2);
        assert!(b.list().unwrap().is_empty());
        assert!(s.give_to(&keys("07"), &b, 0).unwrap());
        assert_eq!(text(&b, "two.txt").as_deref(), Some("two"));
    }

    #[test]
    fn without_space_everything_stays_where_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let k = keys("07");
        let (_, s) = filled(tmp.path(), &k);
        let b = space(tmp.path(), "bbbb");
        let r = s.give_to(&k, &b, u64::MAX);
        assert!(matches!(r, Err(FilesError::NoSpace { .. })));
        assert_eq!(s.kept().unwrap().state.contents().len(), 2);
    }

    #[test]
    fn a_device_that_loses_access_leaves_a_sealed_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let k = keys("07");
        let b = space(tmp.path(), "bbbb");
        b.write("only.txt", &mut &b"only here"[..], false).unwrap();
        let s = SealedStore::new(&tmp.path().join("store"), "bbbb");
        s.take_from(&k, &b, 0).unwrap();
        s.take_from(&k, &b, 0).unwrap();
        b.leave_network().unwrap();
        assert_eq!(text(&b, "only.txt").as_deref(), Some("only here"));
        // another device with access reads it there
        let kept = s.kept().unwrap().state;
        let (rev, sealed) = s.records("bbbb").unwrap();
        let records = k.open_records("bbbb", rev, &sealed).unwrap();
        let a = space(tmp.path(), "aaaa");
        a.merge_storage(&[records], &kept, &|h| k.id_of(h), &|| true)
            .unwrap();
        let l = a.list().unwrap();
        assert_eq!((l[0].path.as_str(), l[0].here), ("only.txt", false));
        assert_eq!(l[0].holders, ["bbbb"]);
        for e in std::fs::read_dir(tmp.path().join("store/blobs")).unwrap() {
            let b = std::fs::read(e.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&b).contains("only here"));
        }
    }
}
