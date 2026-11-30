//! Share units (docs/private-folders.md): two or three devices simulated by stores that
//! exchange their unit logs and manifests the way the node does over the network.
use octo_core::crypto::Key;
use octo_core::files::private::{PrivateFiles, content_hash};
use octo_core::files::{FileKind, FilesError};
use octo_core::shares::{Fetch, Listed, Peers, ShareError, Shares, UnitKind, Ver};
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
    let all = ["a", "b", "c"];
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

/// Delivers a broadcast's log to its recipients.
fn deliver(b: &octo_core::shares::Broadcast, from: &Dev, to: &[&Dev]) {
    for d in to {
        if b.to.contains(&d.id) {
            d.shares.apply_log(b.log.clone(), &from.id, &p(d)).unwrap();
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
    assert!(bc.to.contains(&"b".to_string()));
    assert!(!bc.key_to.contains(&"b".to_string()));
    let out = b.shares.apply_log(bc.log.clone(), "a", &p(&b)).unwrap();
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
    assert!(out[0].to.contains(&"b".to_string()));
    let d = b.shares.apply_log(out[0].log.clone(), "a", &p(&b)).unwrap();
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
    assert!(!b.shares.apply_key(&unit, k.clone(), "a", &p(&b)).unwrap());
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
