mod common;
use common::two_nodes;
use octo_net::NetError;
use octo_net::session::{Handled, Sessions};

fn establish(
    a: &mut Sessions,
    ma: &octo_net::membership::Membership,
    b: &mut Sessions,
    mb: &octo_net::membership::Membership,
    ida: octo_net::identity::NodeId,
    idb: octo_net::identity::NodeId,
) {
    let hs1 = a.connect(ma, idb).unwrap();
    let Handled::Reply(hs2) = b.handle(mb, ida, &hs1).unwrap() else {
        panic!("expected reply")
    };
    assert!(matches!(
        a.handle(ma, idb, &hs2).unwrap(),
        Handled::Established
    ));
    assert!(a.is_established(&idb) && b.is_established(&ida));
}

#[test]
fn ik_handshake_and_transport_roundtrip() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    for i in 0..5u8 {
        let f = a.encrypt(idb, &[i; 100]).unwrap();
        assert!(matches!(b.handle(&mb, ida, &f).unwrap(), Handled::Data(d) if d == vec![i; 100]));
        let f = b.encrypt(ida, b"pong").unwrap();
        assert!(matches!(a.handle(&ma, idb, &f).unwrap(), Handled::Data(d) if d == b"pong"));
    }
}

#[test]
fn ciphertext_hides_plaintext() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let f = a.encrypt(idb, b"super secret plaintext").unwrap();
    assert!(!f.windows(6).any(|w| w == b"secret"));
}

#[test]
fn tampered_frame_rejected_and_session_survives() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let f = a.encrypt(idb, b"hello").unwrap();
    for pos in [2, f.len() / 2, f.len() - 1] {
        let mut bad = f.clone();
        bad[pos] ^= 1;
        assert!(b.handle(&mb, ida, &bad).is_err(), "pos {pos}");
    }
    // The genuine frame still decrypts (failed attempts must not advance state).
    assert!(matches!(b.handle(&mb, ida, &f).unwrap(), Handled::Data(d) if d == b"hello"));
}

#[test]
fn replayed_frame_rejected() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let f1 = a.encrypt(idb, b"one").unwrap();
    let f2 = a.encrypt(idb, b"two").unwrap();
    b.handle(&mb, ida, &f1).unwrap();
    assert!(b.handle(&mb, ida, &f1).is_err(), "replay");
    b.handle(&mb, ida, &f2).unwrap();
    assert!(b.handle(&mb, ida, &f1).is_err(), "old replay");
}

#[test]
fn replayed_handshake_rejected() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    let hs1 = a.connect(&ma, idb).unwrap();
    let Handled::Reply(hs2) = b.handle(&mb, ida, &hs1).unwrap() else {
        panic!()
    };
    a.handle(&ma, idb, &hs2).unwrap();
    let f = a.encrypt(idb, b"x").unwrap();
    // Relay replays the old first message: must not replace the live session.
    assert!(b.handle(&mb, ida, &hs1).is_err());
    assert!(matches!(b.handle(&mb, ida, &f).unwrap(), Handled::Data(_)));
}

#[test]
fn non_member_initiator_rejected() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let _ = ka;
    let pb = kb.public();
    let (idb, mut b) = (kb.node_id(), Sessions::new(kb));
    // Stranger knows B's key but is not in B's membership.
    let stranger = octo_net::identity::NodeKey::generate();
    let ids = stranger.node_id();
    let mut s = Sessions::new(stranger);
    let mut ms = octo_net::membership::Membership::ephemeral(ma.network_key().clone());
    ms.add(octo_net::membership::Member::new(pb, "b")).unwrap();
    let hs1 = s.connect(&ms, idb).unwrap();
    assert!(matches!(b.handle(&mb, ids, &hs1), Err(NetError::NotMember)));
}

#[test]
fn spoofed_sender_id_rejected() {
    // Frame claims to come from C but is signed by A's static key.
    let ((ka, ma), (kb, mut mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let kc = octo_net::identity::NodeKey::generate();
    mb.add(octo_net::membership::Member::new(kc.public(), "c"))
        .unwrap();
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    let hs1 = a.connect(&ma, idb).unwrap();
    assert!(b.handle(&mb, kc.node_id(), &hs1).is_err());
    let _ = ida;
}

#[test]
fn wrong_network_prologue_rejected() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    let mut ma2 =
        octo_net::membership::Membership::ephemeral(octo_net::membership::NetworkKey::generate());
    ma2.add(ma.get(&idb).unwrap().clone()).unwrap();
    let hs1 = a.connect(&ma2, idb).unwrap();
    assert!(b.handle(&mb, ida, &hs1).is_err());
}

#[test]
fn oversized_plaintext_rejected() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let big = vec![0u8; octo_net::session::MAX_PLAINTEXT + 1];
    assert!(matches!(a.encrypt(idb, &big), Err(NetError::TooLarge)));
    let ok = vec![0u8; octo_net::session::MAX_PLAINTEXT];
    let f = a.encrypt(idb, &ok).unwrap();
    assert!(f.len() <= octo_net::relay::MAX_PAYLOAD);
}

fn pair() -> (
    (
        Sessions,
        octo_net::membership::Membership,
        octo_net::identity::NodeId,
    ),
    (
        Sessions,
        octo_net::membership::Membership,
        octo_net::identity::NodeId,
    ),
) {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    ((Sessions::new(ka), ma, ida), (Sessions::new(kb), mb, idb))
}

#[test]
fn dropped_frame_does_not_desync() {
    let ((mut a, ma, ida), (mut b, mb, idb)) = pair();
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let _lost = a.encrypt(idb, b"1").unwrap();
    let f2 = a.encrypt(idb, b"2").unwrap();
    let f3 = a.encrypt(idb, b"3").unwrap();
    assert!(matches!(b.handle(&mb, ida, &f2).unwrap(), Handled::Data(d) if d == b"2"));
    assert!(matches!(b.handle(&mb, ida, &f3).unwrap(), Handled::Data(d) if d == b"3"));
}

#[test]
fn reordered_within_window_ok_but_not_twice() {
    let ((mut a, ma, ida), (mut b, mb, idb)) = pair();
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let fs: Vec<_> = (0..5u8).map(|i| a.encrypt(idb, &[i]).unwrap()).collect();
    for i in [4, 0, 3, 1, 2] {
        assert!(matches!(b.handle(&mb, ida, &fs[i]).unwrap(), Handled::Data(d) if d == [i as u8]));
    }
    for f in &fs {
        assert!(b.handle(&mb, ida, f).is_err());
    }
}

#[test]
fn nonce_older_than_window_rejected() {
    let ((mut a, ma, ida), (mut b, mb, idb)) = pair();
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let fs: Vec<_> = (0..2100u32)
        .map(|_| a.encrypt(idb, b"x").unwrap())
        .collect();
    b.handle(&mb, ida, &fs[2099]).unwrap();
    assert!(b.handle(&mb, ida, &fs[0]).is_err(), "too old");
    assert!(b.handle(&mb, ida, &fs[51]).is_err(), "just outside");
    b.handle(&mb, ida, &fs[52]).unwrap();
}

#[test]
fn simultaneous_connect_converges() {
    let ((mut a, ma, ida), (mut b, mb, idb)) = pair();
    let h_a = a.connect(&ma, idb).unwrap();
    let h_b = b.connect(&mb, ida).unwrap();
    let ra = a.handle(&ma, idb, &h_b).unwrap();
    let rb = b.handle(&mb, ida, &h_a).unwrap();
    let (low_is_a, reply) = if ida < idb {
        assert!(matches!(ra, Handled::Ignored), "{ra:?}");
        let Handled::Reply(r) = rb else {
            panic!("{rb:?}")
        };
        (true, r)
    } else {
        assert!(matches!(rb, Handled::Ignored), "{rb:?}");
        let Handled::Reply(r) = ra else {
            panic!("{ra:?}")
        };
        (false, r)
    };
    // The responder's reply goes to the initiator (the smaller id).
    if low_is_a {
        assert!(matches!(
            a.handle(&ma, idb, &reply).unwrap(),
            Handled::Established
        ));
    } else {
        assert!(matches!(
            b.handle(&mb, ida, &reply).unwrap(),
            Handled::Established
        ));
    }
    let f = a.encrypt(idb, b"ab").unwrap();
    assert!(matches!(b.handle(&mb, ida, &f).unwrap(), Handled::Data(d) if d == b"ab"));
    let f = b.encrypt(ida, b"ba").unwrap();
    assert!(matches!(a.handle(&ma, idb, &f).unwrap(), Handled::Data(d) if d == b"ba"));
}

#[test]
fn msg1_replay_rejected_after_restart() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ts.json");
    let mut a = Sessions::new(ka);
    let mut b = Sessions::with_store(kb.clone(), &path).unwrap();
    let hs1 = a.connect(&ma, idb).unwrap();
    b.handle(&mb, ida, &hs1).unwrap();
    drop(b);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let mut b2 = Sessions::with_store(kb, &path).unwrap();
    assert!(matches!(b2.handle(&mb, ida, &hs1), Err(NetError::Replay)));
    let hs1b = a.connect(&ma, idb).unwrap();
    assert!(b2.handle(&mb, ida, &hs1b).is_ok());
}

#[test]
fn repeated_aead_failures_trigger_rehandshake() {
    let ((mut a, ma, ida), (mut b, mb, idb)) = pair();
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let mut bad = a.encrypt(idb, b"hello").unwrap();
    let l = bad.len();
    bad[l - 1] ^= 1;
    for _ in 0..15 {
        assert!(b.handle(&mb, ida, &bad).is_err());
        assert!(b.is_established(&ida), "must not tear down");
    }
    // A good frame resets the counter.
    let good = a.encrypt(idb, b"ok").unwrap();
    b.handle(&mb, ida, &good).unwrap();
    for _ in 0..15 {
        assert!(b.handle(&mb, ida, &bad).is_err());
    }
    assert!(b.is_established(&ida));
    let Handled::Rehandshake(hs1) = b.handle(&mb, ida, &bad).unwrap() else {
        panic!("expected rehandshake")
    };
    assert!(!b.is_established(&ida));
    let Handled::Reply(hs2) = a.handle(&ma, idb, &hs1).unwrap() else {
        panic!()
    };
    assert!(matches!(
        b.handle(&mb, ida, &hs2).unwrap(),
        Handled::Established
    ));
    let f = a.encrypt(idb, b"again").unwrap();
    assert!(matches!(b.handle(&mb, ida, &f).unwrap(), Handled::Data(_)));
}

#[test]
fn garbage_msg2_does_not_destroy_pending_handshake() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    let hs1 = a.connect(&ma, idb).unwrap();
    let Handled::Reply(hs2) = b.handle(&mb, ida, &hs1).unwrap() else {
        panic!("expected reply")
    };
    let mut garbage = hs2.clone();
    let last = garbage.len() - 1;
    garbage[last] ^= 1;
    assert!(a.handle(&ma, idb, &garbage).is_err());
    assert!(matches!(
        a.handle(&ma, idb, &hs2).unwrap(),
        Handled::Established
    ));
}

#[test]
fn stale_init_does_not_wedge_tie_break_and_forget_clears_state() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (small, big) = if ida < idb {
        ((ka, ma, ida), (kb, mb, idb))
    } else {
        ((kb, mb, idb), (ka, ma, ida))
    };
    let (mut s, mut g) = (Sessions::new(small.0), Sessions::new(big.0));
    s.set_init_ttl(std::time::Duration::from_millis(50));
    // The smaller id has a pending Init whose msg1 was lost; the other side connects.
    let _lost = s.connect(&small.1, big.2).unwrap();
    let hs1 = g.connect(&big.1, small.2).unwrap();
    assert!(matches!(
        s.handle(&small.1, big.2, &hs1).unwrap(),
        Handled::Ignored
    ));
    std::thread::sleep(std::time::Duration::from_millis(80));
    // The ignored msg1 was authenticated and its timestamp recorded: it cannot come back.
    assert!(matches!(
        s.handle(&small.1, big.2, &hs1),
        Err(NetError::Replay)
    ));
    let hs1 = g.connect(&big.1, small.2).unwrap();
    let Handled::Reply(_) = s.handle(&small.1, big.2, &hs1).unwrap() else {
        panic!("stale init must not block the responder role")
    };
    assert!(s.is_established(&big.2));
    s.forget(&big.2).unwrap();
    assert!(!s.is_established(&big.2));
    // The replay timestamp is gone too: the same msg1 is accepted again.
    assert!(matches!(
        s.handle(&small.1, big.2, &hs1).unwrap(),
        Handled::Reply(_)
    ));
}

fn small_and_big() -> (
    (
        Sessions,
        octo_net::membership::Membership,
        octo_net::identity::NodeId,
    ),
    (
        Sessions,
        octo_net::membership::Membership,
        octo_net::identity::NodeId,
    ),
) {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (a, b) = (Sessions::new(ka), Sessions::new(kb));
    if ida < idb {
        ((a, ma, ida), (b, mb, idb))
    } else {
        ((b, mb, idb), (a, ma, ida))
    }
}

/// A msg1 the relay refused (the peer was not on it yet) must not keep the smaller id from
/// reaching the peer for long: when the peer's redial comes in, the smaller id keeps its role
/// but sends a fresh msg1 right away, since the peer is evidently on the relay now.
#[test]
fn a_lost_msg1_yields_to_the_peers_redial() {
    let ((mut s, ms, ids), (mut g, mg, idg)) = small_and_big();
    let _lost = s.connect(&ms, idg).unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    let hs1 = g.connect(&mg, ids).unwrap();
    let Handled::Redial(again) = s.handle(&ms, idg, &hs1).unwrap() else {
        panic!("a msg1 sent 3 s ago that got no answer may be lost: send a fresh one")
    };
    let Handled::Reply(hs2) = g.handle(&mg, ids, &again).unwrap() else {
        panic!("the bigger id answers")
    };
    assert!(matches!(
        s.handle(&ms, idg, &hs2).unwrap(),
        Handled::Established
    ));
    let f = s.encrypt(idg, b"hi").unwrap();
    assert!(matches!(g.handle(&mg, ids, &f).unwrap(), Handled::Data(d) if d == b"hi"));
    let f = g.encrypt(ids, b"ho").unwrap();
    assert!(matches!(s.handle(&ms, idg, &f).unwrap(), Handled::Data(d) if d == b"ho"));
}

/// Two msg1 that genuinely cross on a slow relay (each delivered after more than 2 s) end in
/// exactly one session with matching keys. The smaller id keeps its pending handshake: its
/// redial and its retry timer resend the same msg1, so the answer to the first one, however
/// late, still completes the session, and the copies are refused by the peer as replays
/// without touching its session.
#[test]
fn slow_crossing_msg1_end_in_one_session() {
    let ((mut s, ms, ids), (mut g, mg, idg)) = small_and_big();
    let from_s = s.connect(&ms, idg).unwrap();
    let from_g = g.connect(&mg, ids).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2200));
    // Both arrive late. The smaller id never answers a crossing msg1; it sends its msg1 again.
    let Handled::Redial(again) = s.handle(&ms, idg, &from_g).unwrap() else {
        panic!("the smaller id keeps its role")
    };
    assert_eq!(again, from_s, "a redial resends the pending msg1");
    let Handled::Reply(hs2) = g.handle(&mg, ids, &from_s).unwrap() else {
        panic!("the bigger id answers")
    };
    // The smaller id's retry timer fires before that answer arrives: the same msg1 again.
    let retry = s.dial(&ms, idg).unwrap();
    assert_eq!(retry, from_s, "a retry resends the pending msg1");
    // Both copies reach the bigger id: replays, refused, its session untouched.
    assert!(matches!(g.handle(&mg, ids, &again), Err(NetError::Replay)));
    assert!(matches!(g.handle(&mg, ids, &retry), Err(NetError::Replay)));
    assert!(g.is_established(&ids));
    // The slow answer still matches the pending handshake.
    assert!(matches!(
        s.handle(&ms, idg, &hs2).unwrap(),
        Handled::Established
    ));
    // Stray msg2 (repeated) leave the established session alone.
    assert!(s.handle(&ms, idg, &hs2).is_err());
    assert!(g.handle(&mg, ids, &hs2).is_err());
    assert!(s.is_established(&idg) && g.is_established(&ids));
    let f = s.encrypt(idg, b"one").unwrap();
    assert!(matches!(g.handle(&mg, ids, &f).unwrap(), Handled::Data(d) if d == b"one"));
    let f = g.encrypt(ids, b"two").unwrap();
    assert!(matches!(s.handle(&ms, idg, &f).unwrap(), Handled::Data(d) if d == b"two"));
}

/// `dial` resends a pending msg1 only while it is younger than the init TTL; after that, or
/// after `reset`, it starts a fresh handshake (new ephemeral, new timestamp) that the peer
/// answers. `connect` always starts a fresh one.
#[test]
fn dial_starts_afresh_once_the_pending_handshake_is_stale() {
    let ((mut s, ms, ids), (mut g, mg, idg)) = small_and_big();
    s.set_init_ttl(std::time::Duration::from_millis(50));
    let first = s.dial(&ms, idg).unwrap();
    assert_eq!(s.dial(&ms, idg).unwrap(), first);
    std::thread::sleep(std::time::Duration::from_millis(80));
    let second = s.dial(&ms, idg).unwrap();
    assert_ne!(second, first, "a stale handshake is replaced");
    s.reset(&idg);
    let third = s.dial(&ms, idg).unwrap();
    assert_ne!(third, second, "reset drops the pending handshake");
    let fourth = s.connect(&ms, idg).unwrap();
    assert_ne!(fourth, third, "connect always starts afresh");
    let Handled::Reply(hs2) = g.handle(&mg, ids, &fourth).unwrap() else {
        panic!("the peer answers the fresh msg1")
    };
    assert!(matches!(
        s.handle(&ms, idg, &hs2).unwrap(),
        Handled::Established
    ));
}

/// A crossing msg1 the smaller id ignored (or answered with a redial) authenticated: its
/// timestamp is recorded and persisted, so a relay cannot replay it later, not even after a
/// restart, while the peer's next msg1 (a larger timestamp) is answered.
#[test]
fn an_ignored_msg1_cannot_be_replayed_later() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let ((ks, ms, ids), (kg, mg, idg)) = if ida < idb {
        ((ka, ma, ida), (kb, mb, idb))
    } else {
        ((kb, mb, idb), (ka, ma, ida))
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("ts.json");
    let mut s = Sessions::with_store(ks.clone(), &path).unwrap();
    let mut g = Sessions::new(kg);
    let _pending = s.connect(&ms, idg).unwrap();
    let hs1 = g.connect(&mg, ids).unwrap();
    assert!(matches!(
        s.handle(&ms, idg, &hs1).unwrap(),
        Handled::Ignored
    ));
    s.reset(&idg);
    assert!(matches!(s.handle(&ms, idg, &hs1), Err(NetError::Replay)));
    drop(s);
    let mut s = Sessions::with_store(ks.clone(), &path).unwrap();
    assert!(matches!(s.handle(&ms, idg, &hs1), Err(NetError::Replay)));
    // The redial path records it too.
    let _pending = s.connect(&ms, idg).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2200));
    let hs1 = g.connect(&mg, ids).unwrap();
    assert!(matches!(
        s.handle(&ms, idg, &hs1).unwrap(),
        Handled::Redial(_)
    ));
    drop(s);
    let mut s = Sessions::with_store(ks, &path).unwrap();
    assert!(matches!(s.handle(&ms, idg, &hs1), Err(NetError::Replay)));
    // The peer's next msg1 carries a larger timestamp and is answered.
    let hs1 = g.connect(&mg, ids).unwrap();
    assert!(matches!(
        s.handle(&ms, idg, &hs1).unwrap(),
        Handled::Reply(_)
    ));
}

/// The smaller id ignored the peer's msg1 while its own was on the way, and its own was lost.
/// The peer's retry resends that same msg1: a copy of one already ignored, so never answered,
/// but it still tells the smaller id that the peer waits for it, and it sends its msg1 again.
#[test]
fn a_retried_copy_of_an_ignored_msg1_still_brings_a_redial() {
    let ((mut s, ms, ids), (mut g, mg, idg)) = small_and_big();
    let lost = s.connect(&ms, idg).unwrap();
    let hs1 = g.connect(&mg, ids).unwrap();
    assert!(matches!(
        s.handle(&ms, idg, &hs1).unwrap(),
        Handled::Ignored
    ));
    std::thread::sleep(std::time::Duration::from_millis(2200));
    let retry = g.dial(&mg, ids).unwrap();
    assert_eq!(retry, hs1);
    let Handled::Redial(again) = s.handle(&ms, idg, &retry).unwrap() else {
        panic!("the peer still waits: send ours again")
    };
    assert_eq!(again, lost);
    let Handled::Reply(hs2) = g.handle(&mg, ids, &again).unwrap() else {
        panic!("the bigger id answers")
    };
    assert!(matches!(
        s.handle(&ms, idg, &hs2).unwrap(),
        Handled::Established
    ));
    // Once nothing is pending, the copy is a plain replay.
    assert!(matches!(s.handle(&ms, idg, &retry), Err(NetError::Replay)));
    assert!(s.is_established(&idg));
}

/// A msg1 that does not authenticate as the member never makes the smaller id redial.
#[test]
fn a_forged_crossing_msg1_does_not_trigger_a_redial() {
    let ((mut s, ms, ids), (mut g, mg, idg)) = small_and_big();
    let _pending = s.connect(&ms, idg).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2200));
    let mut hs1 = g.connect(&mg, ids).unwrap();
    let last = hs1.len() - 1;
    hs1[last] ^= 1;
    assert!(s.handle(&ms, idg, &hs1).is_err());
}

/// The session survives a lost frame, but says so: whatever was carried on top (the stream
/// multiplexer) has a hole and must start over.
#[test]
fn a_lost_frame_is_reported_once() {
    let ((mut a, ma, ida), (mut b, mb, idb)) = pair();
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let f0 = a.encrypt(idb, b"0").unwrap();
    let _lost = a.encrypt(idb, b"1").unwrap();
    let f2 = a.encrypt(idb, b"2").unwrap();
    let f3 = a.encrypt(idb, b"3").unwrap();
    b.handle(&mb, ida, &f0).unwrap();
    assert!(!b.take_gap(&ida), "in order: no gap");
    assert!(matches!(b.handle(&mb, ida, &f2).unwrap(), Handled::Data(d) if d == b"2"));
    assert!(b.take_gap(&ida), "frame 1 never came");
    assert!(!b.take_gap(&ida), "reported once");
    b.handle(&mb, ida, &f3).unwrap();
    assert!(!b.take_gap(&ida));
}

#[test]
fn a_lost_first_frame_is_a_gap_too() {
    let ((mut a, ma, ida), (mut b, mb, idb)) = pair();
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let _lost = a.encrypt(idb, b"0").unwrap();
    let f1 = a.encrypt(idb, b"1").unwrap();
    b.handle(&mb, ida, &f1).unwrap();
    assert!(b.take_gap(&ida));
}

#[test]
fn only_genuine_new_frames_are_authentic_and_asking_changes_nothing() {
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let (mut a, mut b) = (Sessions::new(ka), Sessions::new(kb));
    let early = [&[1u8, 3][..], &[0; 40]].concat();
    assert!(!b.authentic(&ida, &early), "no session yet");
    establish(&mut a, &ma, &mut b, &mb, ida, idb);
    let first = a.encrypt(idb, b"first").unwrap();
    let second = a.encrypt(idb, b"second").unwrap();
    let mut forged = second.clone();
    *forged.last_mut().unwrap() ^= 1;
    for _ in 0..40 {
        assert!(!b.authentic(&ida, &forged));
    }
    assert!(b.authentic(&ida, &second) && b.authentic(&ida, &second));
    assert_eq!(b.expects(&ida), Some(0));
    assert!(matches!(b.handle(&mb, ida, &first).unwrap(), Handled::Data(d) if d == b"first"));
    assert!(!b.authentic(&ida, &first), "seen already");
    assert!(matches!(b.handle(&mb, ida, &second).unwrap(), Handled::Data(d) if d == b"second"));
    assert!(!b.take_gap(&ida));
}
