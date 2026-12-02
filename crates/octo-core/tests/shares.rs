//! Share units (docs/private-folders.md): two or three devices simulated by stores that
//! exchange their unit logs and manifests the way the node does over the network.
use octo_core::crypto::Key;
use octo_core::files::private::{PrivateFiles, content_hash};
use octo_core::files::{FileKind, FilesError};
use octo_core::shares::{
    Broadcast, Fetch, Listed, MemberRec, Peers, RecState, ShareError, Shares, UnitKey, UnitKind,
    UnitLog, Ver, Version,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

struct Dev {
    id: String,
    private: Arc<PrivateFiles>,
    shares: Shares,
    _dir: tempfile::TempDir,
}

fn dev(id: &str) -> Dev {
    let dir = tempfile::tempdir().unwrap();
    let private = Arc::new(
        PrivateFiles::open(&dir.path().join("private"), Key::from_bytes([7; 32])).unwrap(),
    );
    let shares = Shares::open(
        &dir.path().join("private").join("shares"),
        Key::from_bytes([7; 32]),
        id,
        private.clone(),
    )
    .unwrap();
    Dev {
        id: id.into(),
        private,
        shares,
        _dir: dir,
    }
}

/// `me` sees every device in `full` as a full member, all online.
fn peers(me: &str, full: &[&str]) -> Peers {
    let full: HashSet<String> = full.iter().map(|s| s.to_string()).collect();
    Peers {
        me: me.into(),
        online: full.clone(),
        names: [("a", "alpha"), ("b", "beta"), ("c", "gamma")]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<HashMap<_, _>>(),
        full,
    }
}

fn p(d: &Dev) -> Peers {
    let all = ["a", "b", "c", "r", "x"];
    let others: Vec<&str> = all.into_iter().filter(|x| *x != d.id).collect();
    peers(&d.id, &others)
}

fn listed(d: &Dev, unit: &str) -> Vec<Listed> {
    d.shares.files(unit, &p(d)).unwrap()
}

fn find<'a>(l: &'a [Listed], path: &str) -> &'a Listed {
    l.iter()
        .find(|e| e.path == path)
        .unwrap_or_else(|| panic!("{path} not listed: {l:?}"))
}

/// `to` pulls `from`'s manifest for `unit` (what the node's pull does).
fn pull(to: &Dev, from: &Dev, unit: &str) {
    let m = from.shares.manifest_for(unit, &to.id, &p(from)).unwrap();
    to.shares.merge(unit, m, &from.id, &p(to)).unwrap();
}

/// Delivers a broadcast's log, notices and key to its recipients.
fn deliver(b: &octo_core::shares::Broadcast, from: &Dev, to: &[&Dev]) {
    for d in to {
        if b.to.contains(&d.id) {
            d.shares.apply_log(b.log.clone(), &from.id, &p(d)).unwrap();
        }
        for (n, log) in &b.notice {
            if *n == d.id {
                d.shares.apply_log(log.clone(), &from.id, &p(d)).unwrap();
            }
        }
        if let Some(k) = &b.key
            && b.key_to.contains(&d.id)
        {
            d.shares
                .apply_key(&b.log.unit.id, k.clone(), &from.id, &p(d))
                .unwrap();
        }
    }
}

/// Downloads `f` from `from` the way the node does (blob from a holder, verified on hold).
fn download(from: &Dev, to: &Dev, unit: &str, f: &Fetch) -> Vec<u8> {
    from.shares
        .blob_for(unit, &to.id, &f.hash, &p(from))
        .unwrap()
}

/// a shares folder `docs` (a.txt, sub/b.txt) and adds b; b has the index. Returns the unit id.
fn shared_with_b(a: &Dev, b: &Dev) -> String {
    a.private.write("docs/a.txt", b"one").unwrap();
    a.private.write("docs/sub/b.txt", b"two").unwrap();
    let u = a.shares.share_path("docs", &p(a)).unwrap();
    let bc = a.shares.add_member(&u.id, "b", &p(a)).unwrap();
    deliver(&bc, a, &[b]);
    pull(b, a, &u.id);
    u.id
}

fn get(a: &Dev, b: &Dev, unit: &str, path: &str) {
    let fid = find(&listed(b, unit), path).file_id.clone();
    let f = b
        .shares
        .fetch_plan(unit, &fid, None, &p(b))
        .unwrap()
        .unwrap();
    let data = download(a, b, unit, &f);
    assert!(b.shares.hold(unit, &f, Some(&data), true, &p(b)).unwrap());
}

#[test]
fn sharing_a_folder_in_place_moves_its_files_into_the_unit() {
    let a = dev("a");
    a.private.write("docs/a.txt", b"one").unwrap();
    a.private.write("docs/sub/b.txt", b"two").unwrap();
    a.private.write("other.txt", b"x").unwrap();
    let u = a.shares.share_path("docs", &p(&a)).unwrap();
    assert_eq!(u.kind, UnitKind::Folder);
    assert_eq!(u.name, "docs");
    assert_eq!(u.mount, "docs");
    assert_eq!(u.members, vec!["a".to_string()]);
    let left: Vec<String> = a
        .private
        .list()
        .unwrap()
        .into_iter()
        .map(|e| e.path)
        .collect();
    assert_eq!(left, vec!["other.txt"]);
    let l = listed(&a, &u.id);
    assert!(find(&l, "a.txt").here);
    assert_eq!(find(&l, "sub").kind, FileKind::Dir);
    let b = find(&l, "sub/b.txt");
    assert_eq!(a.shares.content(&u.id, &b.file_id).unwrap(), b"two");
    assert_eq!(a.shares.units(&p(&a)).len(), 1);
}

#[test]
fn sharing_a_single_file_makes_a_file_unit_shown_in_place() {
    let a = dev("a");
    a.private.write("notes/n.txt", b"n").unwrap();
    let u = a.shares.share_path("notes/n.txt", &p(&a)).unwrap();
    assert_eq!(u.kind, UnitKind::File);
    assert_eq!(u.mount, "notes");
    let l = listed(&a, &u.id);
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].path, "n.txt");
    // A file unit takes no other files and no folders.
    assert!(a.shares.upload(&u.id, "other.txt", b"o", &p(&a)).is_err());
    assert!(a.shares.mkdir(&u.id, "d", &p(&a)).is_err());
    a.shares.upload(&u.id, "n.txt", b"n2", &p(&a)).unwrap();
    assert_eq!(a.shares.content(&u.id, &l[0].file_id).unwrap(), b"n2");
}

#[test]
fn a_new_member_lists_without_holding_and_gets_files_verified() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let ub = b.shares.units(&p(&b));
    assert_eq!(ub.len(), 1);
    assert_eq!(ub[0].mount, "docs");
    assert_eq!(ub[0].members, vec!["a".to_string(), "b".to_string()]);
    let l = listed(&b, &unit);
    let e = find(&l, "a.txt");
    assert!(!e.here);
    assert_eq!(e.holders, vec!["a".to_string()]);
    assert!(e.online);
    // Nothing downloaded yet.
    assert!(b.shares.content(&unit, &e.file_id).is_err());
    let f = b
        .shares
        .fetch_plan(&unit, &e.file_id, None, &p(&b))
        .unwrap()
        .unwrap();
    assert_eq!(f.holders, vec!["a".to_string()]);
    assert_eq!(f.hash, content_hash(b"one"));
    // Wrong bytes are refused.
    let bad = b.shares.hold(&unit, &f, Some(b"evil"), true, &p(&b));
    assert!(matches!(
        bad,
        Err(ShareError::Files(FilesError::HashMismatch))
    ));
    get(&a, &b, &unit, "a.txt");
    assert_eq!(b.shares.content(&unit, &e.file_id).unwrap(), b"one");
    // a sees b as a holder once it pulls b's holdings.
    pull(&a, &b, &unit);
    let mut h = find(&listed(&a, &unit), "a.txt").holders.clone();
    h.sort();
    assert_eq!(h, vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn a_remote_edit_never_changes_the_local_copy_update_replaces_it() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    a.shares.upload(&unit, "a.txt", b"one v2", &p(&a)).unwrap();
    pull(&b, &a, &unit);
    assert_eq!(b.shares.content(&unit, &fid).unwrap(), b"one");
    let l = listed(&b, &unit);
    let o = find(&l, "a.txt").outdated.clone().expect("outdated");
    assert!(!o.renamed);
    assert_eq!(o.by, "a");
    // Autosync never replaces a held file.
    b.shares.set_local(&unit, Some(true), None, &p(&b)).unwrap();
    assert!(
        b.shares
            .autosync_plans(&unit, &p(&b))
            .unwrap()
            .iter()
            .all(|f| f.file_id != fid)
    );
    let f = b.shares.update_needs(&unit, &fid, &o.ver, &p(&b)).unwrap();
    assert!(!f.local);
    let data = download(&a, &b, &unit, &f);
    b.shares
        .update(&unit, &fid, &o.ver, Some(&data), &p(&b))
        .unwrap();
    assert_eq!(b.shares.content(&unit, &fid).unwrap(), b"one v2");
    assert!(find(&listed(&b, &unit), "a.txt").outdated.is_none());
}

#[test]
fn keep_mine_dismisses_that_version_until_a_later_one() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    a.shares.upload(&unit, "a.txt", b"v2", &p(&a)).unwrap();
    pull(&b, &a, &unit);
    let o = find(&listed(&b, &unit), "a.txt").outdated.clone().unwrap();
    b.shares.keep(&unit, &fid, &o.ver).unwrap();
    assert!(find(&listed(&b, &unit), "a.txt").outdated.is_none());
    assert_eq!(b.shares.content(&unit, &fid).unwrap(), b"one");
    a.shares.upload(&unit, "a.txt", b"v3", &p(&a)).unwrap();
    pull(&b, &a, &unit);
    let o3 = find(&listed(&b, &unit), "a.txt").outdated.clone().unwrap();
    assert!(o3.ver > o.ver);
}

#[test]
fn save_as_copy_adds_a_new_entry_named_after_the_device() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    a.shares.upload(&unit, "a.txt", b"theirs", &p(&a)).unwrap();
    pull(&b, &a, &unit);
    let o = find(&listed(&b, &unit), "a.txt").outdated.clone().unwrap();
    let f = b.shares.update_needs(&unit, &fid, &o.ver, &p(&b)).unwrap();
    let data = download(&a, &b, &unit, &f);
    b.shares
        .save_copy(&unit, &fid, &o.ver, Some(&data), &p(&b))
        .unwrap();
    let l = listed(&b, &unit);
    let copy = find(&l, "a (alpha).txt");
    assert!(copy.here);
    assert_eq!(b.shares.content(&unit, &copy.file_id).unwrap(), b"theirs");
    // The local file is untouched and still outdated.
    assert_eq!(b.shares.content(&unit, &fid).unwrap(), b"one");
}

#[test]
fn save_as_copy_in_a_file_unit_is_an_unshared_private_file() {
    let (a, b) = (dev("a"), dev("b"));
    a.private.write("n.txt", b"mine").unwrap();
    let u = a.shares.share_path("n.txt", &p(&a)).unwrap();
    let bc = a.shares.add_member(&u.id, "b", &p(&a)).unwrap();
    deliver(&bc, &a, &[&b]);
    pull(&b, &a, &u.id);
    get(&a, &b, &u.id, "n.txt");
    let fid = listed(&b, &u.id)[0].file_id.clone();
    a.shares.upload(&u.id, "n.txt", b"new", &p(&a)).unwrap();
    pull(&b, &a, &u.id);
    let o = listed(&b, &u.id)[0].outdated.clone().unwrap();
    let f = b.shares.update_needs(&u.id, &fid, &o.ver, &p(&b)).unwrap();
    let data = download(&a, &b, &u.id, &f);
    b.shares
        .save_copy(&u.id, &fid, &o.ver, Some(&data), &p(&b))
        .unwrap();
    assert_eq!(b.private.read("n (alpha).txt").unwrap(), b"new");
    assert_eq!(listed(&b, &u.id).len(), 1);
}

#[test]
fn a_remote_rename_is_pending_until_applied() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    let fid = find(&listed(&a, &unit), "a.txt").file_id.clone();
    a.shares.rename(&unit, &fid, "renamed.txt", &p(&a)).unwrap();
    pull(&b, &a, &unit);
    let l = listed(&b, &unit);
    let e = find(&l, "a.txt");
    let o = e.outdated.clone().unwrap();
    assert!(o.renamed);
    assert_eq!(o.path, "renamed.txt");
    // A rename needs no download.
    let f = b.shares.update_needs(&unit, &fid, &o.ver, &p(&b)).unwrap();
    assert!(f.local);
    b.shares.update(&unit, &fid, &o.ver, None, &p(&b)).unwrap();
    let l = listed(&b, &unit);
    assert!(find(&l, "renamed.txt").outdated.is_none());
    assert_eq!(b.shares.content(&unit, &fid).unwrap(), b"one");
}

#[test]
fn local_delete_follows_the_listing_rule_and_skips_autosync() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    pull(&a, &b, &unit);
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    b.shares.delete_local(&unit, &fid, &p(&b)).unwrap();
    // Still listed: a holds it.
    let l = listed(&b, &unit);
    assert!(!find(&l, "a.txt").here);
    b.shares.set_local(&unit, Some(true), None, &p(&b)).unwrap();
    let plans = b.shares.autosync_plans(&unit, &p(&b)).unwrap();
    assert!(plans.iter().all(|f| f.file_id != fid), "skip set");
    assert!(plans.iter().any(|f| f.hash == content_hash(b"two")));
    // a deletes too: nobody holds it, it is gone everywhere.
    a.shares.delete_local(&unit, &fid, &p(&a)).unwrap();
    pull(&b, &a, &unit);
    pull(&a, &b, &unit);
    assert!(listed(&a, &unit).iter().all(|e| e.path != "a.txt"));
    assert!(listed(&b, &unit).iter().all(|e| e.path != "a.txt"));
}

#[test]
fn an_explicit_get_clears_the_skip_set() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    b.shares.delete_local(&unit, &fid, &p(&b)).unwrap();
    get(&a, &b, &unit, "a.txt");
    b.shares.delete_local(&unit, "nope", &p(&b)).unwrap_err();
    b.shares.set_local(&unit, Some(true), None, &p(&b)).unwrap();
    // held again: nothing to autosync for it, and it is no longer skipped
    assert!(find(&listed(&b, &unit), "a.txt").here);
}

#[test]
fn autosync_only_brings_files_not_held() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    assert!(
        b.shares.autosync_plans(&unit, &p(&b)).unwrap().is_empty(),
        "off by default"
    );
    b.shares.set_local(&unit, Some(true), None, &p(&b)).unwrap();
    let plans = b.shares.autosync_plans(&unit, &p(&b)).unwrap();
    let files: Vec<&Fetch> = plans.iter().filter(|f| !f.hash.is_empty()).collect();
    assert_eq!(files.len(), 2);
    for f in plans {
        let data = if f.hash.is_empty() {
            None
        } else {
            Some(download(&a, &b, &unit, &f))
        };
        b.shares
            .hold(&unit, &f, data.as_deref(), false, &p(&b))
            .unwrap();
    }
    assert!(b.shares.autosync_plans(&unit, &p(&b)).unwrap().is_empty());
}

#[test]
fn leaving_keeps_held_files_as_private_files_and_the_others_rotate() {
    let (a, b, c) = (dev("a"), dev("b"), dev("c"));
    let unit = shared_with_b(&a, &b);
    let bc = a.shares.add_member(&unit, "c", &p(&a)).unwrap();
    deliver(&bc, &a, &[&b, &c]);
    pull(&c, &a, &unit);
    get(&a, &b, &unit, "a.txt");
    let epoch = a.shares.key_epoch(&unit).unwrap();
    let bc = b.shares.leave(&unit, &p(&b)).unwrap();
    assert!(b.shares.units(&p(&b)).is_empty());
    assert_eq!(b.private.read("docs/a.txt").unwrap(), b"one");
    assert!(
        b.private.read("docs/sub/b.txt").is_err(),
        "not held, not kept"
    );
    // a (smallest id) rotates when it applies the leave; c does not.
    let out_a = a.shares.apply_log(bc.log.clone(), "b", &p(&a)).unwrap();
    let out_c = c.shares.apply_log(bc.log.clone(), "b", &p(&c)).unwrap();
    let rot = out_a.broadcast.expect("a rotates");
    assert!(out_c.broadcast.is_none());
    assert_eq!(rot.key_to, vec!["c".to_string()]);
    deliver(&rot, &a, &[&c]);
    assert_eq!(c.shares.key_epoch(&unit), Some(epoch + 1));
    assert_eq!(a.shares.units(&p(&a))[0].members, vec!["a", "c"]);
    // b's holdings no longer count.
    assert_eq!(
        find(&listed(&a, &unit), "a.txt").holders,
        vec!["a".to_string()]
    );
}

#[test]
fn removal_reaches_the_removed_device_which_keeps_its_files() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "sub/b.txt");
    let epoch = a.shares.key_epoch(&unit).unwrap();
    let bc = a.shares.remove_member(&unit, "b", &p(&a)).unwrap();
    assert_eq!(a.shares.key_epoch(&unit), Some(epoch + 1));
    assert!(
        !bc.to.contains(&"b".to_string()),
        "the removed device gets a notice only"
    );
    assert!(bc.notice.iter().any(|(n, _)| n == "b"));
    assert!(!bc.key_to.contains(&"b".to_string()));
    let out = b
        .shares
        .apply_log(notice_for(&bc, "b"), "a", &p(&b))
        .unwrap();
    assert!(out.departed);
    assert!(b.shares.units(&p(&b)).is_empty());
    assert_eq!(b.private.read("docs/sub/b.txt").unwrap(), b"two");
    // The removed device can no longer get anything.
    assert!(a.shares.manifest_for(&unit, "b", &p(&a)).is_err());
}

#[test]
fn only_full_members_count_and_a_lost_trust_is_written_by_the_smallest_member() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    pull(&a, &b, &unit);
    // b downgraded: a's view has b public.
    let pa = peers("a", &["c"]);
    let us = a.shares.units(&pa);
    assert_eq!(us[0].members, vec!["a".to_string()]);
    assert_eq!(
        find(&a.shares.files(&unit, &pa).unwrap(), "a.txt").holders,
        vec!["a".to_string()]
    );
    assert!(a.shares.manifest_for(&unit, "b", &pa).is_err());
    let out = a.shares.trust_lost("b", &pa).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].notice.iter().any(|(n, _)| n == "b"));
    let d = b
        .shares
        .apply_log(notice_for(&out[0], "b"), "a", &p(&b))
        .unwrap();
    assert!(d.departed);
    assert_eq!(b.private.read("docs/a.txt").unwrap(), b"one");
    // Upgrading again adds it to nothing.
    assert_eq!(a.shares.units(&p(&a))[0].members, vec!["a".to_string()]);
}

#[test]
fn nobody_can_add_itself_and_strangers_are_ignored() {
    let (a, b, c) = (dev("a"), dev("b"), dev("c"));
    let unit = shared_with_b(&a, &b);
    let mut log = a.shares.log(&unit).unwrap();
    // c forges a record adding itself.
    log.members.push(octo_core::shares::MemberRec {
        unit: unit.clone(),
        node_id: "c".into(),
        state: octo_core::shares::RecState::Member,
        ts: u64::MAX / 2,
        by: "c".into(),
    });
    a.shares.apply_log(log.clone(), "b", &p(&a)).unwrap();
    assert_eq!(a.shares.units(&p(&a))[0].members, vec!["a", "b"]);
    // A log from a device that is not full here changes nothing.
    let out = c.shares.apply_log(log, "a", &peers("c", &[])).unwrap();
    assert!(!out.joined);
    assert!(c.shares.units(&p(&c)).is_empty());
    // Only full devices can be added.
    assert!(
        a.shares
            .add_member(&unit, "c", &peers("a", &["b"]))
            .is_err()
    );
}

#[test]
fn sealed_data_opens_only_with_the_current_unit_key() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let sealed = a.shares.seal(&unit, "manifest", b"hello").unwrap();
    assert_eq!(
        b.shares.unseal(&unit, "manifest", &sealed).unwrap(),
        b"hello"
    );
    assert!(b.shares.unseal(&unit, "other", &sealed).is_err());
    let bc = a.shares.remove_member(&unit, "b", &p(&a)).unwrap();
    let sealed = a.shares.seal(&unit, "manifest", b"after").unwrap();
    assert!(b.shares.unseal(&unit, "manifest", &sealed).is_err());
    drop(bc);
}

#[test]
fn an_older_or_equal_key_is_not_adopted() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let k = a.shares.key(&unit).unwrap();
    assert!(
        !b.shares
            .apply_key(&unit, k.clone(), "a", &p(&b))
            .unwrap()
            .adopted
    );
}

#[test]
fn the_store_survives_a_restart_and_keeps_nothing_readable_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("private");
    let unit;
    {
        let private = Arc::new(PrivateFiles::open(&root, Key::from_bytes([7; 32])).unwrap());
        private
            .write("secret-folder/secret-name.txt", b"TOP-SECRET")
            .unwrap();
        let s = Shares::open(&root.join("shares"), Key::from_bytes([7; 32]), "a", private).unwrap();
        unit = s.share_path("secret-folder", &peers("a", &[])).unwrap().id;
    }
    let private = Arc::new(PrivateFiles::open(&root, Key::from_bytes([7; 32])).unwrap());
    let s = Shares::open(&root.join("shares"), Key::from_bytes([7; 32]), "a", private).unwrap();
    let l = s.files(&unit, &peers("a", &[])).unwrap();
    assert_eq!(l[0].path, "secret-name.txt");
    assert_eq!(s.content(&unit, &l[0].file_id).unwrap(), b"TOP-SECRET");
    fn walk(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(p).unwrap() {
            let p = e.unwrap().path();
            out.push(p.clone());
            if p.is_dir() {
                walk(&p, out);
            }
        }
    }
    let mut all = vec![];
    walk(dir.path(), &mut all);
    for f in all {
        let name = f.to_string_lossy();
        assert!(!name.contains("secret"), "{name}");
        if f.is_file() {
            let bytes = std::fs::read(&f).unwrap();
            assert!(!bytes.windows(10).any(|w| w == b"TOP-SECRET"), "{name}");
            assert!(!bytes.windows(11).any(|w| w == b"secret-name"), "{name}");
        }
    }
}

#[test]
fn versions_record_their_parent() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    let first: Ver = b.shares.details(&unit, &fid, &p(&b)).unwrap().here.unwrap();
    // b edits its (current) copy; a edits its own: two versions from the same parent.
    b.shares.upload(&unit, "a.txt", b"b edit", &p(&b)).unwrap();
    a.shares.upload(&unit, "a.txt", b"a edit", &p(&a)).unwrap();
    pull(&a, &b, &unit);
    let d = a.shares.details(&unit, &fid, &p(&a)).unwrap();
    assert_eq!(d.versions.len(), 3);
    assert_eq!(
        d.versions
            .iter()
            .filter(|v| v.parent.as_ref() == Some(&first))
            .count(),
        2
    );
}

// ---------------------------------------------------------------- security review fixes

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn rec(unit: &str, node: &str, state: RecState, ts: u64, by: &str) -> MemberRec {
    MemberRec {
        unit: unit.into(),
        node_id: node.into(),
        state,
        ts,
        by: by.into(),
    }
}

/// The redacted log a removed or departed device gets: no name, only its own record.
fn notice_for(b: &Broadcast, node: &str) -> UnitLog {
    let log = b
        .notice
        .iter()
        .find(|(n, _)| n == node)
        .expect("notice")
        .1
        .clone();
    assert_eq!(log.unit.name, "");
    assert!(
        log.members.iter().all(|r| r.node_id == node),
        "{:?}",
        log.members
    );
    log
}

/// a shares `docs` with every device in `others` (each has the log, the key and the index).
fn shared_with(a: &Dev, others: &[&Dev]) -> String {
    a.private.write("docs/a.txt", b"one").unwrap();
    a.private.write("docs/sub/b.txt", b"two").unwrap();
    let u = a.shares.share_path("docs", &p(a)).unwrap();
    for d in others {
        let bc = a.shares.add_member(&u.id, &d.id, &p(a)).unwrap();
        deliver(&bc, a, others);
    }
    for d in others {
        pull(d, a, &u.id);
    }
    u.id
}

fn members(d: &Dev, unit: &str) -> Vec<String> {
    d.shares
        .units(&p(d))
        .into_iter()
        .find(|u| u.id == unit)
        .map(|u| u.members)
        .unwrap_or_default()
}

/// Finding 1: a record is taken only from its author, while the author is a member, and not
/// from the far future (which would make it unbeatable).
#[test]
fn forged_relayed_or_far_future_records_are_refused() {
    let (a, b, c, x) = (dev("a"), dev("b"), dev("c"), dev("x"));
    let unit = shared_with(&a, &[&b, &c, &x]);
    // b relays a removal of c that a never made
    let mut log = b.shares.log(&unit).unwrap();
    log.members
        .push(rec(&unit, "c", RecState::Removed, now() + 1, "a"));
    c.shares.apply_log(log.clone(), "b", &p(&c)).unwrap();
    x.shares.apply_log(log, "b", &p(&x)).unwrap();
    assert_eq!(c.shares.units(&p(&c)).len(), 1);
    assert_eq!(members(&x, &unit), vec!["a", "b", "c", "x"]);
    // b pins c as a member at the end of time, on x: a's removal must still win there
    let mut log = b.shares.log(&unit).unwrap();
    log.members
        .push(rec(&unit, "c", RecState::Member, u64::MAX, "b"));
    x.shares.apply_log(log, "b", &p(&x)).unwrap();
    let bc = a.shares.remove_member(&unit, "c", &p(&a)).unwrap();
    deliver(&bc, &a, &[&x]);
    assert_eq!(members(&x, &unit), vec!["a", "b", "x"]);
    // a device that is not a member of the unit writes nothing
    let mut log = a.shares.log(&unit).unwrap();
    log.members
        .push(rec(&unit, "b", RecState::Removed, now() + 1, "r"));
    x.shares.apply_log(log, "r", &p(&x)).unwrap();
    assert_eq!(members(&x, &unit), vec!["a", "b", "x"]);
}

/// Finding 2: a removes r while b removes x. Whatever order the messages take, the key both
/// end with was minted after both removals and never reached r or x.
#[test]
fn concurrent_removals_end_with_a_key_only_the_remaining_members_got() {
    let (a, b, r, x) = (dev("a"), dev("b"), dev("r"), dev("x"));
    let unit = shared_with(&a, &[&b, &r, &x]);
    let all = [&a, &b, &r, &x];
    let ka = a.shares.remove_member(&unit, "r", &p(&a)).unwrap();
    let kb = b.shares.remove_member(&unit, "x", &p(&b)).unwrap();
    let mut queue =
        std::collections::VecDeque::from([(ka, "a".to_string()), (kb, "b".to_string())]);
    let mut got: Vec<(String, UnitKey)> = vec![];
    while let Some((bc, from)) = queue.pop_front() {
        for d in all {
            if d.id == from {
                continue;
            }
            let mut logs = vec![];
            if bc.to.contains(&d.id) {
                logs.push(bc.log.clone());
            }
            logs.extend(
                bc.notice
                    .iter()
                    .filter(|(n, _)| *n == d.id)
                    .map(|(_, l)| l.clone()),
            );
            for l in logs {
                let out = d.shares.apply_log(l, &from, &p(d)).unwrap();
                if let Some(nb) = out.broadcast {
                    queue.push_back((nb, d.id.clone()));
                }
            }
            if let Some(k) = &bc.key
                && bc.key_to.contains(&d.id)
            {
                got.push((d.id.clone(), k.clone()));
                let out = d.shares.apply_key(&unit, k.clone(), &from, &p(d)).unwrap();
                if let Some(nb) = out.broadcast {
                    queue.push_back((nb, d.id.clone()));
                }
            }
        }
    }
    let (fa, fb) = (a.shares.key(&unit).unwrap(), b.shares.key(&unit).unwrap());
    assert_eq!(fa, fb, "a and b end with the same key");
    let mut m = fa.members.clone();
    m.sort();
    assert_eq!(m, vec!["a", "b"]);
    assert!(
        got.iter()
            .all(|(n, k)| !(k == &fa && (n == "r" || n == "x"))),
        "the final key reached a removed device"
    );
    assert!(r.shares.units(&p(&r)).is_empty());
    assert!(x.shares.units(&p(&x)).is_empty());
}

/// Finding 2: a device without the unit key never rotates (it would mint a weaker epoch).
#[test]
fn a_device_without_the_key_does_not_rotate() {
    let (a, b) = (dev("a"), dev("b"));
    a.private.write("docs/a.txt", b"one").unwrap();
    let u = a.shares.share_path("docs", &p(&a)).unwrap();
    let mut bc = a.shares.add_member(&u.id, "b", &p(&a)).unwrap();
    bc.key = None; // the key has not arrived on b yet
    deliver(&bc, &a, &[&b]);
    a.shares.add_member(&u.id, "c", &p(&a)).unwrap();
    let log = a.shares.log(&u.id).unwrap();
    b.shares.apply_log(log, "a", &p(&b)).unwrap();
    assert!(b.shares.remove_member(&u.id, "c", &p(&b)).is_err());
    assert_eq!(b.shares.key(&u.id), None);
}

/// Finding 3: blobs written next to other changes are never collected before they are held.
#[test]
fn concurrent_uploads_and_deletes_never_lose_a_held_blob() {
    let a = dev("a");
    a.private.write("d/seed.txt", b"s").unwrap();
    let unit = a.shares.share_path("d", &p(&a)).unwrap().id;
    let pa = p(&a);
    std::thread::scope(|s| {
        for t in 0..4 {
            let (shares, unit, pa) = (&a.shares, &unit, &pa);
            s.spawn(move || {
                for i in 0..25 {
                    let data = format!("{t}-{i}");
                    shares
                        .upload(unit, &format!("f{t}-{i}.txt"), data.as_bytes(), pa)
                        .unwrap();
                }
            });
        }
        let (shares, unit, pa) = (&a.shares, &unit, &pa);
        s.spawn(move || {
            for i in 0..60 {
                let l = shares
                    .upload(unit, "churn.txt", format!("c{i}").as_bytes(), pa)
                    .unwrap();
                shares.delete_local(unit, &l.file_id, pa).unwrap();
            }
        });
    });
    for l in a.shares.files(&unit, &pa).unwrap() {
        if l.kind == FileKind::File {
            assert!(
                a.shares.content(&unit, &l.file_id).is_ok(),
                "{} lost",
                l.path
            );
        }
    }
}

/// Finding 3: leaving works even when a held blob went missing on disk.
#[test]
fn leaving_tolerates_a_missing_blob() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    get(&a, &b, &unit, "sub/b.txt");
    let blob = b._dir.path().join(format!(
        "private/shares/{unit}/blobs/{}",
        content_hash(b"one")
    ));
    std::fs::remove_file(blob).unwrap();
    b.shares.leave(&unit, &p(&b)).unwrap();
    assert_eq!(b.private.read("docs/sub/b.txt").unwrap(), b"two");
    assert!(b.shares.units(&p(&b)).is_empty());
}

/// Finding 4: a unit name is never used as a path unless it is one safe component.
#[test]
fn unsafe_unit_names_never_become_paths() {
    let (a, b) = (dev("a"), dev("b"));
    a.private.write("docs/a.txt", b"one").unwrap();
    let unit = a.shares.share_path("docs", &p(&a)).unwrap().id;
    for bad in ["../x", "a:b", "/", "x/y", "", "..", "CON"] {
        assert!(a.shares.rename_unit(&unit, bad, &p(&a)).is_err(), "{bad:?}");
    }
    let mut bc = a.shares.add_member(&unit, "b", &p(&a)).unwrap();
    bc.log.unit.name = "../../evil".into();
    deliver(&bc, &a, &[&b]);
    let ub = b.shares.units(&p(&b));
    assert_eq!(ub[0].mount, unit, "falls back to the unit id");
    // a later unsafe rename is not taken
    let mut log = a.shares.log(&unit).unwrap();
    log.unit.name = "a:b".into();
    log.unit.name_ver = Ver {
        ts: now(),
        by: "a".into(),
    };
    b.shares.apply_log(log, "a", &p(&b)).unwrap();
    assert_ne!(b.shares.units(&p(&b))[0].name, "a:b");
    pull(&b, &a, &unit);
    get(&a, &b, &unit, "a.txt");
    b.shares.leave(&unit, &p(&b)).unwrap();
    assert_eq!(b.private.read(&format!("{unit}/a.txt")).unwrap(), b"one");
}

/// Finding 5: devices that are not effective members hear only their own record.
#[test]
fn departed_and_downgraded_devices_hear_only_their_own_record() {
    let (a, b, c) = (dev("a"), dev("b"), dev("c"));
    let unit = shared_with(&a, &[&b, &c]);
    let bc = a.shares.remove_member(&unit, "b", &p(&a)).unwrap();
    let out = b
        .shares
        .apply_log(notice_for(&bc, "b"), "a", &p(&b))
        .unwrap();
    assert!(out.departed);
    let logs = a.shares.logs_for("b", &p(&a));
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].unit.name, "");
    assert!(logs[0].members.iter().all(|r| r.node_id == "b"));
    // c is downgraded on a (not full there): it hears nothing about the others either
    let logs = a.shares.logs_for("c", &peers("a", &["b"]));
    assert!(
        logs.iter()
            .all(|l| l.unit.name.is_empty() && l.members.iter().all(|r| r.node_id == "c"))
    );
    // full effective members get everything
    let logs = a.shares.logs_for("c", &p(&a));
    assert_eq!(logs[0].unit.name, "docs");
}

/// Finding 6: huge stamps from a peer are refused, and nothing here overflows on them.
#[test]
fn huge_peer_values_are_refused_without_overflow() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let fid = find(&listed(&a, &unit), "a.txt").file_id.clone();
    let mut m = b.shares.manifest_for(&unit, "a", &p(&b)).unwrap();
    for e in &mut m.entries {
        if e.file_id == fid {
            e.versions.push(Version {
                ver: Ver {
                    ts: u64::MAX,
                    by: "b".into(),
                },
                parent: None,
                path: "a.txt".into(),
                size: 3,
                modified: 0,
                hash: content_hash(b"one"),
            });
        }
    }
    m.unit.name = "pinned".into();
    m.unit.name_ver.ts = u64::MAX;
    for h in &mut m.holdings {
        h.seq = u64::MAX;
    }
    a.shares.merge(&unit, m, "b", &p(&a)).unwrap();
    assert_eq!(
        a.shares
            .details(&unit, &fid, &p(&a))
            .unwrap()
            .versions
            .len(),
        1
    );
    assert_ne!(a.shares.units(&p(&a))[0].name, "pinned");
    a.shares.upload(&unit, "a.txt", b"v2", &p(&a)).unwrap();
    a.shares.rename_unit(&unit, "renamed", &p(&a)).unwrap();
    let mut k = a.shares.key(&unit).unwrap();
    k.epoch = u64::MAX;
    assert!(!b.shares.apply_key(&unit, k, "a", &p(&b)).unwrap().adopted);
}

/// Finding 7: a key is taken only with a well-formed minter that is the sender or a member.
#[test]
fn a_key_needs_a_minter_that_is_the_sender_or_a_member() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let k = a.shares.key(&unit).unwrap();
    let long = "z".repeat(80);
    for minter in ["", "c", "../../x", long.as_str()] {
        let forged = UnitKey {
            epoch: k.epoch + 1,
            minter: minter.into(),
            ..k.clone()
        };
        let out = b.shares.apply_key(&unit, forged, "a", &p(&b)).unwrap();
        assert!(!out.adopted, "{minter:?}");
    }
    let good = UnitKey {
        epoch: k.epoch + 1,
        minter: "a".into(),
        ..k
    };
    assert!(
        b.shares
            .apply_key(&unit, good, "a", &p(&b))
            .unwrap()
            .adopted
    );
}

/// Finding 8: nothing is written for a unit that does not exist.
#[test]
fn an_unknown_unit_gets_no_directory() {
    let a = dev("a");
    let id = "aaaaaaaaaaaaaaaaaaaaaaaaaa";
    assert!(a.shares.upload(id, "x.txt", b"x", &p(&a)).is_err());
    let f = Fetch {
        file_id: id.into(),
        ver: Ver::default(),
        hash: content_hash(b"x"),
        size: 1,
        holders: vec![],
        local: false,
    };
    assert!(a.shares.hold(id, &f, Some(b"x"), true, &p(&a)).is_err());
    assert!(!a._dir.path().join("private/shares").join(id).exists());
}

/// Finding 8: when the originals cannot be removed, sharing in place is undone.
#[cfg(unix)]
#[test]
fn sharing_in_place_is_undone_when_the_originals_cannot_be_removed() {
    use std::os::unix::fs::PermissionsExt;
    let a = dev("a");
    a.private.write("docs/a.txt", b"one").unwrap();
    let root = a._dir.path().join("private");
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555)).unwrap();
    let r = a.shares.share_path("docs", &p(&a));
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert!(r.is_err());
    assert!(a.shares.units(&p(&a)).is_empty());
    assert_eq!(a.private.read("docs/a.txt").unwrap(), b"one");
    // and it works once it can
    a.shares.share_path("docs", &p(&a)).unwrap();
}

/// Finding 8: two Save as copy of the same version at once make two copies.
#[test]
fn concurrent_save_as_copy_makes_distinct_copies() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    a.shares.upload(&unit, "a.txt", b"theirs", &p(&a)).unwrap();
    pull(&b, &a, &unit);
    let o = find(&listed(&b, &unit), "a.txt").outdated.clone().unwrap();
    let f = b.shares.update_needs(&unit, &fid, &o.ver, &p(&b)).unwrap();
    let data = download(&a, &b, &unit, &f);
    let pb = p(&b);
    std::thread::scope(|s| {
        for _ in 0..4 {
            let (shares, unit, fid, ver, data, pb) = (&b.shares, &unit, &fid, &o.ver, &data, &pb);
            s.spawn(move || {
                shares.save_copy(unit, fid, ver, Some(data), pb).unwrap();
            });
        }
    });
    let copies: Vec<Listed> = listed(&b, &unit)
        .into_iter()
        .filter(|l| l.path.starts_with("a (alpha)"))
        .collect();
    assert_eq!(copies.len(), 4, "{copies:?}");
}

// ---------------------------------------------------------------- 0.2.18 release test fixes

/// The device after a restart: its store opened again from disk.
fn reopen(d: Dev) -> Dev {
    let Dev {
        id,
        private,
        shares,
        _dir,
    } = d;
    drop(shares);
    let shares = Shares::open(
        &_dir.path().join("private").join("shares"),
        Key::from_bytes([7; 32]),
        &id,
        private.clone(),
    )
    .unwrap();
    Dev {
        id,
        private,
        shares,
        _dir,
    }
}

/// Delivers `first` (sent by `from`) and everything it makes the receivers send, the way the
/// node's share worker does, to the devices in `online` (the others miss it).
fn flood(first: Broadcast, from: &str, online: &[&Dev]) {
    let mut queue = std::collections::VecDeque::from([(first, from.to_string())]);
    let mut rounds = 0;
    while let Some((bc, from)) = queue.pop_front() {
        rounds += 1;
        assert!(rounds < 100, "messages never settle");
        for d in online {
            if d.id == from {
                continue;
            }
            let mut logs = vec![];
            if bc.to.contains(&d.id) {
                logs.push(bc.log.clone());
            }
            logs.extend(
                bc.notice
                    .iter()
                    .filter(|(n, _)| *n == d.id)
                    .map(|(_, l)| l.clone()),
            );
            for l in logs {
                let out = d.shares.apply_log(l, &from, &p(d)).unwrap();
                if let Some(nb) = out.broadcast {
                    queue.push_back((nb, d.id.clone()));
                }
            }
            if let Some(k) = &bc.key
                && bc.key_to.contains(&d.id)
            {
                let out = d
                    .shares
                    .apply_key(&bc.log.unit.id, k.clone(), &from, &p(d))
                    .unwrap();
                if let Some(nb) = out.broadcast {
                    queue.push_back((nb, d.id.clone()));
                }
            }
        }
    }
}

/// What `from` seals for the unit opens on `to`.
fn opens(from: &Dev, to: &Dev, unit: &str) {
    let sealed = from.shares.seal(unit, "manifest", b"m").unwrap();
    assert_eq!(
        to.shares.unseal(unit, "manifest", &sealed).unwrap(),
        b"m",
        "{} cannot open what {} seals",
        to.id,
        from.id
    );
}

/// #92: c added by b (not the creator a) learns a as a member, gets the key and a's files,
/// also after restarts.
#[test]
fn a_member_added_by_a_non_creator_learns_every_member() {
    let (a, b, c) = (dev("a"), dev("b"), dev("c"));
    let unit = shared_with_b(&a, &b);
    println!("[Step 1/3] b adds c, everyone online");
    let bc = b.shares.add_member(&unit, "c", &p(&b)).unwrap();
    flood(bc, "b", &[&a, &b, &c]);
    for d in [&a, &b, &c] {
        assert_eq!(members(d, &unit), vec!["a", "b", "c"], "on {}", d.id);
    }
    println!("[Step 2/3] c opens what a and b serve and gets a's file");
    opens(&a, &c, &unit);
    opens(&b, &c, &unit);
    opens(&c, &a, &unit);
    pull(&c, &b, &unit);
    pull(&c, &a, &unit);
    assert_eq!(find(&listed(&c, &unit), "a.txt").holders, vec!["a"]);
    get(&a, &c, &unit, "a.txt");
    println!("[Step 3/3] c and a restart: nothing is lost");
    let c = reopen(c);
    let a = reopen(a);
    assert_eq!(members(&c, &unit), vec!["a", "b", "c"]);
    assert_eq!(members(&a, &unit), vec!["a", "b", "c"]);
    opens(&a, &c, &unit);
    pull(&c, &a, &unit);
    get(&a, &c, &unit, "sub/b.txt");
}

/// #92: b adds c while a (the creator) is offline. c works with b at once and learns a when a
/// returns, whatever comes first, across a restart of c.
#[test]
fn a_member_added_while_the_creator_is_offline_learns_it_when_it_returns() {
    let (a, b, c) = (dev("a"), dev("b"), dev("c"));
    let unit = shared_with_b(&a, &b);
    get(&a, &b, &unit, "a.txt");
    println!("[Step 1/4] a is offline; b adds c");
    let bc = b.shares.add_member(&unit, "c", &p(&b)).unwrap();
    flood(bc.clone(), "b", &[&b, &c]);
    assert_eq!(members(&c, &unit), vec!["b", "c"]);
    println!("[Step 2/4] c already opens b's data and gets b's copy");
    opens(&b, &c, &unit);
    assert_eq!(
        c.shares.key(&unit).unwrap().epoch,
        b.shares.key(&unit).unwrap().epoch
    );
    pull(&c, &b, &unit);
    get(&b, &c, &unit, "a.txt");
    println!("[Step 3/4] c restarts; a returns and opens sessions before it hears from b");
    let c = reopen(c);
    assert!(a.shares.logs_for("c", &p(&a)).is_empty());
    for l in c.shares.logs_for("a", &p(&c)) {
        a.shares.apply_log(l, "c", &p(&a)).unwrap();
    }
    println!("[Step 4/4] a gets b's queued log and introduces itself to c");
    flood(bc, "b", &[&a, &c]);
    for d in [&a, &b, &c] {
        assert_eq!(members(d, &unit), vec!["a", "b", "c"], "on {}", d.id);
    }
    opens(&a, &c, &unit);
    pull(&c, &a, &unit);
    pull(&a, &c, &unit);
    let mut h = find(&listed(&c, &unit), "a.txt").holders.clone();
    h.sort();
    assert_eq!(h, vec!["a", "b", "c"]);
}

/// #92: when a's introduction is lost, the session catch-up or the next pull from a makes up
/// for it.
#[test]
fn a_lost_introduction_is_made_up_by_catch_up_or_a_pull() {
    let (a, b, c, x) = (dev("a"), dev("b"), dev("c"), dev("x"));
    let unit = shared_with_b(&a, &b);
    let bc = b.shares.add_member(&unit, "c", &p(&b)).unwrap();
    deliver(&bc, &b, &[&a, &c]);
    let bx = b.shares.add_member(&unit, "x", &p(&b)).unwrap();
    deliver(&bx, &b, &[&a, &c, &x]);
    assert_eq!(members(&c, &unit), vec!["b", "c", "x"]);
    println!("[Step 1/2] catch-up: a's log when a session with c opens");
    for l in a.shares.logs_for("c", &p(&a)) {
        c.shares.apply_log(l, "a", &p(&c)).unwrap();
    }
    assert_eq!(members(&c, &unit), vec!["a", "b", "c", "x"]);
    println!("[Step 2/2] pull: x reads a's manifest, which a presents itself");
    pull(&x, &a, &unit);
    assert_eq!(members(&x, &unit), vec!["a", "b", "c", "x"]);
    assert_eq!(find(&listed(&x, &unit), "a.txt").holders, vec!["a"]);
}

/// #92 keeps the review rules: a device's own record is taken from itself only when an
/// effective member here holds the very same record; nothing else is relayed.
#[test]
fn a_member_is_taken_only_as_another_member_knows_it() {
    let (a, b, c, r) = (dev("a"), dev("b"), dev("c"), dev("r"));
    let unit = shared_with(&a, &[&b, &r]);
    let old_r = a
        .shares
        .log(&unit)
        .unwrap()
        .members
        .into_iter()
        .find(|m| m.node_id == "r")
        .unwrap();
    println!("[Step 1/3] a removes r; then b adds c");
    let rm = a.shares.remove_member(&unit, "r", &p(&a)).unwrap();
    flood(rm, "a", &[&a, &b, &r]);
    let bc = b.shares.add_member(&unit, "c", &p(&b)).unwrap();
    flood(bc, "b", &[&a, &b, &c]);
    assert_eq!(members(&c, &unit), vec!["a", "b", "c"]);
    println!("[Step 2/3] r presents its old record to c: refused");
    let u = c.shares.log(&unit).unwrap().unit;
    let log = UnitLog {
        unit: u.clone(),
        members: vec![old_r],
    };
    c.shares.apply_log(log, "r", &p(&c)).unwrap();
    assert_eq!(members(&c, &unit), vec!["a", "b", "c"]);
    println!("[Step 3/3] x, never added, claims a membership: refused, also in a manifest");
    let claim = rec(&unit, "x", RecState::Member, now(), "a");
    let log = UnitLog {
        unit: u,
        members: vec![claim.clone()],
    };
    c.shares.apply_log(log, "x", &p(&c)).unwrap();
    let mut m = a.shares.manifest_for(&unit, "c", &p(&a)).unwrap();
    m.members = vec![claim];
    assert!(c.shares.merge(&unit, m, "x", &p(&c)).is_err());
    assert_eq!(members(&c, &unit), vec!["a", "b", "c"]);
    assert!(c.shares.manifest_for(&unit, "x", &p(&c)).is_err());
}

/// #92: a new member does not rotate the key away from a member it has not heard from yet
/// (here c has the smallest id among the members it knows).
#[test]
fn a_new_member_keeps_the_key_of_members_it_has_not_heard_from() {
    let (x, r, c) = (dev("x"), dev("r"), dev("c"));
    let unit = shared_with(&x, &[&r]);
    let bc = r.shares.add_member(&unit, "c", &p(&r)).unwrap();
    let k = bc.key.clone().unwrap();
    let out = c.shares.apply_log(bc.log.clone(), "r", &p(&c)).unwrap();
    assert!(out.joined);
    assert!(out.broadcast.is_none());
    let out = c.shares.apply_key(&unit, k.clone(), "r", &p(&c)).unwrap();
    assert!(out.adopted, "the key x minted, sent by r");
    assert!(out.broadcast.is_none(), "c must not rotate");
    assert_eq!(c.shares.key(&unit).unwrap().epoch, k.epoch);
}

/// #97: no nested shares (a folder holding a unit, or anything inside one) and no blank names.
#[test]
fn nested_shares_and_blank_names_are_refused() {
    let a = dev("a");
    a.private.write("outer/docs2/n.txt", b"n").unwrap();
    a.private.write("outer/o.txt", b"o").unwrap();
    a.private.write("f/x.txt", b"x").unwrap();
    a.private.write("f/y.txt", b"y").unwrap();
    let unit = a.shares.share_path("outer/docs2", &p(&a)).unwrap().id;
    a.shares.share_path("f/x.txt", &p(&a)).unwrap();
    for path in ["outer", "f", "outer/docs2", "outer/docs2/n.txt", "f/x.txt"] {
        assert!(a.shares.share_path(path, &p(&a)).is_err(), "{path}");
    }
    assert_eq!(a.shares.units(&p(&a)).len(), 2);
    assert_eq!(a.private.read("outer/o.txt").unwrap(), b"o");
    assert_eq!(a.private.read("f/y.txt").unwrap(), b"y");
    a.shares.share_path("f/y.txt", &p(&a)).unwrap();
    for bad in ["   ", " ", "\t", " \u{3000} "] {
        assert!(
            matches!(a.shares.create(bad, &p(&a)), Err(ShareError::Invalid(_))),
            "{bad:?}"
        );
        assert!(
            matches!(
                a.shares.rename_unit(&unit, bad, &p(&a)),
                Err(ShareError::Invalid(_))
            ),
            "{bad:?}"
        );
    }
    assert_eq!(a.shares.units(&p(&a)).len(), 3);
}

/// #99: content not held here is a conflict (409), an unknown entry is not found (404).
#[test]
fn content_not_held_here_is_a_conflict() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let fid = find(&listed(&b, &unit), "a.txt").file_id.clone();
    assert!(matches!(
        b.shares.content(&unit, &fid),
        Err(ShareError::Conflict(_))
    ));
    assert!(matches!(
        b.shares.content(&unit, "aaaaaaaaaaaaaaaaaaaaaaaaaa"),
        Err(ShareError::NotFound)
    ));
}

/// Review of #104: a log that adds a device and removes it again never sends it the log or
/// the key.
#[test]
fn a_device_added_and_removed_in_one_log_is_not_introduced_to() {
    let (a, b) = (dev("a"), dev("b"));
    let unit = shared_with_b(&a, &b);
    let mut log = b.shares.log(&unit).unwrap();
    let t = now();
    log.members.push(rec(&unit, "x", RecState::Member, t, "b"));
    log.members
        .push(rec(&unit, "x", RecState::Removed, t + 1, "b"));
    let out = a.shares.apply_log(log, "b", &p(&a)).unwrap();
    if let Some(bc) = out.broadcast {
        assert!(!bc.to.contains(&"x".to_string()), "{bc:?}");
        assert!(!bc.key_to.contains(&"x".to_string()), "{bc:?}");
    }
    assert_eq!(members(&a, &unit), vec!["a", "b"]);
}

/// Review of #104: pulls from a member that is only vouched for stop after a few refusals,
/// until something about it changes.
#[test]
fn pulls_from_an_unconfirmed_member_stop_after_refusals() {
    let (a, b, c) = (dev("a"), dev("b"), dev("c"));
    let unit = shared_with_b(&a, &b);
    let bc = b.shares.add_member(&unit, "c", &p(&b)).unwrap();
    deliver(&bc, &b, &[&c]);
    assert_eq!(c.shares.units_with("a", &p(&c)), vec![unit.clone()]);
    for _ in 0..3 {
        c.shares.pull_failed(&unit, "a", &p(&c));
    }
    assert!(c.shares.units_with("a", &p(&c)).is_empty());
    // b vouches a newer record for a: pulls resume
    let mut log = b.shares.log(&unit).unwrap();
    log.members
        .push(rec(&unit, "a", RecState::Member, now() + 5, "z"));
    c.shares.apply_log(log, "b", &p(&c)).unwrap();
    assert_eq!(c.shares.units_with("a", &p(&c)), vec![unit.clone()]);
    // an effective member is never dropped by failures
    for _ in 0..5 {
        c.shares.pull_failed(&unit, "b", &p(&c));
    }
    assert_eq!(c.shares.units_with("b", &p(&c)), vec![unit]);
}

#[test]
fn shared_path_is_not_readable_via_files_read_or_size() {
    use octo_core::files::Files;
    use octo_core::storage::Space;

    let dir_a = tempfile::tempdir().unwrap();
    let dir_b = tempfile::tempdir().unwrap();
    let fa = Files::open(dir_a.path(), "a").unwrap();
    let fb = Files::open(dir_b.path(), "b").unwrap();

    fa.write(Space::Private, "docs/a.txt", b"shared-secret")
        .unwrap();
    let pa = peers("a", &["b"]);
    let pb = peers("b", &["a"]);
    let u = fa.shares().unwrap().share_path("docs", &pa).unwrap();
    let fid = fa.shares().unwrap().files(&u.id, &pa).unwrap()[0]
        .file_id
        .clone();

    // Once moved into the share unit, Files::size and Files::read must NOT fall back to shares:
    // shared content is accessible only through Shares (unit + file_id), never by raw Private path.
    assert!(matches!(
        fa.size(Space::Private, "docs/a.txt"),
        Err(FilesError::NotFound)
    ));
    assert!(matches!(
        fa.read(Space::Private, "docs/a.txt"),
        Err(FilesError::NotFound)
    ));
    assert_eq!(
        fa.shares().unwrap().attach_read(&u.id, &fid).unwrap(),
        b"shared-secret"
    );

    // Deliver unit metadata to b (not held locally yet).
    let bc = fa.shares().unwrap().add_member(&u.id, "b", &pa).unwrap();
    fb.shares().unwrap().apply_log(bc.log, "a", &pb).unwrap();
    if let Some(k) = bc.key {
        fb.shares().unwrap().apply_key(&u.id, k, "a", &pb).unwrap();
    }
    let m = fa.shares().unwrap().manifest_for(&u.id, "b", &pa).unwrap();
    fb.shares().unwrap().merge(&u.id, m, "a", &pb).unwrap();

    assert!(matches!(
        fb.size(Space::Private, "docs/a.txt"),
        Err(FilesError::NotFound)
    ));
    assert!(matches!(
        fb.read(Space::Private, "docs/a.txt"),
        Err(FilesError::NotFound)
    ));
}
