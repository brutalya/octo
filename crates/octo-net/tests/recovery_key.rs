//! Network v2 recovery key: the public half of the key derived from the recovery phrase is
//! known to every member, stores devices and guests too, so any of them can later check a
//! device that proves the phrase. Only a managing member may set it; a later key wins.
use ed25519_dalek::Signer;
use octo_net::access::PrivateAccess;
use octo_net::admission::net_message;
use octo_net::identity::NodeKey;
use octo_net::membership::{Change, Member, MemberState, Membership, NetworkKey, Recovery};

/// A valid ed25519 public key that is not the identity point.
fn pubkey(seed: u8) -> [u8; 32] {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
        .verifying_key()
        .to_bytes()
}

/// The recovery key of `seed`, naming the network of `m`.
fn rec(m: &Membership, seed: u8, ts: u64, by: &NodeKey) -> Recovery {
    Recovery {
        key: pubkey(seed),
        net_sig: net_sig(seed, &m.network_id()),
        ts,
        by: by.node_id(),
    }
}

fn net_sig(seed: u8, net: &[u8; 32]) -> [u8; 64] {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
        .sign(&net_message(net))
        .to_bytes()
}

/// `me` sees a managing full `host` and a member `other` that does not manage.
fn network() -> (Membership, NodeKey, NodeKey, NodeKey) {
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let (me, host, other) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    h.manages = true;
    m.add(h).unwrap();
    let mut o = Member::new(other.public(), "other");
    o.stores = true;
    o.manages = false;
    m.add(o).unwrap();
    m.set_me(me.node_id());
    (m, me, host, other)
}

#[test]
fn only_a_managing_member_sets_the_recovery_key() {
    let (mut m, me, host, other) = network();
    assert!(m.recovery().is_none());
    println!("[Step 1/3] a member that does not manage is refused");
    assert!(
        !m.apply_recovery(Some(&other.node_id()), rec(&m, 1, 10, &other))
            .unwrap()
    );
    assert!(m.recovery().is_none());
    println!("[Step 2/3] a stranger is refused");
    let stranger = NodeKey::generate();
    assert!(
        !m.apply_recovery(Some(&stranger.node_id()), rec(&m, 1, 10, &stranger))
            .unwrap()
    );
    println!("[Step 3/3] the managing host and this device itself are taken");
    assert!(
        m.apply_recovery(Some(&host.node_id()), rec(&m, 1, 10, &host))
            .unwrap()
    );
    assert_eq!(m.recovery().unwrap().key, pubkey(1));
    assert!(m.apply_recovery(None, rec(&m, 2, 11, &me)).unwrap());
    assert_eq!(m.recovery().unwrap().key, pubkey(2));
}

#[test]
fn a_storing_device_still_takes_the_recovery_key() {
    let (mut m, me, host, _) = network();
    let own = Change {
        node_id: me.node_id(),
        state: MemberState::Public,
        stores: true,
        stores_ts: None,
        ts: 5,
        by: host.node_id(),
    };
    assert!(m.apply_own(&host.node_id(), &own).unwrap());
    assert!(m.is_guest());
    assert!(
        m.apply_recovery(Some(&host.node_id()), rec(&m, 1, 10, &host))
            .unwrap()
    );
    assert_eq!(m.recovery().unwrap().key, pubkey(1));
}

#[test]
fn a_later_key_wins_and_an_older_one_is_ignored() {
    let (mut m, _me, host, _) = network();
    assert!(
        m.apply_recovery(Some(&host.node_id()), rec(&m, 1, 20, &host))
            .unwrap()
    );
    assert!(
        !m.apply_recovery(Some(&host.node_id()), rec(&m, 2, 19, &host))
            .unwrap()
    );
    assert!(
        !m.apply_recovery(Some(&host.node_id()), rec(&m, 1, 20, &host))
            .unwrap()
    );
    assert_eq!(m.recovery().unwrap().key, pubkey(1));
    assert!(
        m.apply_recovery(Some(&host.node_id()), rec(&m, 3, 21, &host))
            .unwrap()
    );
    assert_eq!(m.recovery().unwrap().key, pubkey(3));
}

#[test]
fn a_key_that_is_no_public_key_is_refused() {
    let (mut m, _me, host, _) = network();
    // y = 2 is not on the curve.
    let mut bad = [0u8; 32];
    bad[0] = 2;
    let r = Recovery {
        key: bad,
        net_sig: [0; 64],
        ts: 10,
        by: host.node_id(),
    };
    assert!(!m.apply_recovery(Some(&host.node_id()), r).unwrap());
    assert!(m.recovery().is_none());
}

#[test]
fn the_recovery_key_is_kept_on_disk_and_dropped_with_the_network() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("membership.json");
    let me = NodeKey::generate();
    let mut m = Membership::load_or_create(&path).unwrap();
    m.set_me(me.node_id());
    assert!(m.apply_recovery(None, rec(&m, 4, 10, &me)).unwrap());
    let again = Membership::load_or_create(&path).unwrap();
    assert_eq!(again.recovery().unwrap().key, pubkey(4));
    assert_eq!(again.recovery().unwrap().by, me.node_id());
    m.reset().unwrap();
    assert!(m.recovery().is_none());
    assert!(
        Membership::load_or_create(&path)
            .unwrap()
            .recovery()
            .is_none()
    );
}

#[test]
fn a_weak_key_is_refused() {
    let (mut m, _me, host, _) = network();
    // The identity point: every signature check against it would fail.
    let mut weak = [0u8; 32];
    weak[0] = 1;
    let r = Recovery {
        key: weak,
        net_sig: [0; 64],
        ts: 10,
        by: host.node_id(),
    };
    assert!(!m.apply_recovery(Some(&host.node_id()), r).unwrap());
    assert!(m.recovery().is_none());
}

#[test]
fn the_key_of_the_master_key_held_here_wins_over_a_later_one() {
    let (mut m, me, host, _) = network();
    println!("[Step 1/2] a managing member sends a key dated later");
    assert!(
        m.apply_recovery(Some(&host.node_id()), rec(&m, 5, 100, &host))
            .unwrap()
    );
    println!("[Step 2/2] this device holds the master key: its own key replaces it");
    assert!(m.apply_recovery(None, rec(&m, 6, 50, &me)).unwrap());
    assert_eq!(m.recovery().unwrap().key, pubkey(6));
    assert!(!m.apply_recovery(None, rec(&m, 6, 50, &me)).unwrap());
}

#[test]
fn a_key_that_does_not_name_this_network_is_refused() {
    let (mut m, me, host, _) = network();
    // Signed for another network: a removed device cannot pass off the key of a network it
    // made up as this one's.
    let other = Membership::ephemeral(NetworkKey::generate());
    let r = rec(&other, 1, 10, &host);
    assert!(!m.apply_recovery(Some(&host.node_id()), r).unwrap());
    let mut wrong_key = rec(&m, 1, 10, &host);
    wrong_key.net_sig = net_sig(2, &m.network_id());
    assert!(!m.apply_recovery(Some(&host.node_id()), wrong_key).unwrap());
    // Nor from the key this device holds itself.
    assert!(!m.apply_recovery(None, rec(&other, 1, 10, &me)).unwrap());
    assert!(m.recovery().is_none());
    assert!(
        m.apply_recovery(Some(&host.node_id()), rec(&m, 1, 10, &host))
            .unwrap()
    );
}

#[test]
fn a_member_certificate_is_taken_from_a_managing_member_and_dropped_with_the_network() {
    let (mut m, _me, host, other) = network();
    assert!(m.cert().is_none());
    assert!(!m.set_cert(&other.node_id(), [1; 64]).unwrap());
    assert!(m.set_cert(&host.node_id(), [2; 64]).unwrap());
    assert!(!m.set_cert(&host.node_id(), [2; 64]).unwrap());
    assert_eq!(m.cert(), Some(&[2; 64]));
    m.reset().unwrap();
    assert!(m.cert().is_none());
}

#[test]
fn a_member_certificate_is_kept_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("membership.json");
    let host = NodeKey::generate();
    let mut m = Membership::load_or_create(&path).unwrap();
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    m.add(h).unwrap();
    m.set_me(NodeKey::generate().node_id());
    assert!(m.set_cert(&host.node_id(), [3; 64]).unwrap());
    let again = Membership::load_or_create(&path).unwrap();
    assert_eq!(again.cert(), Some(&[3; 64]));
}
