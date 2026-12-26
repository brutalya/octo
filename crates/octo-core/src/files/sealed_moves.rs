//! A storage device gets access to Private, or loses it: what it has moves between its sealed
//! store and its own Private, or the only copy of a file could be left where no device looks.
use super::FilesError;
use super::private_space::PrivateSpace;
use super::sealed::{SealKeys, SealedStore, Sign, Signed};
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
        sign: Sign<'_>,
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
        let b = keys.seal_records(&me, rev, &records, sign)?;
        // newer ones are from a time this device forgot: they are kept
        let _ = self.put_records(&me, rev, &mut &b[..], b.len() as u64)?;
        Ok(())
    }

    /// This device got access to Private: what it stored becomes its own copy. True once
    /// nothing is left here; what does not open with these keys stays. `access`: whether a
    /// device has access to Private.
    pub fn give_to(
        &self,
        keys: &SealKeys,
        sp: &PrivateSpace,
        reserve: u64,
        signed: Signed<'_>,
        access: &dyn Fn(&str) -> bool,
    ) -> Result<bool, FilesError> {
        let kept = self.kept()?.state;
        let mut all = true;
        let mut read = vec![];
        for (node, r) in kept.records() {
            let (rev, b) = self.records(node)?;
            match keys.open_records(node, rev, &b, signed) {
                Ok(records) if rev == r.rev => {
                    read.push((records, (!access(node)).then(|| node.clone())))
                }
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
        let mut full = None;
        let (mut got, mut moved) = (vec![], vec![]);
        for part in todo.chunks(BATCH) {
            for (hash, id) in part {
                if !sp.has(hash) {
                    let (size, f) = self.open_blob(id)?;
                    if self.ensure_space(size, reserve).is_err() {
                        // what moved so far is here twice
                        self.moved(sp, &mut got, &mut moved)?;
                    }
                    if let Err(e) = self.ensure_space(size, reserve) {
                        full = Some(e); // a smaller one may fit
                        continue;
                    }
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
            self.moved(sp, &mut got, &mut moved)?;
        }
        if let Some(e) = full {
            return Err(e);
        }
        if all {
            self.clear()?;
        }
        Ok(all)
    }

    /// This device lost access: `sp` forgets the others, and this store speaks for the device.
    pub fn leave(&self, sp: &PrivateSpace) -> Result<(), FilesError> {
        // before, in case of a crash
        self.take_turn(sp.seq())?;
        sp.leave_network()?;
        // and after: a question that was let in while there was access may be answered only now,
        // with a newer number, and the others would believe that answer for good
        // in memory it counts in any case
        if let Err(e) = self.take_turn(sp.seq()) {
            eprintln!("octo: sealed Private: {e}");
        }
        Ok(())
    }

    /// `got` arrived in the space, `moved` is not needed here any more. Without auto-sync the
    /// files would otherwise be on the disk and not in the list as here.
    fn moved(
        &self,
        sp: &PrivateSpace,
        got: &mut Vec<String>,
        moved: &mut Vec<String>,
    ) -> Result<(), FilesError> {
        if !got.is_empty() {
            sp.stored(got)?;
            sp.keep_here(got)?;
        }
        if !moved.is_empty() {
            self.drop_blobs(moved)?;
        }
        got.clear();
        moved.clear();
        Ok(())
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
    use crate::files::engine::{Net, Records};
    use crate::recovery::MasterKey;
    use std::io::Read;
    use std::path::Path;

    fn keys(n: &str) -> SealKeys {
        SealKeys::from_master(&MasterKey::from_hex(&n.repeat(32)).unwrap())
    }

    fn sign(node: &'static str) -> impl Fn(&[u8]) -> Vec<u8> {
        move |m| [node.as_bytes(), m].concat()
    }

    fn signed(node: &str, m: &[u8], proof: &[u8]) -> bool {
        proof == [node.as_bytes(), m].concat()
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
        let b = k
            .seal_records("aaaa", rev, &records, &sign("aaaa"))
            .unwrap();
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
        assert!(s.give_to(&k, &b, 0, &signed, &|_| true).unwrap());
        assert_eq!(text(&b, "notes/one.txt").as_deref(), Some("one"));
        assert_eq!(text(&b, "two.txt").as_deref(), Some("two"));
        assert_eq!(text(&b, "own.txt").as_deref(), Some("mine"));
        assert!(!tmp.path().join("store").exists());
        // its list says so to the others
        let l = b.list().unwrap();
        let on = |p: &str| l.iter().find(|x| x.path == p).unwrap().holders.clone();
        assert_eq!(on("two.txt"), ["aaaa", "bbbb"]);
        assert!(l.iter().all(|x| x.here), "{l:?}");
    }

    #[test]
    fn what_does_not_open_stays() {
        let tmp = tempfile::tempdir().unwrap();
        let (_, s) = filled(tmp.path(), &keys("07"));
        let b = space(tmp.path(), "bbbb");
        assert!(!s.give_to(&keys("08"), &b, 0, &signed, &|_| true).unwrap());
        assert_eq!(s.kept().unwrap().state.contents().len(), 2);
        assert!(b.list().unwrap().is_empty());
        assert!(s.give_to(&keys("07"), &b, 0, &signed, &|_| true).unwrap());
        assert_eq!(text(&b, "two.txt").as_deref(), Some("two"));
    }

    #[test]
    fn the_store_has_the_last_word_when_access_is_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let (a, b) = (space(tmp.path(), "aaaa"), space(tmp.path(), "bbbb"));
        b.write("f.txt", &mut &b"text"[..], false).unwrap();
        let s = SealedStore::new(&tmp.path().join("store"), "bbbb");
        // as in a running Octo: the store was looked at long before
        s.kept().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        s.leave(&b).unwrap();
        // the late answer
        let kept = s.kept().unwrap().state;
        let none = crate::files::engine::Storage::new("cccc");
        let take = |r: Vec<(Records, Option<String>)>, s: &crate::files::engine::Storage| {
            a.merge_storage(&r, s, &|h| h.into(), &|| true).unwrap();
        };
        take(vec![(b.records().1, None)], &none);
        assert!(a.has_any("bbbb"));
        take(vec![], &kept);
        assert!(!a.has_any("bbbb"));
    }

    #[test]
    fn a_damaged_one_does_not_hold_up_the_others() {
        let tmp = tempfile::tempdir().unwrap();
        let k = keys("07");
        let (a, s) = filled(tmp.path(), &k);
        let records = a.records().1;
        let id = k.id_of(records.by_hash().into_keys().next().unwrap());
        let mut b = std::fs::read(s.blob(&id)).unwrap();
        *b.last_mut().unwrap() ^= 1;
        std::fs::write(s.blob(&id), b).unwrap();
        let b = space(tmp.path(), "bbbb");
        assert!(!s.give_to(&k, &b, 0, &signed, &|_| true).unwrap());
        assert_eq!(
            b.list()
                .unwrap()
                .iter()
                .filter(|x| x.here && x.shown.is_some())
                .count(),
            1
        );
        assert_eq!(s.kept().unwrap().state.contents().len(), 1);
    }

    #[test]
    fn without_space_everything_stays_where_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let k = keys("07");
        let (_, s) = filled(tmp.path(), &k);
        let b = space(tmp.path(), "bbbb");
        let r = s.give_to(&k, &b, u64::MAX, &signed, &|_| true);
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
        s.take_from(&k, &b, 0, &sign("bbbb")).unwrap();
        s.take_from(&k, &b, 0, &sign("bbbb")).unwrap();
        b.leave_network().unwrap();
        assert_eq!(text(&b, "only.txt").as_deref(), Some("only here"));
        // another device with access reads it there
        let kept = s.kept().unwrap().state;
        let (rev, sealed) = s.records("bbbb").unwrap();
        let records = k.open_records("bbbb", rev, &sealed, &signed).unwrap();
        let a = space(tmp.path(), "aaaa");
        a.merge_storage(
            &[(records, Some("bbbb".into()))],
            &kept,
            &|h| k.id_of(h),
            &|| true,
        )
        .unwrap();
        let l = a.list().unwrap();
        assert_eq!((l[0].path.as_str(), l[0].here), ("only.txt", false));
        assert_eq!(l[0].holders, ["bbbb"]);
        for e in std::fs::read_dir(tmp.path().join("store/blobs")).unwrap() {
            let b = std::fs::read(e.unwrap().path()).unwrap();
            assert!(!String::from_utf8_lossy(&b).contains("only here"));
        }
    }

    #[test]
    fn records_of_a_device_without_access_only_add_files() {
        let tmp = tempfile::tempdir().unwrap();
        let a = space(tmp.path(), "aaaa");
        a.write("n.txt", &mut &b"one"[..], false).unwrap();
        a.write("m.txt", &mut &b"two"[..], false).unwrap();
        // what the other device had before its access was taken, and what it did since
        let b = space(tmp.path(), "bbbb");
        let none = crate::files::engine::Storage::new("cccc");
        let from_a = [(a.records().1, None)];
        b.merge_storage(&from_a, &none, &|h| h.into(), &|| true)
            .unwrap();
        let of = |p: &str| b.list().unwrap().into_iter().find(|x| x.path == p).unwrap();
        b.delete("n.txt", of("n.txt").shown.as_ref()).unwrap();
        b.write("m.txt", &mut &b"forged"[..], false).unwrap();
        b.write("new.txt", &mut &b"new"[..], false).unwrap();
        b.write("gone.txt", &mut &b"gone"[..], false).unwrap();
        b.delete("gone.txt", of("gone.txt").shown.as_ref()).unwrap();
        let mut state = crate::files::engine::Storage::new("bbbb");
        for h in b.records().1.by_hash().into_keys() {
            state.stored(h, 1);
        }
        let take = |r: Records| {
            a.merge_storage(&[(r, Some("bbbb".into()))], &state, &|h| h.into(), &|| true)
                .unwrap();
            let l = a.list().unwrap();
            l.into_iter().map(|x| x.path).collect::<Vec<_>>()
        };
        assert_eq!(take(b.records().1), ["m.txt", "n.txt", "new.txt"]);
        assert_eq!(text(&a, "m.txt").as_deref(), Some("two"));
        // a new file that says it was made from an existing one would replace that
        let mut r = b.records().1;
        let known = a.records().1.all_refs()[0].clone();
        let (_, mut e) = r.entries.pop_first().unwrap();
        e.deletions.clear();
        e.versions[0].parents = vec![known];
        r.entries = [(crate::files::engine::new_id(), e)].into();
        r.holdings.clear();
        assert_eq!(take(r).len(), 3);
    }

    /// The list of a device that knows nothing yet is no way around that.
    #[test]
    fn a_forged_edit_gets_nowhere_through_a_device_with_an_empty_list() {
        let tmp = tempfile::tempdir().unwrap();
        let a = space(tmp.path(), "aaaa");
        a.write("n.txt", &mut &b"real"[..], false).unwrap();
        let none = crate::files::engine::Storage::new("cccc");
        let merge = |to: &PrivateSpace, r: Records, by: Option<&str>| {
            to.merge_storage(&[(r, by.map(String::from))], &none, &|h| h.into(), &|| true)
                .unwrap();
        };
        let b = space(tmp.path(), "bbbb");
        merge(&b, a.records().1, None);
        b.write("n.txt", &mut &b"forged"[..], false).unwrap();
        b.write("own.txt", &mut &b"own"[..], false).unwrap();
        let mut forged = b.records().1;
        // also without what it was made from, or under the stamp of the real one
        let (id, e) = forged
            .entries
            .iter()
            .find(|(_, e)| e.versions.len() == 2)
            .unwrap();
        let (id, e) = (id.clone(), e.clone());
        for keep in [0..2, 1..2, 0..1] {
            let mut e = e.clone();
            e.versions = e.versions[keep].to_vec();
            e.versions[0].size += 1;
            forged.entries.insert(id.clone(), e);
            let n = space(&tmp.path().join(crate::files::engine::new_id()), "dddd");
            merge(&n, forged.clone(), Some("bbbb"));
            assert_eq!(n.records().1.entries.len(), 1, "only own.txt");
            merge(&a, n.records().1, None);
            assert_eq!(text(&a, "n.txt").as_deref(), Some("real"));
        }
        // the name of a file here is not for it either
        let c = space(tmp.path(), "eeee");
        for p in ["N.txt", "n.txt/below.txt", "free.txt"] {
            c.write(p, &mut p.as_bytes(), false).unwrap();
        }
        let before = a.records().1.entries.len();
        merge(&a, c.records().1, Some("eeee"));
        assert_eq!(a.records().1.entries.len(), before + 1);
    }
}
