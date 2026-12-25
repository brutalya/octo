//! Network-wide trust: change records, ordering, validation and tombstones.
use octo_net::identity::{NodeId, NodeKey};
use octo_net::membership::{Change, Member, MemberState, Membership, NetworkKey, Trust};
use octo_net::pairing::{
    announcement, announcement_with, handle_control, log_messages, name_message, removed_message,
    state_message,
};
use octo_net::session::{Handled, Sessions};

/// A membership with members `a` (full), `b` (full) and `c` (public). Returns it with the keys.
fn network(path: Option<&std::path::Path>) -> (Membership, NodeKey, NodeKey, NodeKey) {
    let (a, b, c) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let mut m = match path {
        Some(p) => Membership::load_or_create(p).unwrap(),
        None => Membership::ephemeral(NetworkKey::generate()),
    };
    for (k, name, trust) in [
        (&a, "a", Trust::Full),
        (&b, "b", Trust::Full),
        (&c, "c", Trust::Public),
    ] {
        let mut mem = Member::new(k.public(), name);
        mem.set_trust(trust);
        m.add(mem).unwrap();
    }
    (m, a, b, c)
}

fn change(target: &NodeId, state: MemberState, ts: u64, by: &NodeId) -> Change {
    Change {
        node_id: *target,
        state,
        stores: false,
        stores_ts: None,
        ts,
        by: *by,
    }
}

#[test]
fn local_change_sets_trust_is_recorded_and_persisted() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let (mut m, _a, b, _c) = network(Some(&p));
    let me = NodeKey::generate().node_id();
    println!("[Step 1/3] downgrade b locally");
    let ch = m
        .record_local(me, &b.node_id(), MemberState::Public, 1_000)
        .unwrap()
        .expect("b is a member");
    assert_eq!(
        (ch.node_id, ch.state, ch.ts, ch.by),
        (b.node_id(), MemberState::Public, 1_000, me)
    );
    assert_eq!(m.trust_of(&b.node_id()), Some(Trust::Public));
    println!("[Step 2/3] reload from disk");
    let again = Membership::load_or_create(&p).unwrap();
    assert_eq!(again.trust_of(&b.node_id()), Some(Trust::Public));
    assert_eq!(again.change_of(&b.node_id()), Some(&ch));
    println!("[Step 3/3] unknown target records nothing");
    let stranger = NodeKey::generate().node_id();
    assert!(
        m.record_local(me, &stranger, MemberState::Public, 2_000)
            .unwrap()
            .is_none()
    );
    assert!(m.change_of(&stranger).is_none());
}

#[test]
fn a_local_change_always_wins_over_the_record_it_replaces() {
    let (mut m, a, b, _c) = network(None);
    // A full member's clock runs ahead: its change is far in the future.
    let future = change(&b.node_id(), MemberState::Public, 9_000_000, &a.node_id());
    assert!(m.apply_change(&a.node_id(), &future).unwrap());
    let me = NodeKey::generate().node_id();
    let ch = m
        .record_local(me, &b.node_id(), MemberState::Full, 1_000)
        .unwrap()
        .unwrap();
    assert!(
        ch.ts > future.ts,
        "local change must sort after the one it replaces"
    );
    assert_eq!(m.trust_of(&b.node_id()), Some(Trust::Full));
}

#[test]
fn last_writer_wins_by_timestamp_then_origin_and_replays_are_ignored() {
    let (mut m, a, b, c) = network(None);
    let (ida, idb, idc) = (a.node_id(), b.node_id(), c.node_id());
    println!("[Step 1/4] a downgrades b at ts 100");
    let first = change(&idb, MemberState::Public, 100, &ida);
    assert!(m.apply_change(&ida, &first).unwrap());
    assert_eq!(m.trust_of(&idb), Some(Trust::Public));
    println!("[Step 2/4] the same message again (replay) changes nothing");
    assert!(!m.apply_change(&ida, &first).unwrap());
    println!("[Step 3/4] an older change is ignored");
    let older = change(&idb, MemberState::Full, 99, &ida);
    assert!(!m.apply_change(&ida, &older).unwrap());
    assert_eq!(m.trust_of(&idb), Some(Trust::Public));
    println!("[Step 4/4] same timestamp: the larger origin id wins, in any order");
    let (lo, hi) = if ida < idb { (ida, idb) } else { (idb, ida) };
    let tie_lo = change(&idc, MemberState::Full, 100, &lo);
    let tie_hi = change(&idc, MemberState::Removed, 100, &hi);
    let mut m2 = m.clone();
    assert!(m.apply_change(&ida, &tie_lo).unwrap());
    assert!(m.apply_change(&ida, &tie_hi).unwrap());
    assert!(!m.apply_change(&ida, &tie_lo).unwrap());
    assert!(m2.apply_change(&ida, &tie_hi).unwrap());
    assert!(!m2.apply_change(&ida, &tie_lo).unwrap());
    assert_eq!(m.change_of(&idc), m2.change_of(&idc));
    assert!(m.is_removed(&idc) && m2.is_removed(&idc));
}

#[test]
fn only_full_members_may_send_changes() {
    let (mut m, a, b, c) = network(None);
    let stranger = NodeKey::generate().node_id();
    let ch = change(&b.node_id(), MemberState::Public, 100, &c.node_id());
    println!("[Step 1/2] from a public member: ignored");
    assert!(!m.apply_change(&c.node_id(), &ch).unwrap());
    assert!(!m.apply_change(&stranger, &ch).unwrap());
    assert_eq!(m.trust_of(&b.node_id()), Some(Trust::Full));
    assert!(m.change_of(&b.node_id()).is_none());
    println!("[Step 2/2] the same change forwarded by a full member is taken");
    assert!(m.apply_change(&a.node_id(), &ch).unwrap());
    assert_eq!(m.trust_of(&b.node_id()), Some(Trust::Public));
}

#[test]
fn no_device_can_raise_its_own_trust() {
    let (mut m, a, b, c) = network(None);
    // c (public) claims to be full, sent by itself or forwarded by a full member.
    let own = change(&c.node_id(), MemberState::Full, 100, &c.node_id());
    assert!(!m.apply_change(&c.node_id(), &own).unwrap());
    assert!(!m.apply_change(&a.node_id(), &own).unwrap());
    // A full member raising itself is meaningless and ignored too.
    let a_self = change(&a.node_id(), MemberState::Full, 100, &a.node_id());
    assert!(!m.apply_change(&a.node_id(), &a_self).unwrap());
    // A full member that sends a raise naming itself as the target is ignored, whoever is "by".
    let via = change(&b.node_id(), MemberState::Full, 100, &a.node_id());
    assert!(!m.apply_change(&b.node_id(), &via).unwrap());
    assert_eq!(m.trust_of(&c.node_id()), Some(Trust::Public));
}

#[test]
fn removal_keeps_a_tombstone_that_can_still_open_a_session() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let (mut m, a, b, c) = network(Some(&p));
    let ch = change(&c.node_id(), MemberState::Removed, 100, &a.node_id());
    assert!(m.apply_change(&b.node_id(), &ch).unwrap());
    assert!(m.get(&c.node_id()).is_none());
    assert!(m.is_removed(&c.node_id()));
    assert_eq!(m.session_key(&c.node_id()), Some(c.public()));
    // Persisted.
    let again = Membership::load_or_create(&p).unwrap();
    assert!(again.is_removed(&c.node_id()) && again.get(&c.node_id()).is_none());
    // The removed node can still run the IK handshake (to be told it was removed).
    let me = NodeKey::load_or_create(&d.path().join("node.key")).unwrap();
    let mut mc = Membership::ephemeral(m.network_key().clone());
    mc.add(Member::new(me.public(), "me")).unwrap();
    let (mut sc, mut sm) = (Sessions::new(c.clone()), Sessions::new(me.clone()));
    let hs1 = sc.connect(&mc, me.node_id()).unwrap();
    assert!(matches!(
        sm.handle(&m, c.node_id(), &hs1).unwrap(),
        Handled::Reply(_)
    ));
    // A stranger still cannot.
    let x = NodeKey::generate();
    let mut sx = Sessions::new(x.clone());
    let hs1 = sx.connect(&mc, me.node_id()).unwrap();
    assert!(sm.handle(&m, x.node_id(), &hs1).is_err());
}

#[test]
fn removed_member_comes_back_only_with_a_newer_decision() {
    let (mut m, a, _b, c) = network(None);
    let gone = change(&c.node_id(), MemberState::Removed, 100, &a.node_id());
    assert!(m.apply_change(&a.node_id(), &gone).unwrap());
    let mut back = Member::new(c.public(), "c");
    back.set_trust(Trust::Public);
    println!("[Step 1/3] a plain announcement does not resurrect it");
    let msg = announcement(&back).unwrap();
    handle_control(&mut m, &a.node_id(), &msg).unwrap();
    assert!(m.get(&c.node_id()).is_none());
    println!("[Step 2/3] nor one with an older decision");
    let stale = change(&c.node_id(), MemberState::Public, 50, &a.node_id());
    let msg = announcement_with(&back, Some(&stale)).unwrap();
    handle_control(&mut m, &a.node_id(), &msg).unwrap();
    assert!(m.get(&c.node_id()).is_none());
    println!("[Step 3/3] paired again later: back as a member");
    let again = change(&c.node_id(), MemberState::Public, 200, &a.node_id());
    let msg = announcement_with(&back, Some(&again)).unwrap();
    handle_control(&mut m, &a.node_id(), &msg).unwrap();
    assert_eq!(m.trust_of(&c.node_id()), Some(Trust::Public));
    assert!(!m.is_removed(&c.node_id()));
}

#[test]
fn a_known_member_takes_the_newer_decision_carried_by_an_announcement() {
    // #94: b was made public, left, and was paired again as full by a. The re-pairing
    // announcement names a member this device already has: its decision is taken like a
    // `member_state` (newer wins), name and key stay.
    let (mut m, a, b, c) = network(None);
    let (ida, idb, idc) = (a.node_id(), b.node_id(), c.node_id());
    let down = change(&idb, MemberState::Public, 100, &ida);
    assert!(m.apply_change(&ida, &down).unwrap());
    let mut again = Member::new(b.public(), "renamed");
    again.set_trust(Trust::Full);
    println!("[Step 1/4] an older or equal decision changes nothing");
    for ts in [50, 100] {
        let msg =
            announcement_with(&again, Some(&change(&idb, MemberState::Full, ts, &ida))).unwrap();
        let got = handle_control(&mut m, &ida, &msg).unwrap();
        assert!(got.changed.is_empty());
        assert_eq!(m.trust_of(&idb), Some(Trust::Public));
    }
    println!("[Step 2/4] the newer one wins and is reported");
    let up = change(&idb, MemberState::Full, 200, &ida);
    let msg = announcement_with(&again, Some(&up)).unwrap();
    let got = handle_control(&mut m, &ida, &msg).unwrap();
    assert_eq!(got.changed, vec![(idb, MemberState::Full)]);
    assert_eq!(m.trust_of(&idb), Some(Trust::Full));
    assert_eq!(m.change_of(&idb), Some(&up));
    assert_eq!(
        m.get(&idb).unwrap().name,
        "b",
        "an announcement never renames"
    );
    println!("[Step 3/4] a guest cannot carry a decision");
    let msg =
        announcement_with(&again, Some(&change(&idb, MemberState::Public, 300, &ida))).unwrap();
    assert!(
        handle_control(&mut m, &idc, &msg)
            .unwrap()
            .changed
            .is_empty()
    );
    assert_eq!(m.trust_of(&idb), Some(Trust::Full));
    println!("[Step 4/4] an announcement never removes a member");
    let msg =
        announcement_with(&again, Some(&change(&idb, MemberState::Removed, 400, &ida))).unwrap();
    handle_control(&mut m, &ida, &msg).unwrap();
    assert_eq!(m.trust_of(&idb), Some(Trust::Full));
}

#[test]
fn a_device_learns_its_own_state_from_a_managing_member() {
    // #93: a device made public is told, keeps that, and knows it is a guest. #162 (network v2
    // rule 5): only a member that may manage is heard; a guest's decision changes nothing.
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let me = NodeKey::generate().node_id();
    let (mut m, a, b, c) = network(Some(&p));
    m.set_me(me);
    let (ida, idb, idc) = (a.node_id(), b.node_id(), c.node_id());
    assert!(
        !m.is_guest(),
        "a device that made its network is not a guest"
    );
    println!("[Step 1/6] a full member makes this device public");
    let down = change(&me, MemberState::Public, 10, &ida);
    let got = handle_control(&mut m, &ida, &state_message(&down).unwrap()).unwrap();
    assert!(got.own_changed);
    assert!(m.is_guest());
    assert_eq!(m.own_state(), Some(&down));
    println!("[Step 2/6] an older record changes nothing, a stranger is not heard");
    let stranger = NodeKey::generate().node_id();
    let up = change(&me, MemberState::Full, 20, &stranger);
    assert!(handle_control(&mut m, &stranger, &state_message(&up).unwrap()).is_err());
    let stale = change(&me, MemberState::Full, 5, &ida);
    let msgs = log_messages(&[stale]).unwrap();
    handle_control(&mut m, &ida, &msgs[0]).unwrap();
    assert!(m.is_guest());
    println!("[Step 3/6] a removal is not taken this way (the removed notice does that)");
    let gone = change(&me, MemberState::Removed, 30, &ida);
    handle_control(&mut m, &ida, &state_message(&gone).unwrap()).unwrap();
    assert!(m.is_guest());
    println!("[Step 4/6] it survives a restart");
    let mut m = Membership::load_or_create(&p).unwrap();
    m.set_me(me);
    assert!(m.is_guest());
    println!("[Step 5/6] a member this device has as public is not heard (#162)");
    let up = change(&me, MemberState::Full, 40, &idc);
    let got = handle_control(&mut m, &idc, &state_message(&up).unwrap()).unwrap();
    assert!(!got.own_changed);
    let msgs = log_messages(std::slice::from_ref(&up)).unwrap();
    let got = handle_control(&mut m, &idc, &msgs[0]).unwrap();
    assert!(!got.own_changed);
    assert!(m.is_guest());
    println!("[Step 6/6] a managing member takes it back (in a log too)");
    let up = change(&me, MemberState::Full, 50, &idb);
    let msgs = log_messages(std::slice::from_ref(&up)).unwrap();
    let got = handle_control(&mut m, &idb, &msgs[0]).unwrap();
    assert!(got.own_changed && got.changed.is_empty());
    assert!(!m.is_guest());
    assert_eq!(m.own_state(), Some(&up));
}

#[test]
fn a_guest_cannot_make_a_full_device_a_guest() {
    // #162: a guest's local decision about this device reaches it and changes nothing.
    let (mut m, _a, _b, c) = network(None);
    let me = NodeKey::generate().node_id();
    m.set_me(me);
    let idc = c.node_id();
    let down = change(&me, MemberState::Public, 10, &idc);
    let got = handle_control(&mut m, &idc, &state_message(&down).unwrap()).unwrap();
    assert!(!got.own_changed);
    assert!(!m.is_guest());
    assert_eq!(m.own_state(), None);
}

#[test]
fn a_reset_forgets_the_own_state() {
    let (mut m, a, _b, _c) = network(None);
    let me = NodeKey::generate().node_id();
    m.set_me(me);
    let down = change(&me, MemberState::Public, 10, &a.node_id());
    handle_control(&mut m, &a.node_id(), &state_message(&down).unwrap()).unwrap();
    assert!(m.is_guest());
    m.reset().unwrap();
    assert!(!m.is_guest());
    assert_eq!(m.own_state(), None);
}

#[test]
fn control_messages_report_what_changed() {
    let (mut m, a, b, c) = network(None);
    let (ida, idb, idc) = (a.node_id(), b.node_id(), c.node_id());
    println!("[Step 1/3] one state message");
    let msg = state_message(&change(&idb, MemberState::Public, 10, &ida)).unwrap();
    let got = handle_control(&mut m, &ida, &msg).unwrap();
    assert_eq!(got.changed, vec![(idb, MemberState::Public)]);
    assert!(got.removed_by.is_none());
    println!("[Step 2/3] a log with old and new entries applies only the new ones");
    let log = vec![
        change(&idb, MemberState::Full, 5, &ida),
        change(&idc, MemberState::Removed, 20, &ida),
    ];
    let msgs = log_messages(&log).unwrap();
    assert_eq!(msgs.len(), 1);
    let got = handle_control(&mut m, &ida, &msgs[0]).unwrap();
    assert_eq!(got.changed, vec![(idc, MemberState::Removed)]);
    assert!(m.is_removed(&idc));
    println!("[Step 3/3] a long log is split into messages that fit a session frame");
    let many: Vec<Change> = (0..1000)
        .map(|i| change(&NodeKey::generate().node_id(), MemberState::Public, i, &ida))
        .collect();
    let msgs = log_messages(&many).unwrap();
    assert!(msgs.len() > 1);
    assert!(msgs.iter().all(|x| x.len() < 60_000));
}

#[test]
fn removed_notice_is_accepted_only_from_a_full_member() {
    let (mut m, a, _b, c) = network(None);
    let msg = removed_message(&a.node_id()).unwrap();
    let got = handle_control(&mut m, &c.node_id(), &msg).unwrap();
    assert!(got.removed_by.is_none(), "c is public here");
    let stranger = NodeKey::generate().node_id();
    assert!(handle_control(&mut m, &stranger, &msg).is_err());
    let got = handle_control(&mut m, &a.node_id(), &msg).unwrap();
    assert_eq!(got.removed_by, Some(a.node_id()));
}

#[test]
fn unknown_control_messages_are_errors_that_callers_ignore() {
    let (mut m, a, _b, _c) = network(None);
    assert!(handle_control(&mut m, &a.node_id(), br#"{"t":"from_the_future","x":1}"#).is_err());
}

#[test]
fn removed_by_is_kept_until_cleared_and_a_reset_forgets_the_log() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let (mut m, a, b, _c) = network(Some(&p));
    m.record_local(a.node_id(), &b.node_id(), MemberState::Removed, 10)
        .unwrap();
    m.reset().unwrap();
    assert!(m.changes().is_empty() && !m.is_removed(&b.node_id()));
    m.set_removed_by(Some("alpha".into())).unwrap();
    assert_eq!(
        Membership::load_or_create(&p).unwrap().removed_by(),
        Some("alpha")
    );
    m.set_removed_by(None).unwrap();
    assert_eq!(Membership::load_or_create(&p).unwrap().removed_by(), None);
    m.set_removed_by(Some("alpha".into())).unwrap();
    m.reset().unwrap();
    assert_eq!(m.removed_by(), None);
}

#[test]
fn a_device_renames_only_its_own_entry_and_the_latest_name_wins() {
    let (mut m, a, b, c) = network(None);
    println!("[Step 1/4] c (public) renames itself: taken");
    assert!(m.apply_name(&c.node_id(), "gamma two", 100).unwrap());
    assert_eq!(m.get(&c.node_id()).unwrap().name, "gamma two");
    println!("[Step 2/4] replayed or older names are ignored");
    assert!(!m.apply_name(&c.node_id(), "gamma two", 100).unwrap());
    assert!(!m.apply_name(&c.node_id(), "old", 50).unwrap());
    assert_eq!(m.get(&c.node_id()).unwrap().name, "gamma two");
    println!("[Step 3/4] invalid names and strangers are ignored");
    assert!(!m.apply_name(&a.node_id(), "bad\nname", 200).unwrap());
    assert!(!m.apply_name(&a.node_id(), &"x".repeat(65), 200).unwrap());
    let stranger = NodeKey::generate().node_id();
    assert!(!m.apply_name(&stranger, "who", 200).unwrap());
    println!("[Step 4/4] the message form reports the rename; it names no target");
    let msg = name_message("beta two", 300).unwrap();
    let got = handle_control(&mut m, &b.node_id(), &msg).unwrap();
    assert!(got.renamed);
    assert_eq!(m.get(&b.node_id()).unwrap().name, "beta two");
    assert_eq!(m.get(&a.node_id()).unwrap().name, "a");
}

#[test]
fn own_name_changes_are_recorded_with_a_rising_timestamp() {
    let d = tempfile::tempdir().unwrap();
    let p = d.path().join("m.json");
    let mut m = Membership::load_or_create(&p).unwrap();
    assert_eq!(m.own_name(), None);
    assert_eq!(m.set_own_name("alpha", 1_000).unwrap(), Some(1_000));
    assert_eq!(m.set_own_name("alpha", 2_000).unwrap(), None, "unchanged");
    // A clock that went back still yields a newer timestamp.
    assert_eq!(m.set_own_name("alpha two", 500).unwrap(), Some(1_001));
    assert_eq!(
        Membership::load_or_create(&p).unwrap().own_name(),
        Some(("alpha two", 1_001))
    );
    // Kept when the device leaves its network (it is about this device).
    m.reset().unwrap();
    assert_eq!(m.own_name(), Some(("alpha two", 1_001)));
}
