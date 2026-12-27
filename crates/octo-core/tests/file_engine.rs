//! Single rules of the file engine; `file_engine_sim.rs` checks them together.
use octo_core::files::engine::{
    Ask, Content, DAY_MS, Engine, EngineError, Found, NameRules, Net, Purge, Records, Ref, Removal,
    Scan, Storage, items, local_paths, new_id,
};
use std::collections::{BTreeMap, BTreeSet};

const T: u64 = 1_800_000_000_000;

fn h(n: u8) -> String {
    format!("{n:064x}")
}

fn dev(n: &str) -> Engine {
    let mut e = Engine::new(n, &format!("dev {n}"));
    e.tick(T);
    e
}

fn net(members: &[&str], storage: &[&str]) -> Net {
    let set = |l: &[&str]| l.iter().map(|s| s.to_string()).collect::<BTreeSet<_>>();
    Net {
        members: set(members),
        online: set(members),
        storage: set(storage),
        period_ms: 30 * DAY_MS,
    }
}

fn content(n: u8) -> Content {
    Content {
        hash: h(n),
        size: 1,
        modified: 0,
    }
}

fn write(e: &mut Engine, path: &str, n: u8, now: u64) {
    e.write(path, &content(n), None, &new_id(), now).unwrap();
}

fn head(e: &Engine, path: &str) -> Ref {
    let l = items(e.records());
    l.iter().find(|x| x.path == path).unwrap().heads[0].clone()
}

fn delete(e: &mut Engine, path: &str, now: u64) {
    e.delete(path, Some(&head(e, path)), now).unwrap();
}

fn same(h: &str) -> String {
    h.to_string()
}

fn remove(e: &mut Engine, path: &str, n: &Net) -> Ask {
    match e.remove(path, &head(e, path), n, T) {
        Ok(Removal::Ask(ask)) => ask,
        r => panic!("nothing asked: {r:?}"),
    }
}

fn sync(a: &mut Engine, b: &mut Engine, now: u64) {
    a.merge(&b.records().clone(), now);
    b.merge(&a.records().clone(), now);
}

fn paths(e: &Engine) -> Vec<String> {
    items(e.records()).into_iter().map(|x| x.path).collect()
}

fn days(e: &mut Engine, from: u64, n: u64) -> u64 {
    for d in 1..=n {
        e.tick(from + d * DAY_MS);
    }
    from + n * DAY_MS
}

#[test]
fn edits_apart_keep_both_and_names_stay_after_more_edits() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    write(&mut a, "n.txt", 2, T + 10);
    write(&mut b, "n.txt", 3, T + 20);
    sync(&mut a, &mut b, T + 30);
    assert_eq!(paths(&a), ["n (dev b).txt", "n.txt"]);
    assert_eq!(items(a.records()), items(b.records()));
    // the first one is edited later than the second one was: nothing is renamed
    write(&mut a, "n.txt", 4, T + 40);
    sync(&mut a, &mut b, T + 50);
    let l = items(b.records());
    assert_eq!((l[1].path.as_str(), &l[1].hash), ("n.txt", &h(4)));
    assert_eq!((l[0].path.as_str(), &l[0].hash), ("n (dev b).txt", &h(3)));
    // the copy is an ordinary file: edited and deleted alone
    write(&mut a, "n (dev b).txt", 5, T + 60);
    delete(&mut a, "n.txt", T + 70);
    sync(&mut a, &mut b, T + 80);
    assert_eq!(paths(&b), ["n (dev b).txt"]);
}

#[test]
fn of_different_files_at_one_path_the_first_keeps_the_name() {
    // ids are random: a choice by id would fail some of these
    for _ in 0..20 {
        let (mut a, mut b) = (dev("a"), dev("b"));
        write(&mut a, "n.txt", 1, T + 5);
        write(&mut b, "n.txt", 2, T);
        sync(&mut a, &mut b, T + 10);
        assert_eq!(paths(&a), ["n (dev a).txt", "n.txt"]);
        assert_eq!(items(a.records())[1].hash, h(2));
    }
}

#[test]
fn an_edit_beats_a_delete_that_had_not_seen_it() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    write(&mut b, "n.txt", 2, T + 5);
    delete(&mut a, "n.txt", T + 10);
    sync(&mut a, &mut b, T + 20);
    assert_eq!(items(a.records())[0].hash, h(2));
    // deleted again, now knowing of the edit; the record holds against a late device
    delete(&mut a, "n.txt", T + 30);
    sync(&mut a, &mut b, T + 40);
    assert!(paths(&b).is_empty());
}

#[test]
fn same_content_at_one_path_is_one_entry_and_is_edited_as_one() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "n.txt", 1, T);
    write(&mut b, "n.txt", 1, T + 1);
    sync(&mut a, &mut b, T + 2);
    assert_eq!(items(a.records())[0].heads.len(), 2);
    write(&mut b, "n.txt", 2, T + 3);
    sync(&mut a, &mut b, T + 4);
    assert_eq!(paths(&a), ["n.txt"]);
    delete(&mut a, "n.txt", T + 5);
    assert!(paths(&a).is_empty());
}

#[test]
fn a_version_is_above_its_parent_whatever_the_clock_says() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    let first = items(b.records())[0].heads[0].ver.ts;
    write(&mut b, "n.txt", 2, 1000);
    assert!(items(b.records())[0].heads[0].ver.ts > first);
    sync(&mut a, &mut b, T);
    assert_eq!(items(a.records())[0].hash, h(2));
}

#[test]
fn a_jump_of_the_clock_does_not_end_a_period() {
    let mut a = dev("a");
    let n = net(&["a"], &[]);
    write(&mut a, "n.txt", 1, T);
    delete(&mut a, "n.txt", T);
    assert!(a.purge(&n, T + 3650 * DAY_MS).is_empty());
    let now = days(&mut a, T + 3650 * DAY_MS, 28);
    assert!(a.purge(&n, now).is_empty());
    assert_eq!(a.recently_deleted(&n).len(), 1);
    assert_eq!(a.purge(&n, now + DAY_MS), [h(1)]);
    assert!(a.recently_deleted(&n).is_empty());
}

#[test]
fn content_that_is_used_again_is_not_purged() {
    let mut a = dev("a");
    let n = net(&["a"], &[]);
    write(&mut a, "n.txt", 1, T);
    delete(&mut a, "n.txt", T);
    write(&mut a, "other.txt", 1, T);
    let now = days(&mut a, T, 60);
    assert!(a.purge(&n, now).is_empty());
}

#[test]
fn the_last_copy_stays() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    let ask = remove(&mut a, "n.txt", &n);
    // b has not the content
    assert!(!b.confirm(&ask, false, T));
    a.refused(&ask.hash, ask.seq, T);
    assert!(a.list(&n)[0].here);
    // an answer to an old question means nothing
    assert!(!a.confirmed(&ask.hash, ask.seq, &n, T));
}

#[test]
fn two_devices_do_not_drop_a_file_counting_on_each_other() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    b.get("n.txt", &head(&b, "n.txt"), T).unwrap();
    b.stored(&[h(1)], &n, T);
    sync(&mut a, &mut b, T);
    let ask = remove(&mut a, "n.txt", &n);
    assert!(b.confirm(&ask, true, T));
    // b promised to keep it until it sees that a is done
    assert_eq!(
        b.remove("n.txt", &head(&b, "n.txt"), &n, T),
        Err(EngineError::Promised)
    );
    assert!(a.confirmed(&ask.hash, ask.seq, &n, T));
    assert!(!a.list(&n)[0].here);
    sync(&mut a, &mut b, T);
    // now b may ask, and a, without the content, does not confirm
    let ask = remove(&mut b, "n.txt", &n);
    assert!(!a.confirm(&ask, false, T));
}

#[test]
fn a_holder_that_does_not_know_a_version_does_not_confirm() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    b.stored(&[h(1)], &n, T);
    delete(&mut b, "n.txt", T);
    a.rename("n.txt", Some(&head(&a, "n.txt")), "m.txt", T)
        .unwrap();
    let ask = remove(&mut a, "m.txt", &n);
    // b only knows it as deleted and would purge it
    assert!(!b.confirm(&ask, true, T));
    sync(&mut a, &mut b, T);
    assert!(b.confirm(&ask, true, T));
}

#[test]
fn a_missing_or_suddenly_empty_folder_changes_nothing() {
    let (mut a, b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    for scan in [Scan::Missing, Scan::Found(BTreeSet::new())] {
        a.scan(&scan, T);
        assert!(a.is_stopped());
        assert!(a.list(&n)[0].here);
        assert_eq!(
            a.remove("n.txt", &head(&a, "n.txt"), &n, T),
            Err(EngineError::Stopped)
        );
        a.scan(&Scan::Found([h(1)].into()), T);
        assert!(!a.is_stopped());
    }
    // known to be empty: removed from this device, not deleted, and not fetched back
    a.set_autosync(true);
    a.scan(&Scan::Emptied, T);
    let l = a.list(&n);
    assert!(l.len() == 1 && !l[0].here && !l[0].wanted);
    assert!(b.fetches(&n).is_empty());
}

#[test]
fn updates_follow_the_users_last_word() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    assert!(b.fetches(&n).is_empty(), "nothing asked for");
    b.get("n.txt", &head(&b, "n.txt"), T).unwrap();
    assert_eq!(b.fetches(&n)[0].from, ["a"]);
    b.stored(&[h(1)], &n, T);
    write(&mut a, "n.txt", 2, T + 1);
    sync(&mut a, &mut b, T + 2);
    assert_eq!(
        b.fetches(&n)[0].hash,
        h(2),
        "an update of a file here comes by itself"
    );
    // until it came the old content stays, even without a period
    let none = Net {
        period_ms: 0,
        ..n.clone()
    };
    assert!(b.purge(&none, T + 3).is_empty());
    b.stored(&[h(2)], &n, T + 4);
    assert_eq!(b.purge(&none, T + 5), [h(1)]);
    // removed here: auto-sync does not bring it or its updates back
    b.set_autosync(true);
    sync(&mut a, &mut b, T + 6);
    let ask = remove(&mut b, "n.txt", &n);
    assert!(a.confirm(&ask, true, T + 6));
    assert!(b.confirmed(&ask.hash, ask.seq, &n, T + 6));
    write(&mut a, "n.txt", 3, T + 7);
    sync(&mut a, &mut b, T + 8);
    assert!(b.fetches(&n).is_empty());
}

#[test]
fn auto_sync_turned_off_leaves_here_what_is_here() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    b.set_autosync(true);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    b.stored(&[h(1)], &n, T);
    // the same content under another name is never fetched
    write(&mut a, "copy.txt", 1, T + 1);
    write(&mut a, "later.txt", 2, T + 1);
    sync(&mut a, &mut b, T + 1);
    b.set_autosync(false);
    let l = b.list(&n);
    let here: Vec<bool> = l.iter().map(|x| x.here && x.wanted).collect();
    assert_eq!(here, [true, false, true]); // copy, later, n
    assert!(b.fetches(&n).is_empty());
}

#[test]
fn a_removed_file_stays_removed_when_the_device_is_let_in_again() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    b.set_autosync(true);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    b.stored(&[h(1)], &n, T);
    let ask = remove(&mut b, "n.txt", &n);
    assert!(a.confirm(&ask, true, T + 1));
    assert!(b.confirmed(&ask.hash, ask.seq, &n, T + 1));
    b.leave_network(T + 2);
    assert!(b.list(&n).is_empty());
    write(&mut a, "n.txt", 2, T + 3);
    sync(&mut a, &mut b, T + 4);
    assert_eq!(b.list(&n).len(), 1);
    assert!(b.fetches(&n).is_empty());
}

#[test]
fn restore_brings_back_deleted_files_and_old_versions() {
    let mut a = dev("a");
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    write(&mut a, "n.txt", 2, T + 1);
    let old = a.history("n.txt").unwrap();
    assert_eq!(old.len(), 1);
    a.restore(&old[0], Some(("n.txt", &head(&a, "n.txt"))), T + 2)
        .unwrap();
    assert_eq!(items(a.records())[0].hash, h(1));
    assert_eq!(a.history("n.txt").unwrap().len(), 2);
    delete(&mut a, "n.txt", T + 3);
    let gone = a.recently_deleted(&n);
    assert_eq!(gone.len(), 1);
    a.restore(&gone[0], None, T + 4).unwrap();
    assert_eq!(paths(&a), ["n.txt"]);
    // not without the content
    let mut b = dev("b");
    delete(&mut a, "n.txt", T + 5);
    b.merge(a.records(), T + 5);
    assert_eq!(b.restore(&gone[0], None, T + 6), Err(EngineError::NotHere));
}

#[test]
fn folders_and_files_never_share_a_path() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "x", 1, T);
    write(&mut b, "x/y.txt", 2, T);
    sync(&mut a, &mut b, T + 1);
    assert_eq!(paths(&a), ["x (dev a)", "x/y.txt"]);
    assert_eq!(paths(&b), paths(&a));
    let id = new_id();
    assert_eq!(a.mkdir("x", &id, T), Err(EngineError::Taken));
    assert_eq!(
        a.write("x", &content(3), None, &id, T),
        Err(EngineError::Taken)
    );
    assert_eq!(
        a.write("x/y.txt/z", &content(3), None, &id, T),
        Err(EngineError::Taken)
    );
    assert_eq!(a.rename("x", None, "x/z", T), Err(EngineError::Taken));
    // a folder moves and is deleted with everything in it
    a.rename("x", None, "docs/z", T).unwrap();
    // the path is free again: the file is back under its own name
    assert_eq!(paths(&a), ["docs/z/y.txt", "x"]);
    a.delete("docs", None, T).unwrap();
    assert_eq!(paths(&a), ["x"]);
}

#[test]
fn invalid_records_are_left_out() {
    let mut a = dev("a");
    write(&mut a, "n.txt", 1, T);
    let good = a.records().clone();
    let bad = |f: &dyn Fn(&mut Records)| {
        let mut r = good.clone();
        f(&mut r);
        let mut b = dev("b");
        b.merge(&r, T);
        paths(&b).len()
    };
    let first = |r: &mut Records, f: &dyn Fn(&mut octo_core::files::engine::Version)| {
        f(&mut r.entries.values_mut().next().unwrap().versions[0])
    };
    assert_eq!(bad(&|_| {}), 1);
    assert_eq!(bad(&|r| first(r, &|v| v.path = "../n.txt".into())), 0);
    assert_eq!(bad(&|r| first(r, &|v| v.path = "a//n.txt".into())), 0);
    assert_eq!(bad(&|r| first(r, &|v| v.hash = "../../x".into())), 0);
    assert_eq!(bad(&|r| first(r, &|v| v.ver.ts = u64::MAX)), 0);
    assert_eq!(bad(&|r| first(r, &|v| v.ver.by = "a/b".into())), 0);
    // a version made from itself would be a cycle
    assert_eq!(
        bad(&|r| {
            let id = r.entries.keys().next().unwrap().clone();
            first(r, &|v| {
                let file_id = id.clone();
                let ver = v.ver.clone();
                v.parents = vec![octo_core::files::engine::Ref { file_id, ver }];
            })
        }),
        0
    );
}

#[test]
fn long_and_odd_device_names_give_usable_names() {
    let mut a = Engine::new("a", "a/b:c\\d");
    let mut b = Engine::new("b", &"я".repeat(300));
    let long = format!("{}.txt", "x".repeat(251));
    a.write(&long, &content(1), None, &new_id(), T + 9).unwrap();
    b.write(&long, &content(2), None, &new_id(), T).unwrap();
    a.write("n", &content(1), None, &new_id(), T + 9).unwrap();
    b.write("n", &content(2), None, &new_id(), T).unwrap();
    sync(&mut a, &mut b, T + 10);
    let l = paths(&a);
    assert_eq!(l.len(), 4);
    assert!(l.contains(&"n (a-b-c-d)".to_string()), "{l:?}");
    assert!(l.iter().all(|p| p.len() <= 255), "{l:?}");
}

#[test]
fn a_disk_that_cannot_store_a_name_gets_a_local_one() {
    let mut a = dev("a");
    write(&mut a, "A.txt", 1, T);
    write(&mut a, "a.txt", 2, T);
    write(&mut a, "why?.txt", 3, T);
    write(&mut a, "end./b", 4, T);
    let l = items(a.records());
    let get = |rules, cur: &BTreeMap<String, String>| local_paths(&l, rules, cur);
    let none = BTreeMap::new();
    let plain = get(NameRules::default(), &none);
    assert!(plain.iter().all(|(k, v)| k == v));
    let win = NameRules {
        ignores_case: true,
        reserved: true,
    };
    let m = get(win, &none);
    assert_eq!(m["A.txt"], "A.txt");
    assert_eq!(m["a.txt"], "a (2).txt");
    assert_eq!(m["why?.txt"], "why_.txt");
    assert_eq!(m["end./b"], "end_/b");
    // what is on the disk keeps its name
    let cur = [("a.txt".to_string(), "a.txt".to_string())].into();
    let m = get(win, &cur);
    assert_eq!(m["a.txt"], "a.txt");
    assert_eq!(m["A.txt"], "A (2).txt");
}

#[test]
fn a_storage_device_purges_only_what_it_is_told_after_reading_its_records() {
    let mut a = dev("a");
    let n = net(&["a", "box"], &["box"]);
    let mut s = Storage::new("box");
    write(&mut a, "n.txt", 1, T);
    s.stored(&h(1), T);
    s.stored(&h(9), T);
    s.put_records("a", a.rev(), vec![1]).unwrap();
    delete(&mut a, "n.txt", T);
    days(&mut a, T, 31);
    let over = a.purgeable(&s, &same, &n);
    assert_eq!(over.len(), 1, "never what no record mentions");
    assert_eq!(over[0].id, h(1));
    let seen = s.rev();
    s.put_records("b", 1, vec![2]).unwrap();
    assert!(s.purge(&over, seen, T).is_err());
    assert_eq!(s.purge(&over, s.rev(), T).unwrap(), [h(1)]);
    // it confirms only for records it has
    assert!(!s.confirm(&h(9), "a", a.rev(), true));
    s.put_records("a", a.rev(), vec![1]).unwrap();
    assert!(s.confirm(&h(9), "a", a.rev(), true));
    assert!(!s.confirm(&h(9), "a", a.rev(), false));
}

#[test]
fn a_storage_device_gets_what_only_another_one_has() {
    let mut a = dev("a");
    let n = net(&["a", "box1", "box2"], &["box1", "box2"]);
    write(&mut a, "n.txt", 1, T);
    let (mut s1, s2) = (Storage::new("box1"), Storage::new("box2"));
    s1.stored(&h(1), T);
    s1.put_records("a", a.rev(), vec![]).unwrap();
    a.merge_storage(&s1, &same, T);
    let ask = remove(&mut a, "n.txt", &n);
    assert!(a.confirmed(&ask.hash, ask.seq, &n, T));
    assert_eq!(a.to_store(&s2, &same, &n)[0].from, ["box1"]);
}

#[test]
fn old_versions_go_from_a_device_once_a_storage_device_has_them() {
    let mut a = dev("a");
    let n = net(&["a", "box"], &["box"]);
    let mut s = Storage::new("box");
    write(&mut a, "n.txt", 1, T);
    write(&mut a, "n.txt", 2, T);
    assert!(a.release(&n, T).is_empty(), "nobody else has it");
    s.stored(&h(1), T);
    s.stored(&h(2), T);
    a.merge_storage(&s, &same, T);
    let asks = a.release(&n, T);
    // the current version stays: nobody removed it here
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].hash, h(1));
    // asked once
    assert!(a.release(&n, T).is_empty());
    s.put_records("a", asks[0].rev, vec![]).unwrap();
    assert!(s.confirm(&asks[0].hash, "a", asks[0].rev, true));
    assert!(a.confirmed(&asks[0].hash, asks[0].seq, &n, T));
    assert!(a.list(&n)[0].here);
}

#[test]
fn an_edit_of_an_older_copy_does_not_replace_the_newer_version() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    b.get("n.txt", &head(&b, "n.txt"), T).unwrap();
    b.stored(&[h(1)], &n, T);
    write(&mut a, "n.txt", 2, T + 1);
    sync(&mut a, &mut b, T + 2);
    // the disk of b still has the first version
    let base = b.present("n.txt").unwrap();
    assert_eq!(b.records().version(&base).unwrap().hash, h(1));
    let id = new_id();
    b.write("n.txt", &content(3), Some(&base), &id, T + 3)
        .unwrap();
    sync(&mut a, &mut b, T + 4);
    assert_eq!(paths(&a), ["n (dev b).txt", "n.txt"]);
    assert_eq!(items(a.records())[1].hash, h(2));
}

#[test]
fn an_old_version_goes_onto_the_file_it_was_chosen_for() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    write(&mut a, "n.txt", 2, T + 1);
    write(&mut b, "n.txt", 3, T + 2);
    sync(&mut a, &mut b, T + 3);
    let old = a.history("n.txt").unwrap()[0].clone();
    let shown = head(&a, "n.txt");
    a.restore(&old, Some(("n.txt", &shown)), T + 4).unwrap();
    let l = items(a.records());
    assert_eq!((l[0].path.as_str(), &l[0].hash), ("n (dev b).txt", &h(3)));
    assert_eq!((l[1].path.as_str(), &l[1].hash), ("n.txt", &h(1)));
}

#[test]
fn a_repeated_request_does_not_touch_the_file_that_took_the_name() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    write(&mut b, "n.txt", 2, T + 1);
    sync(&mut a, &mut b, T + 2);
    let shown = head(&a, "n.txt");
    a.delete("n.txt", Some(&shown), T + 3).unwrap();
    assert_eq!(items(a.records())[0].hash, h(2));
    let e = Err(EngineError::Changed);
    assert_eq!(a.delete("n.txt", Some(&shown), T + 4), e);
    assert_eq!(a.delete("n.txt", None, T + 4), e);
    assert_eq!(a.get("n.txt", &shown, T + 4), e);
    assert_eq!(
        a.rename("n.txt", Some(&shown), "m", T),
        Err(EngineError::Changed)
    );
    assert_eq!(a.remove("n.txt", &shown, &n, T), Err(EngineError::Changed));
    assert_eq!(paths(&a), ["n.txt"]);
}

#[test]
fn a_restored_file_does_not_take_the_name_of_a_new_one() {
    let mut a = dev("a");
    write(&mut a, "n.txt", 1, T);
    let old = head(&a, "n.txt");
    delete(&mut a, "n.txt", T);
    write(&mut a, "n.txt", 2, T);
    a.restore(&old, None, T).unwrap();
    let l = items(a.records());
    assert_eq!((l[0].path.as_str(), &l[0].hash), ("n (dev a).txt", &h(1)));
    assert_eq!((l[1].path.as_str(), &l[1].hash), ("n.txt", &h(2)));
}

#[test]
fn a_file_restored_where_its_folder_is_a_file_now_goes_beside_it() {
    let mut a = dev("a");
    write(&mut a, "d/x/n.txt", 1, T);
    let old = head(&a, "d/x/n.txt");
    delete(&mut a, "d/x/n.txt", T);
    write(&mut a, "d/x", 2, T);
    a.restore(&old, None, T).unwrap();
    assert_eq!(paths(&a), ["d/n.txt", "d/x"]);
}

#[test]
fn a_whole_batch_is_released_with_one_upload_and_refusals_do_not_hold_it_up() {
    let mut a = dev("a");
    let n = net(&["a", "box"], &["box"]);
    let mut s = Storage::new("box");
    for i in 0..=250 {
        write(&mut a, "n.txt", i, T);
        s.stored(&h(i), T);
    }
    a.merge_storage(&s, &same, T);
    let asks = a.release(&n, T);
    assert_eq!(asks.len(), 100);
    s.put_records("a", a.rev(), vec![]).unwrap();
    assert!(asks.iter().all(|q| s.confirm(&q.hash, "a", q.rev, true)));
    for q in &asks {
        a.refused(&q.hash, q.seq, T);
    }
    let next = a.release(&n, T);
    assert_eq!(next.len(), 100);
    assert!(next.iter().all(|q| asks.iter().all(|p| p.hash != q.hash)));
}

#[test]
fn a_stamp_at_the_limit_is_an_error_not_a_lost_edit() {
    let mut a = dev("a");
    write(&mut a, "n.txt", 1, T);
    let mut r = a.records().clone();
    r.entries.values_mut().next().unwrap().versions[0].ver.ts = (1 << 53) - 1;
    let mut b = dev("b");
    b.merge(&r, T);
    let id = new_id();
    let e = b.write("n.txt", &content(2), None, &id, T);
    assert_eq!(e, Err(EngineError::Stamp));
    assert_eq!(items(b.records())[0].hash, h(1));
    // other files are not affected, nor is a clock beyond the limit
    write(&mut b, "m.txt", 2, u64::MAX);
    write(&mut b, "m.txt", 3, u64::MAX);
    let mut c = dev("c");
    c.merge(b.records(), T);
    assert_eq!(items(c.records()), items(b.records()));
}

#[test]
fn a_file_removed_from_the_disk_stays_away_while_an_update_is_on_its_way() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut b, "n.txt", 1, T);
    write(&mut b, "other", 9, T);
    sync(&mut a, &mut b, T);
    write(&mut a, "n.txt", 2, T + 1);
    sync(&mut a, &mut b, T + 2);
    assert_eq!(b.fetches(&n).len(), 1);
    b.scan(&Scan::Found([h(9)].into()), T + 3);
    assert!(b.fetches(&n).is_empty());
    assert_eq!(items(b.records()).len(), 2, "not deleted");
}

#[test]
fn names_that_only_some_systems_take_as_one() {
    let mut a = dev("a");
    for (i, p) in ["ΟΔΟΣ", "οδος", "\u{e9}", "e\u{301}"].iter().enumerate() {
        write(&mut a, p, i as u8 + 1, T);
    }
    let l = items(a.records());
    let win = NameRules {
        ignores_case: true,
        reserved: true,
    };
    let m = local_paths(&l, win, &BTreeMap::new());
    assert_eq!(
        m.values().filter(|p| p.ends_with(" (2)")).count(),
        2,
        "{m:?}"
    );
}

#[test]
fn a_storage_device_that_lost_content_or_its_state_is_filled_again() {
    let mut a = dev("a");
    let n = net(&["a", "box"], &["box"]);
    let mut s = Storage::new("box");
    write(&mut a, "n.txt", 1, T);
    s.stored(&h(1), T);
    a.merge_storage(&s, &same, T);
    assert!(a.to_store(&s, &same, &n).is_empty());
    s.lost(&[h(1)], T);
    a.merge_storage(&s, &same, T);
    assert_eq!(a.to_store(&s, &same, &n).len(), 1);
    assert_eq!(a.list(&n)[0].holders, ["a"]);
    // reset: what it says now counts, not what others remember
    s.stored(&h(1), T);
    a.merge_storage(&s, &same, T);
    let mut s = Storage::new("box");
    s.stored(&h(7), T + 10);
    a.merge_storage(&s, &same, T + 10);
    assert_eq!(a.list(&n)[0].holders, ["a"]);
}

#[test]
fn content_used_again_after_a_purge_is_stored_as_an_old_version() {
    let mut a = dev("a");
    let n = net(&["a", "box"], &["box"]);
    let mut s = Storage::new("box");
    write(&mut a, "n.txt", 1, T);
    let up_to = head(&a, "n.txt").ver.ts;
    write(&mut a, "n.txt", 2, T + 1);
    s.stored(&h(1), T);
    s.purge(&[Purge { id: h(1), up_to }], s.rev(), T).unwrap();
    let sent = |a: &Engine, s: &Storage| {
        let l = a.to_store(s, &same, &n);
        l.iter().any(|f| f.hash == h(1))
    };
    assert!(
        !sent(&a, &s),
        "the version that was purged is not sent again"
    );
    write(&mut a, "n.txt", 1, T + 2);
    write(&mut a, "n.txt", 3, T + 3);
    assert!(sent(&a, &s));
}

#[test]
fn a_restored_device_goes_on_above_its_records_on_a_storage_device() {
    let mut a = dev("a");
    let mut s = Storage::new("box");
    s.put_records("a", T * 2, vec![1]).unwrap();
    write(&mut a, "n.txt", 1, T);
    let newer = s.put_records("a", a.rev(), vec![2]).unwrap_err();
    a.rev_above(newer);
    s.put_records("a", a.rev(), vec![2]).unwrap();
    // records of a device that is gone can be dropped, after reading all of them
    let seen = s.rev();
    s.put_records("b", 1, vec![]).unwrap();
    assert!(s.forget_records("a", seen).is_err());
    s.forget_records("a", s.rev()).unwrap();
    assert_eq!(s.records().len(), 1);
}

#[test]
fn recently_deleted_ends_with_the_period_and_with_the_last_holder() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    write(&mut a, "m.txt", 1, T);
    delete(&mut a, "n.txt", T);
    sync(&mut a, &mut b, T);
    assert_eq!(b.recently_deleted(&n).len(), 1);
    assert!(b.recently_deleted(&net(&["b"], &[])).is_empty());
    days(&mut a, T, 31);
    assert!(a.recently_deleted(&n).is_empty());
}

#[test]
fn an_unplugged_device_does_not_offer_itself_as_a_source() {
    let mut a = dev("a");
    let n = net(&["a", "box1", "box2"], &["box1", "box2"]);
    write(&mut a, "n.txt", 1, T);
    let (mut s1, s2) = (Storage::new("box1"), Storage::new("box2"));
    s1.stored(&h(1), T);
    a.merge_storage(&s1, &same, T);
    a.scan(&Scan::Missing, T);
    assert_eq!(a.to_store(&s2, &same, &n)[0].from, ["box1"]);
}

/// `cargo test -p octo-core --test file_engine -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn time_with_50000_files() {
    let n = net(&["a", "b"], &[]);
    let mut a = dev("a");
    write(&mut a, "seed", 1, T);
    let v = a.records().entries.values().next().unwrap().versions[0].clone();
    let mut r = Records::default();
    let hash = |i: u32| format!("{i:064x}");
    for i in 0..50_000u32 {
        let mut v = v.clone();
        v.path = format!("dir{}/file{i}.txt", i % 500);
        v.hash = hash(i);
        r.entries.entry(new_id()).or_default().versions.push(v);
    }
    let mut b = dev("b");
    b.set_autosync(true);
    let all: Vec<String> = (0..50_000).map(hash).collect();
    let time = |what: &str, f: &mut dyn FnMut()| {
        let t = std::time::Instant::now();
        f();
        println!("{what}: {:?}", t.elapsed());
    };
    time("merge", &mut || b.merge(&r, T));
    time("list", &mut || assert_eq!(b.list(&n).len(), 50_000));
    time("fetches", &mut || assert_eq!(b.fetches(&n).len(), 50_000));
    time("stored, one batch", &mut || b.stored(&all, &n, T));
    time("write", &mut || write(&mut b, "new.txt", 1, T));
    time("purge", &mut || assert!(b.purge(&n, T).is_empty()));
}

fn left(path: &str, n: u8, base: Option<Ref>) -> Found {
    Found {
        path: path.into(),
        content: content(n),
        base,
        id: new_id(),
    }
}

#[test]
fn a_program_that_makes_a_file_at_a_taken_path_replaces_nothing() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    // b does not have the content, so its disk shows no such file
    b.found(&[left("n.txt", 2, None)], T + 5).unwrap();
    assert_eq!(paths(&b), ["n (dev b).txt", "n.txt"]);
    // the same content is the same file
    b.found(&[left("n.txt", 1, None)], T + 6).unwrap();
    assert_eq!(paths(&b).len(), 2);
}

#[test]
fn a_program_edits_and_moves_files() {
    let mut a = dev("a");
    let first = [left("a.txt", 1, None), left("d/b.txt", 2, None)];
    let r = a.found(&first, T).unwrap();
    let moved = [
        left("a.txt", 3, Some(r[0].clone())),
        left("e/b.txt", 2, Some(r[1].clone())),
    ];
    let r2 = a.found(&moved, T + 5).unwrap();
    assert_eq!(paths(&a), ["a.txt", "e/b.txt"]);
    assert_eq!(
        (&r2[0].file_id, &r2[1].file_id),
        (&r[0].file_id, &r[1].file_id)
    );
    assert_eq!(a.history("a.txt").unwrap(), [r[0].clone()]);
    // folders are found, too
    a.found(
        &[Found {
            content: Content {
                hash: String::new(),
                size: 0,
                modified: 0,
            },
            ..left("empty", 1, None)
        }],
        T + 7,
    )
    .unwrap();
    assert_eq!(paths(&a), ["a.txt", "e/b.txt", "empty"]);
    // nothing changed: nothing new
    let again = a
        .found(&[left("a.txt", 3, Some(r2[0].clone()))], T + 9)
        .unwrap();
    assert_eq!(again, [r2[0].clone()]);
}

#[test]
fn a_file_removed_by_a_program_stays_removed_also_with_a_twin() {
    let mut a = dev("a");
    a.set_autosync(true);
    let r = a
        .found(&[left("a.txt", 1, None), left("b.txt", 1, None)], T)
        .unwrap();
    a.gone(&[("a.txt".into(), r[0].clone())], T + 5);
    let n = net(&["a"], &[]);
    let shown: Vec<bool> = a.places(&n).iter().map(|p| p.show.is_some()).collect();
    assert_eq!(shown, [false, true]);
    // a storage device gets it back
    let n = net(&["a"], &["a"]);
    assert!(a.places(&n).iter().all(|p| p.show.is_some()));
}

#[test]
fn the_disk_shows_the_earlier_version_until_the_new_one_is_here() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    b.set_autosync(true);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    b.stored(&[h(1)], &n, T);
    let old = head(&a, "n.txt");
    write(&mut a, "n.txt", 2, T + 5);
    sync(&mut a, &mut b, T + 6);
    assert_eq!(b.places(&n)[0].show, Some(old));
    b.stored(&[h(2)], &n, T + 7);
    assert_eq!(b.places(&n)[0].show, Some(head(&a, "n.txt")));
}

#[test]
fn a_shorter_period_says_what_it_takes() {
    let mut a = dev("a");
    let n = net(&["a"], &[]);
    write(&mut a, "n.txt", 1, T);
    write(&mut a, "n.txt", 2, T + 1);
    let old = a.history("n.txt").unwrap()[0].clone();
    let t = days(&mut a, T, 10);
    write(&mut a, "n.txt", 3, t);
    // a millisecond had passed when it was replaced
    assert_eq!(a.left(&old, &n), Some(20 * DAY_MS + 1));
    assert_eq!(a.left(&head(&a, "n.txt"), &n), None);
    assert_eq!(a.lost_with(7 * DAY_MS, &n), 1);
    assert_eq!(a.lost_with(0, &n), 2);
    assert_eq!(a.lost_with(90 * DAY_MS, &n), 0);
}

/// A member may send any records, also versions of others with other content.
#[test]
fn a_rewritten_version_does_not_end_a_period() {
    // expired versions, one of the content itself; the content is current in b.txt
    for old in [1, 7] {
        let n = net(&["a", "b"], &[]);
        let mut a = dev("a");
        write(&mut a, "old.txt", old, T);
        delete(&mut a, "old.txt", T + 1);
        let now = days(&mut a, T, 31);
        write(&mut a, "b.txt", 7, now);
        let mut all = a.records().clone();
        all.holdings.clear();
        // first the old one gets the content, then the current one loses it; and at once
        let mut first = all.clone();
        for v in first.entries.values_mut().flat_map(|e| &mut e.versions) {
            v.hash = h(7);
        }
        let mut second = first.clone();
        for v in second.entries.values_mut().flat_map(|e| &mut e.versions) {
            if v.path == "b.txt" {
                v.hash = h(9);
            }
        }
        let mut at_once = a.clone();
        at_once.merge(&second, now);
        a.merge(&first, now);
        a.merge(&second, now);
        for mut e in [a, at_once] {
            assert!(!e.purge(&n, now).contains(&h(7)), "{old}");
            let now = days(&mut e, now, 29);
            assert!(!e.purge(&n, now).contains(&h(7)), "{old}");
        }
    }
}

/// Replaced, then not: records a member can make, and what leaving a network can do.
#[test]
fn a_version_that_is_current_again_starts_a_new_period() {
    let n = net(&["a", "b"], &[]);
    let mut a = dev("a");
    write(&mut a, "n.txt", 7, T);
    let x = head(&a, "n.txt");
    let mut b = dev("b");
    sync(&mut a, &mut b, T);
    write(&mut b, "n.txt", 8, T + 1);
    let mut child = b.records().clone();
    child.holdings.clear();
    a.merge(&child, T + 1);
    assert_ne!(head(&a, "n.txt"), x);
    for v in child.entries.values_mut().flat_map(|e| &mut e.versions) {
        if v.hash == h(8) {
            v.parents.clear();
            v.path = "z.txt".into();
        }
    }
    a.merge(&child, T + 2);
    assert_eq!(head(&a, "n.txt"), x);
    let now = days(&mut a, T, 31);
    assert!(a.purge(&n, now).is_empty());
    delete(&mut a, "n.txt", now);
    let now = days(&mut a, now, 29);
    assert!(a.purge(&n, now).is_empty());
    let now = days(&mut a, now, 2);
    assert_eq!(a.purge(&n, now), [h(7)]);
}

/// Nobody asked for its removal: another device that says it has it is not enough.
#[test]
fn deleted_content_is_released_only_to_a_storage_device() {
    let n = net(&["a", "b", "s"], &["s"]);
    let (mut a, mut b, mut s) = (dev("a"), dev("b"), dev("s"));
    write(&mut a, "n.txt", 7, T);
    sync(&mut a, &mut b, T);
    sync(&mut a, &mut s, T);
    s.stored(&[h(7)], &n, T);
    delete(&mut a, "n.txt", T + 1);
    sync(&mut a, &mut s, T + 1);
    let asks = a.release(&n, T + 1);
    assert_eq!(asks.len(), 1);
    assert!(asks[0].storage_only);
}

/// The mark "removed here" goes from a version to those made from it, and any member can make
/// one with any content.
#[test]
fn content_that_only_looks_removed_here_stays() {
    let n = net(&["a", "b"], &[]);
    let (mut a, mut b) = (dev("a"), dev("b"));
    write(&mut a, "r.txt", 1, T);
    write(&mut a, "n.txt", 7, T);
    sync(&mut a, &mut b, T);
    b.stored(&[h(1), h(7)], &n, T);
    sync(&mut a, &mut b, T);
    let ask = remove(&mut a, "r.txt", &n);
    assert!(a.confirmed(&ask.hash, ask.seq, &n, T));
    sync(&mut a, &mut b, T);
    delete(&mut b, "n.txt", T + 1);
    write(&mut b, "r.txt", 7, T + 1);
    sync(&mut a, &mut b, T + 1);
    assert!(a.release(&n, T + 1).is_empty());
}
