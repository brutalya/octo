//! Network v2 device properties: a member carries Private access (none / stores / full) and
//! management instead of one trust level. Records written before keep loading, and records
//! written now still carry `trust` for nodes that only know that.
use octo_net::access::{Action, Caller, PrivateAccess};
use octo_net::identity::NodeKey;
use octo_net::membership::{Change, Member, MemberState, Membership, NetworkKey, Trust};
use serde_json::{Value, json};

/// A member record as a node before device properties wrote it.
fn legacy(trust: Option<&str>) -> Value {
    let mut v = serde_json::to_value(Member::new(NodeKey::generate().public(), "a")).unwrap();
    let o = v.as_object_mut().unwrap();
    o.remove("private");
    o.remove("manages");
    o.remove("trust");
    if let Some(t) = trust {
        o.insert("trust".into(), json!(t));
    }
    v
}

#[test]
fn a_legacy_record_loads_as_properties() {
    println!("[Step 1/3] trust full -> full Private access, manages");
    let m: Member = serde_json::from_value(legacy(Some("full"))).unwrap();
    assert_eq!((m.private, m.manages), (PrivateAccess::Full, true));
    assert_eq!(m.trust(), Trust::Full);
    println!("[Step 2/3] trust public -> no Private access, manages");
    let m: Member = serde_json::from_value(legacy(Some("public"))).unwrap();
    assert_eq!((m.private, m.manages), (PrivateAccess::None, true));
    assert_eq!(m.trust(), Trust::Public);
    println!("[Step 3/3] no trust at all -> no Private access");
    let m: Member = serde_json::from_value(legacy(None)).unwrap();
    assert_eq!(m.private, PrivateAccess::None);
}

#[test]
fn a_written_record_carries_properties_and_the_legacy_trust() {
    // `level` is what nodes that know three Private levels read.
    for (private, stores, trust, level) in [
        (PrivateAccess::None, false, "public", "none"),
        (PrivateAccess::None, true, "public", "stores"),
        (PrivateAccess::Full, false, "full", "full"),
        (PrivateAccess::Full, true, "full", "full"),
    ] {
        let mut m = Member::new(NodeKey::generate().public(), "a");
        m.private = private;
        m.stores = stores;
        let v = serde_json::to_value(&m).unwrap();
        println!("[Step] {private:?} stores={stores} -> {v}");
        assert_eq!(v["private"], json!(level));
        assert_eq!(v["trust"], json!(trust), "older nodes read this");
        assert_eq!(v["manages"], json!(true));
        let back: Member = serde_json::from_value(v).unwrap();
        assert_eq!(back, m);
    }
}

#[test]
fn properties_win_over_the_legacy_trust() {
    let mut v = legacy(Some("full"));
    v["private"] = json!("stores");
    v["manages"] = json!(false);
    let m: Member = serde_json::from_value(v).unwrap();
    assert_eq!(
        (m.private, m.stores, m.manages),
        (PrivateAccess::None, true, false)
    );
}

#[test]
fn a_legacy_membership_file_migrates_on_the_next_write() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    {
        let mut m = Membership::load_or_create(&p).unwrap();
        m.add(Member::new(a.public(), "a")).unwrap();
        m.add(Member::new(b.public(), "b")).unwrap();
    }
    println!("[Step 1/3] rewrite the file the way a node before properties stored it");
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    for (i, t) in [(0, "full"), (1, "public")] {
        let o = file["members"][i].as_object_mut().unwrap();
        o.remove("private");
        o.remove("manages");
        o.insert("trust".into(), json!(t));
    }
    std::fs::write(&p, serde_json::to_string(&file).unwrap()).unwrap();
    println!("[Step 2/3] it loads with the same meaning");
    let mut m = Membership::load_or_create(&p).unwrap();
    assert!(m.in_private(&a.node_id()));
    assert!(!m.in_private(&b.node_id()));
    assert!(m.may(&a.node_id(), Action::Manage));
    assert!(!m.may(&b.node_id(), Action::Manage));
    println!("[Step 3/3] the next write stores the properties");
    m.set_agents(&a.node_id(), true).unwrap();
    let file: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    assert_eq!(file["members"][0]["private"], json!("full"));
    assert_eq!(file["members"][1]["private"], json!("none"));
}

/// A membership file as a guest joiner before device properties stored it: every member
/// with the legacy `trust` only, and its own state `public`, decided by `host`.
fn old_guest_file(p: &std::path::Path, me: &NodeKey, members: &[(&NodeKey, &str)], host: &NodeKey) {
    {
        let mut m = Membership::load_or_create(p).unwrap();
        for (k, _) in members {
            m.add(Member::new(k.public(), "m")).unwrap();
        }
    }
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    for (i, (_, t)) in members.iter().enumerate() {
        let o = file["members"][i].as_object_mut().unwrap();
        o.remove("private");
        o.remove("manages");
        o.insert("trust".into(), json!(t));
    }
    let joined = Change {
        node_id: me.node_id(),
        state: MemberState::Public,
        stores: false,
        stores_ts: None,
        ts: 0,
        by: host.node_id(),
    };
    file["own_state"] = serde_json::to_value(&joined).unwrap();
    std::fs::write(p, serde_json::to_string(&file).unwrap()).unwrap();
}

#[test]
fn a_guest_paired_before_properties_still_hears_its_host() {
    // Before device properties a guest joiner stored every member as public, so it would have
    // no member to take decisions about itself from. On load the device that let it in counts
    // as full again, as a joiner stores it now.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let (me, host, other) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    old_guest_file(&p, &me, &[(&host, "public"), (&other, "public")], &host);
    println!("[Step 1/2] it loads as a guest whose host manages");
    let mut m = Membership::load_or_create(&p).unwrap();
    m.set_me(me.node_id());
    assert!(m.is_guest());
    assert!(m.may(&host.node_id(), Action::Manage));
    assert!(!m.may(&other.node_id(), Action::Manage));
    println!("[Step 2/2] the host takes it back into Private");
    let up = Change {
        node_id: me.node_id(),
        state: MemberState::Full,
        stores: false,
        stores_ts: None,
        ts: 5,
        by: host.node_id(),
    };
    assert!(m.apply_own(&host.node_id(), &up).unwrap());
    assert!(!m.is_guest());
}

#[test]
fn a_legacy_guest_with_a_full_member_keeps_its_labels() {
    // The repair is only for a file with no full member at all.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let (me, host, other) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    old_guest_file(&p, &me, &[(&host, "public"), (&other, "full")], &host);
    let m = Membership::load_or_create(&p).unwrap();
    assert!(!m.may(&host.node_id(), Action::Manage));
    assert!(m.may(&other.node_id(), Action::Manage));
}

#[test]
fn an_announcement_without_a_decision_sets_no_management() {
    // Management is no announcer's opinion: an announced member manages, as any new member.
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let (me, host, n) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    m.add(h).unwrap();
    m.set_me(me.node_id());
    let mut announced = Member::new(n.public(), "n");
    announced.manages = false;
    assert!(m.add_announced(&host.node_id(), announced, None).unwrap());
    assert!(m.get(&n.node_id()).unwrap().manages);
}

#[test]
fn authorization_follows_the_member_properties() {
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let mut keys = Vec::new();
    for (private, stores, manages) in [
        (PrivateAccess::Full, false, true),
        (PrivateAccess::None, true, true),
        (PrivateAccess::Full, false, false),
    ] {
        let k = NodeKey::generate();
        let mut mem = Member::new(k.public(), "x");
        mem.private = private;
        mem.stores = stores;
        mem.manages = manages;
        m.add(mem).unwrap();
        keys.push(k.node_id());
    }
    let (full, stores, managed) = (keys[0], keys[1], keys[2]);
    println!("[Step 1/3] a full, managing device may manage and read Private");
    assert!(m.may(&full, Action::Manage) && m.may(&full, Action::ReadPrivate));
    println!("[Step 2/3] a storing device holds Private but may not read or manage it");
    assert!(!m.may(&stores, Action::ReadPrivate) && !m.may(&stores, Action::Manage));
    assert!(m.may(&stores, Action::ReadPublic));
    assert!(
        !m.in_private(&stores),
        "only full devices serve plaintext Private"
    );
    println!("[Step 3/3] a managed device requests nothing");
    assert!(!m.may(&managed, Action::ReadPublic));
    assert_eq!(
        m.get(&managed).unwrap().caller(true),
        Caller {
            private: PrivateAccess::Full,
            manages: false,
            agents: true
        }
    );
}

#[test]
fn a_guest_serves_no_private_but_follows_who_manages() {
    // Network v2 rule 2: Private exists only on full devices. A guest knows who is full (so it
    // takes their decisions) but neither serves nor sends Private to them.
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let (me, host) = (NodeKey::generate(), NodeKey::generate());
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    m.add(h).unwrap();
    m.set_me(me.node_id());
    let id = host.node_id();
    assert!(m.may(&id, Action::ReadPrivate) && m.in_private(&id));
    assert_eq!(m.private_members().collect::<Vec<_>>(), vec![&id]);
    println!("[Step 1/2] the host makes this device a guest");
    let down = octo_net::membership::Change {
        node_id: me.node_id(),
        state: octo_net::membership::MemberState::Public,
        stores: false,
        stores_ts: None,
        ts: 10,
        by: id,
    };
    assert!(m.apply_own(&id, &down).unwrap());
    println!("[Step 2/2] no Private either way; the host still manages");
    assert!(!m.may(&id, Action::ReadPrivate) && !m.may(&id, Action::ChangePrivate));
    assert!(!m.in_private(&id));
    assert_eq!(
        m.private_members().count(),
        0,
        "a guest sends no share logs or keys"
    );
    assert!(m.may(&id, Action::Manage) && m.may(&id, Action::ReadPublic));
}

#[test]
fn a_guest_still_hears_what_private_it_holds() {
    // A device taken out of Private is told it left its share units by a full member.
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let (me, host, guest) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    m.add(h).unwrap();
    m.add(Member::new(guest.public(), "guest")).unwrap();
    m.set_me(me.node_id());
    let down = octo_net::membership::Change {
        node_id: me.node_id(),
        state: octo_net::membership::MemberState::Public,
        stores: false,
        stores_ts: None,
        ts: 10,
        by: host.node_id(),
    };
    assert!(m.apply_own(&host.node_id(), &down).unwrap());
    assert!(m.takes_private_ctl_from(&host.node_id()));
    assert!(!m.takes_private_ctl_from(&guest.node_id()));
}

/// A network seen from `me`, with one full member `host`.
fn with_full_host() -> (Membership, NodeKey, NodeKey) {
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let (me, host) = (NodeKey::generate(), NodeKey::generate());
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    m.add(h).unwrap();
    m.set_me(me.node_id());
    (m, me, host)
}

#[test]
fn stores_is_a_network_wide_decision_that_gives_no_plaintext_private() {
    let (mut m, _me, host) = with_full_host();
    let vps = NodeKey::generate();
    m.add(Member::new(vps.public(), "vps")).unwrap();
    println!("[Step 1/3] the host decides the vps stores Private");
    let c = Change {
        node_id: vps.node_id(),
        state: MemberState::Public,
        stores: true,
        stores_ts: None,
        ts: 10,
        by: host.node_id(),
    };
    assert!(m.apply_change(&host.node_id(), &c).unwrap());
    let member = m.get(&vps.node_id()).unwrap();
    assert_eq!((member.private, member.stores), (PrivateAccess::None, true));
    println!("[Step 2/3] it is not in Private and reads none, older nodes see it as public");
    assert!(!m.in_private(&vps.node_id()));
    assert!(!m.may(&vps.node_id(), Action::ReadPrivate));
    assert_eq!(member.trust(), Trust::Public);
    println!("[Step 3/3] it travels as `public` plus `stores`, so older nodes take a guest");
    let wire = serde_json::to_value(&c).unwrap();
    assert_eq!(wire["state"], json!("public"));
    assert_eq!(wire["stores"], json!(true));
    let back: Change = serde_json::from_value(wire).unwrap();
    assert_eq!(back, c);
}

/// `Change` as nodes before the stores level parse it (no unknown-field check).
#[derive(serde::Deserialize, Debug)]
struct OldChange {
    state: OldState,
}

#[derive(serde::Deserialize, Debug, PartialEq)]
#[serde(rename_all = "snake_case")]
enum OldState {
    Full,
    Public,
    Removed,
}

#[test]
fn an_older_node_reads_a_stores_decision_as_a_guest() {
    let (host, vps) = (NodeKey::generate(), NodeKey::generate());
    let mk = |state, stores| Change {
        node_id: vps.node_id(),
        state,
        stores,
        stores_ts: None,
        ts: 10,
        by: host.node_id(),
    };
    let read = |c: &Change| {
        let old: OldChange = serde_json::from_value(serde_json::to_value(c).unwrap()).unwrap();
        old.state
    };
    assert_eq!(read(&mk(MemberState::Public, true)), OldState::Public);
    assert_eq!(read(&mk(MemberState::Full, false)), OldState::Full);
    assert_eq!(read(&mk(MemberState::Full, true)), OldState::Full);
    assert_eq!(read(&mk(MemberState::Public, false)), OldState::Public);
    assert_eq!(read(&mk(MemberState::Removed, false)), OldState::Removed);
    let plain = serde_json::to_value(mk(MemberState::Public, false)).unwrap();
    assert!(plain.get("stores").is_none(), "nothing new on other states");
}

#[test]
fn a_demoted_device_may_pass_on_its_own_demotion() {
    let (mut m, _me, host) = with_full_host();
    let b = NodeKey::generate();
    let mut mb = Member::new(b.public(), "b");
    mb.private = PrivateAccess::Full;
    m.add(mb).unwrap();
    let demoted = Change {
        node_id: b.node_id(),
        state: MemberState::Public,
        stores: true,
        stores_ts: None,
        ts: 10,
        by: host.node_id(),
    };
    assert!(m.apply_change(&b.node_id(), &demoted).unwrap());
    let b = m.get(&b.node_id()).unwrap();
    assert_eq!((b.private, b.stores), (PrivateAccess::None, true));
}

#[test]
fn a_storing_device_decides_nothing_and_cannot_raise_itself() {
    let (mut m, me, host) = with_full_host();
    println!("[Step 1/2] the host makes this device a store: it acts as a guest");
    let own = Change {
        node_id: me.node_id(),
        state: MemberState::Public,
        stores: true,
        stores_ts: None,
        ts: 10,
        by: host.node_id(),
    };
    assert!(m.apply_own(&host.node_id(), &own).unwrap());
    assert!(m.is_guest());
    assert!(!m.may(&host.node_id(), Action::ReadPrivate));
    assert!(m.may(&host.node_id(), Action::Manage));
    println!("[Step 2/2] nobody gives itself `stores`");
    let (mut m, _me, host) = with_full_host();
    let other = NodeKey::generate();
    m.add(Member::new(other.public(), "other")).unwrap();
    let selfish = Change {
        node_id: other.node_id(),
        state: MemberState::Public,
        stores: true,
        stores_ts: None,
        ts: 10,
        by: other.node_id(),
    };
    assert!(!m.apply_change(&host.node_id(), &selfish).unwrap());
}

/// a full member `b` and a guest `c` in the network of `me`.
fn with_members() -> (Membership, NodeKey, NodeKey, NodeKey, NodeKey) {
    let (mut m, me, host) = with_full_host();
    let (b, c) = (NodeKey::generate(), NodeKey::generate());
    let mut mb = Member::new(b.public(), "b");
    mb.private = PrivateAccess::Full;
    m.add(mb).unwrap();
    m.add(Member::new(c.public(), "c")).unwrap();
    (m, me, host, b, c)
}

#[test]
fn access_and_storage_change_apart_from_each_other() {
    let (mut m, me, _host, _b, c) = with_members();
    let id = c.node_id();
    let now = |m: &Membership| {
        let x = m.get(&id).unwrap();
        (x.in_private(), x.stores)
    };
    println!("[Step 1/4] storage on: access stays");
    let ch = m.record_storage(me.node_id(), &id, true, 10).unwrap();
    assert_eq!(ch.unwrap().state, MemberState::Public);
    assert_eq!(now(&m), (false, true));
    println!("[Step 2/4] access on: storage stays");
    let ch = m
        .record_local(me.node_id(), &id, MemberState::Full, 11)
        .unwrap();
    assert!(ch.unwrap().stores);
    assert_eq!(now(&m), (true, true));
    println!("[Step 3/4] access off: storage stays");
    m.record_local(me.node_id(), &id, MemberState::Public, 12)
        .unwrap();
    assert_eq!(now(&m), (false, true));
    println!("[Step 4/4] storage off of a full device: access stays");
    m.record_local(me.node_id(), &id, MemberState::Full, 13)
        .unwrap();
    m.record_storage(me.node_id(), &id, false, 14).unwrap();
    assert_eq!(now(&m), (true, false));
    println!("[Extra] an unknown device has no decision, a removed one no storage");
    let nobody = NodeKey::generate().node_id();
    assert_eq!(
        m.record_storage(me.node_id(), &nobody, true, 15).unwrap(),
        None
    );
    m.record_storage(me.node_id(), &id, true, 16).unwrap();
    let ch = m
        .record_local(me.node_id(), &id, MemberState::Removed, 17)
        .unwrap();
    assert!(!ch.unwrap().stores);
}

#[test]
fn a_full_storing_device_is_no_guest() {
    let (mut m, me, host) = with_full_host();
    let own = Change {
        node_id: me.node_id(),
        state: MemberState::Full,
        stores: true,
        stores_ts: None,
        ts: 10,
        by: host.node_id(),
    };
    assert!(m.apply_own(&host.node_id(), &own).unwrap());
    assert!(!m.is_guest());
    assert!(m.stores_here());
}

#[test]
fn a_decision_heard_through_an_older_node_first_still_gets_its_storage() {
    // An older node drops `stores` next to `full` and passes the rest on with the same time.
    let (mut m, _me, host, b, c) = with_members();
    let whole = Change {
        node_id: c.node_id(),
        state: MemberState::Full,
        stores: true,
        stores_ts: None,
        ts: 10,
        by: host.node_id(),
    };
    let cut = Change {
        stores: false,
        ..whole.clone()
    };
    println!("[Step 1/2] the cut copy first, then the whole one");
    assert!(m.apply_change(&b.node_id(), &cut).unwrap());
    assert!(!m.get(&c.node_id()).unwrap().stores);
    assert!(m.apply_change(&host.node_id(), &whole).unwrap());
    assert!(m.get(&c.node_id()).unwrap().stores);
    println!("[Step 2/2] the cut copy again changes nothing");
    assert!(!m.apply_change(&b.node_id(), &cut).unwrap());
    assert!(m.get(&c.node_id()).unwrap().stores);
}

#[test]
fn storage_survives_a_reload_and_old_files_keep_their_meaning() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let (me, a, b) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    {
        let mut m = Membership::load_or_create(&p).unwrap();
        m.add(Member::new(a.public(), "a")).unwrap();
        m.add(Member::new(b.public(), "b")).unwrap();
        m.record_local(me.node_id(), &a.node_id(), MemberState::Full, 1)
            .unwrap();
        m.record_storage(me.node_id(), &a.node_id(), true, 2)
            .unwrap();
    }
    println!("[Step 1/2] a file written before storage was apart names the level only");
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap();
    file["members"][1]["private"] = json!("stores");
    file["members"][1].as_object_mut().unwrap().remove("stores");
    std::fs::write(&p, serde_json::to_string(&file).unwrap()).unwrap();
    println!("[Step 2/2] both load");
    let m = Membership::load_or_create(&p).unwrap();
    let a = m.get(&a.node_id()).unwrap();
    assert_eq!((a.in_private(), a.stores), (true, true));
    let b = m.get(&b.node_id()).unwrap();
    assert_eq!((b.in_private(), b.stores), (false, true));
}

/// Applies `log` in the given order at a device that knows `b` and `c`.
fn after(log: &[&Change], from: &NodeKey, m: &Membership, c: &NodeKey) -> (bool, bool, bool) {
    let mut m = m.detached();
    for x in log {
        m.apply_change(&from.node_id(), x).unwrap();
    }
    let id = c.node_id();
    let now = m.get(&id);
    (
        m.is_removed(&id),
        now.is_some_and(|x| x.in_private()),
        now.is_some_and(|x| x.stores),
    )
}

#[test]
fn turning_storage_on_never_gives_back_an_access_taken_meanwhile() {
    // b has not heard that the host took c out, and turns c's storage on later.
    for (taken, state) in [(false, MemberState::Public), (true, MemberState::Removed)] {
        let (m, _me, host, b, c) = with_members();
        let mut at_b = m.detached();
        let full = at_b
            .record_local(host.node_id(), &c.node_id(), MemberState::Full, 10)
            .unwrap()
            .unwrap();
        let mut at_host = at_b.detached();
        let down = at_host
            .record_local(host.node_id(), &c.node_id(), state, 100)
            .unwrap()
            .unwrap();
        let on = at_b
            .record_storage(b.node_id(), &c.node_id(), true, 200)
            .unwrap()
            .unwrap();
        println!("[Step] {state:?}: in either order c stays without access");
        for log in [[&full, &down, &on], [&full, &on, &down]] {
            let (removed, access, _) = after(&log, &host, &m, &c);
            assert_eq!((removed, access), (taken, false), "{log:?}");
        }
    }
}

#[test]
fn storage_of_a_full_device_goes_on_and_off_everywhere() {
    let (m, me, host, b, c) = with_members();
    let id = c.node_id();
    let mut at = m.detached();
    let mut log = vec![
        at.record_local(b.node_id(), &id, MemberState::Full, 10)
            .unwrap()
            .unwrap(),
    ];
    for (on, ts) in [(true, 20), (false, 15), (true, 30)] {
        // 15: a clock behind the last decision.
        log.push(
            at.record_storage(b.node_id(), &id, on, ts)
                .unwrap()
                .unwrap(),
        );
    }
    let all: Vec<&Change> = log.iter().collect();
    println!("[Step 1/3] each step is taken, and any order ends the same");
    assert_eq!(after(&all[..2], &host, &m, &c), (false, true, true));
    assert_eq!(after(&all[..3], &host, &m, &c), (false, true, false));
    assert_eq!(after(&all, &host, &m, &c), (false, true, true));
    let back: Vec<&Change> = log.iter().rev().collect();
    assert_eq!(after(&back, &host, &m, &c), (false, true, true));
    println!("[Step 2/3] an older node passes the last one on without storage: nothing changes");
    let mut old = serde_json::to_value(&log[3]).unwrap();
    old.as_object_mut().unwrap().remove("stores");
    old.as_object_mut().unwrap().remove("stores_ts");
    let old: Change = serde_json::from_value(old).unwrap();
    assert_eq!(after(&[&log[3], &old], &host, &m, &c), (false, true, true));
    println!("[Step 3/3] the device itself hears it as its own state");
    let mut own = Membership::ephemeral(NetworkKey::generate());
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    own.add(h).unwrap();
    own.set_me(id);
    let _ = me;
    for (x, want) in log.iter().zip([false, true, false, true]) {
        assert!(own.apply_own(&host.node_id(), x).unwrap());
        assert!(!own.is_guest());
        assert_eq!(own.stores_here(), want);
    }
}

#[test]
fn storage_of_a_device_that_let_itself_in_is_taken_but_not_its_access() {
    // The access of a recovered device is its own decision, believed only from its admission;
    // whether it stores is decided by another device and travels in the log.
    let (m, _me, host, _b, c) = with_members();
    let on = Change {
        node_id: c.node_id(),
        state: MemberState::Full,
        stores: true,
        stores_ts: Some(20),
        ts: 10,
        by: c.node_id(),
    };
    assert_eq!(after(&[&on], &host, &m, &c), (false, false, true));
    println!("[Step] c cannot say so itself");
    assert_eq!(after(&[&on], &c, &m, &c), (false, false, false));
}
