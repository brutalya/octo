//! Single rules of the file engine; `file_engine_sim.rs` checks them together.
use octo_core::files::engine::{
    DAY_MS, Engine, EngineError, NameRules, Net, Records, Removal, Scan, Storage, items,
    local_paths, new_id,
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

fn write(e: &mut Engine, path: &str, content: u8, now: u64) {
    e.write(path, &h(content), 1, 0, &new_id(), now).unwrap();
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
    a.delete("n.txt", T + 70).unwrap();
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
    a.delete("n.txt", T + 10).unwrap();
    sync(&mut a, &mut b, T + 20);
    assert_eq!(items(a.records())[0].hash, h(2));
    // deleted again, now knowing of the edit; the record holds against a late device
    a.delete("n.txt", T + 30).unwrap();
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
    a.delete("n.txt", T + 5).unwrap();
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
    a.delete("n.txt", T).unwrap();
    assert!(a.purge(&n, T + 3650 * DAY_MS).is_empty());
    let now = days(&mut a, T + 3650 * DAY_MS, 28);
    assert!(a.purge(&n, now).is_empty());
    assert_eq!(a.recently_deleted().len(), 1);
    assert_eq!(a.purge(&n, now + DAY_MS), [h(1)]);
    assert!(a.recently_deleted().is_empty());
}

#[test]
fn content_that_is_used_again_is_not_purged() {
    let mut a = dev("a");
    let n = net(&["a"], &[]);
    write(&mut a, "n.txt", 1, T);
    a.delete("n.txt", T).unwrap();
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
    let Removal::Ask(ask) = a.remove("n.txt", &n, T).unwrap() else {
        panic!("nothing asked");
    };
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
    b.get("n.txt", T).unwrap();
    b.stored(&h(1), &n, T);
    sync(&mut a, &mut b, T);
    let Removal::Ask(ask) = a.remove("n.txt", &n, T).unwrap() else {
        panic!("nothing asked");
    };
    assert!(b.confirm(&ask, true, T));
    // b promised to keep it until it sees that a is done
    assert_eq!(b.remove("n.txt", &n, T), Err(EngineError::Promised));
    assert!(a.confirmed(&ask.hash, ask.seq, &n, T));
    assert!(!a.list(&n)[0].here);
    sync(&mut a, &mut b, T);
    // now b may ask, and a, without the content, does not confirm
    let Removal::Ask(ask) = b.remove("n.txt", &n, T).unwrap() else {
        panic!("nothing asked");
    };
    assert!(!a.confirm(&ask, false, T));
}

#[test]
fn a_holder_that_does_not_know_a_version_does_not_confirm() {
    let (mut a, mut b) = (dev("a"), dev("b"));
    let n = net(&["a", "b"], &[]);
    write(&mut a, "n.txt", 1, T);
    sync(&mut a, &mut b, T);
    b.stored(&h(1), &n, T);
    b.delete("n.txt", T).unwrap();
    a.rename("n.txt", "m.txt", T).unwrap();
    let Removal::Ask(ask) = a.remove("m.txt", &n, T).unwrap() else {
        panic!("nothing asked");
    };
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
        assert_eq!(a.remove("n.txt", &n, T), Err(EngineError::Stopped));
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
    b.get("n.txt", T).unwrap();
    assert_eq!(b.fetches(&n)[0].from, ["a"]);
    b.stored(&h(1), &n, T);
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
    b.stored(&h(2), &n, T + 4);
    assert_eq!(b.purge(&none, T + 5), [h(1)]);
    // removed here: auto-sync does not bring it or its updates back
    b.set_autosync(true);
    sync(&mut a, &mut b, T + 6);
    let Removal::Ask(ask) = b.remove("n.txt", &n, T + 6).unwrap() else {
        panic!("nothing asked");
    };
    assert!(a.confirm(&ask, true, T + 6));
    assert!(b.confirmed(&ask.hash, ask.seq, &n, T + 6));
    write(&mut a, "n.txt", 3, T + 7);
    sync(&mut a, &mut b, T + 8);
    assert!(b.fetches(&n).is_empty());
}

#[test]
fn restore_brings_back_deleted_files_and_old_versions() {
    let mut a = dev("a");
    write(&mut a, "n.txt", 1, T);
    write(&mut a, "n.txt", 2, T + 1);
    let old = a.history("n.txt").unwrap();
    assert_eq!(old.len(), 1);
    a.restore(&old[0], T + 2).unwrap();
    assert_eq!(items(a.records())[0].hash, h(1));
    assert_eq!(a.history("n.txt").unwrap().len(), 2);
    a.delete("n.txt", T + 3).unwrap();
    let gone = a.recently_deleted();
    assert_eq!(gone.len(), 1);
    a.restore(&gone[0], T + 4).unwrap();
    assert_eq!(paths(&a), ["n.txt"]);
    // not without the content
    let mut b = dev("b");
    a.delete("n.txt", T + 5).unwrap();
    b.merge(a.records(), T + 5);
    assert_eq!(b.restore(&gone[0], T + 6), Err(EngineError::NotHere));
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
    assert_eq!(a.write("x", &h(3), 1, 0, &id, T), Err(EngineError::Taken));
    assert_eq!(
        a.write("x/y.txt/z", &h(3), 1, 0, &id, T),
        Err(EngineError::Taken)
    );
    assert_eq!(a.rename("x", "x/z", T), Err(EngineError::Taken));
    // a folder moves and is deleted with everything in it
    a.rename("x", "docs/z", T).unwrap();
    // the path is free again: the file is back under its own name
    assert_eq!(paths(&a), ["docs/z/y.txt", "x"]);
    a.delete("docs", T).unwrap();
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
    a.write(&long, &h(1), 1, 0, &new_id(), T + 9).unwrap();
    b.write(&long, &h(2), 1, 0, &new_id(), T).unwrap();
    a.write("n", &h(1), 1, 0, &new_id(), T + 9).unwrap();
    b.write("n", &h(2), 1, 0, &new_id(), T).unwrap();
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
    s.stored(&h(1));
    s.stored(&h(9));
    s.put_records("a", a.rev(), vec![1]);
    a.delete("n.txt", T).unwrap();
    days(&mut a, T, 31);
    assert_eq!(a.purgeable(&s, &n), [h(1)], "never what no record mentions");
    let seen = s.rev();
    assert!(s.put_records("b", 1, vec![2]));
    assert!(s.purge(&[h(1)], seen).is_err());
    assert_eq!(s.purge(&[h(1)], s.rev()).unwrap(), [h(1)]);
    // it confirms only for records it has
    assert!(!s.confirm(&h(9), "a", a.rev(), true));
    s.put_records("a", a.rev(), vec![1]);
    assert!(s.confirm(&h(9), "a", a.rev(), true));
    assert!(!s.confirm(&h(9), "a", a.rev(), false));
}

#[test]
fn a_storage_device_gets_what_only_another_one_has() {
    let mut a = dev("a");
    let n = net(&["a", "box1", "box2"], &["box1", "box2"]);
    write(&mut a, "n.txt", 1, T);
    let (mut s1, s2) = (Storage::new("box1"), Storage::new("box2"));
    s1.stored(&h(1));
    s1.put_records("a", a.rev(), vec![]);
    a.merge_holding(&s1.holding(), T);
    let Removal::Ask(ask) = a.remove("n.txt", &n, T).unwrap() else {
        panic!("nothing asked");
    };
    assert!(a.confirmed(&ask.hash, ask.seq, &n, T));
    assert_eq!(a.to_store(&s2, &n)[0].from, ["box1"]);
}

#[test]
fn old_versions_go_from_a_device_once_a_storage_device_has_them() {
    let mut a = dev("a");
    let n = net(&["a", "box"], &["box"]);
    let mut s = Storage::new("box");
    write(&mut a, "n.txt", 1, T);
    write(&mut a, "n.txt", 2, T);
    assert!(a.release(&n, T).is_empty(), "nobody else has it");
    s.stored(&h(1));
    s.stored(&h(2));
    a.merge_holding(&s.holding(), T);
    let asks = a.release(&n, T);
    // the current version stays: nobody removed it here
    assert_eq!(asks.len(), 1);
    assert_eq!(asks[0].hash, h(1));
    // asked once
    assert!(a.release(&n, T).is_empty());
    s.put_records("a", asks[0].rev, vec![]);
    assert!(s.confirm(&asks[0].hash, "a", asks[0].rev, true));
    assert!(a.confirmed(&asks[0].hash, asks[0].seq, &n, T));
    assert!(a.list(&n)[0].here);
}
