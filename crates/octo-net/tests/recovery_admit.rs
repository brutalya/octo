//! Network v2 recovery: a device that proves the recovery phrase is let in by any member.
//! The phrase's recovery key signs two things: a member certificate (this node is a member of
//! this network, so a recovering device can tell a real member from a stranger) and the
//! admission of the recovering device itself (it holds the phrase, so it is full and manages).
use octo_net::access::PrivateAccess;
use octo_net::admission::{Admission, cert_message, net_message, verify_cert};
use octo_net::identity::NodeKey;
use octo_net::membership::{Change, Member, MemberState, Membership, NetworkKey, Recovery};

/// Now on this device (Unix ms); the admissions below are from long before.
const NOW: u64 = 1_000_000;

fn phrase_key(seed: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
}

fn sign(k: &ed25519_dalek::SigningKey, msg: &[u8]) -> [u8; 64] {
    use ed25519_dalek::Signer;
    k.sign(msg).to_bytes()
}

fn admission(k: &ed25519_dalek::SigningKey, net: &[u8; 32], dev: &NodeKey, ts: u64) -> Admission {
    let pubkey = dev.public();
    let sig = sign(k, &Admission::message(net, &pubkey, "phone", ts));
    Admission {
        pubkey,
        name: "phone".into(),
        ts,
        sig,
    }
}

/// `me` is a storing guest; a managing full `host` set the recovery key of phrase 7.
fn network() -> (Membership, NodeKey, NodeKey) {
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let (me, host) = (NodeKey::generate(), NodeKey::generate());
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    h.manages = true;
    m.add(h).unwrap();
    m.set_me(me.node_id());
    let own = Change {
        node_id: me.node_id(),
        state: MemberState::Public,
        stores: true,
        stores_ts: None,
        ts: 5,
        by: host.node_id(),
    };
    assert!(m.apply_own(&host.node_id(), &own).unwrap());
    let rec = Recovery {
        key: phrase_key(7).verifying_key().to_bytes(),
        net_sig: sign(&phrase_key(7), &net_message(&m.network_id())),
        ts: 10,
        by: host.node_id(),
    };
    assert!(m.apply_recovery(Some(&host.node_id()), rec).unwrap());
    (m, me, host)
}

#[test]
fn a_member_certificate_holds_only_for_its_network_node_and_key() {
    let k = phrase_key(7);
    let public = k.verifying_key().to_bytes();
    let (net, other_net) = ([1u8; 32], [2u8; 32]);
    let node = NodeKey::generate().public();
    let sig = sign(&k, &cert_message(&net, &node));
    println!("[Step 1/4] the certificate verifies");
    assert!(verify_cert(&public, &net, &node, &sig));
    println!("[Step 2/4] not for another network");
    assert!(!verify_cert(&public, &other_net, &node, &sig));
    println!("[Step 3/4] not for another node");
    assert!(!verify_cert(
        &public,
        &net,
        &NodeKey::generate().public(),
        &sig
    ));
    println!("[Step 4/4] not under another recovery key, nor a broken signature");
    assert!(!verify_cert(
        &phrase_key(8).verifying_key().to_bytes(),
        &net,
        &node,
        &sig
    ));
    let mut bad = sig;
    bad[0] ^= 1;
    assert!(!verify_cert(&public, &net, &node, &bad));
}

#[test]
fn a_certificate_is_not_an_admission() {
    let k = phrase_key(7);
    let net = [1u8; 32];
    let dev = NodeKey::generate();
    let sig = sign(&k, &cert_message(&net, &dev.public()));
    let a = Admission {
        pubkey: dev.public(),
        name: "phone".into(),
        ts: 20,
        sig,
    };
    assert!(!a.verify(&k.verifying_key().to_bytes(), &net));
}

#[test]
fn any_member_lets_in_a_device_that_proves_the_phrase() {
    let (mut m, _me, _host) = network();
    assert!(m.is_guest(), "a storing guest decides nothing by itself");
    let dev = NodeKey::generate();
    let a = admission(&phrase_key(7), &m.network_id(), &dev, 20);
    println!("[Step 1/2] the guest takes the admission");
    assert!(m.admit(&a, NOW).unwrap());
    let got = m.get(&dev.node_id()).expect("admitted");
    assert_eq!(got.private, PrivateAccess::Full);
    assert!(got.manages);
    assert_eq!(got.name, "phone");
    assert_eq!(
        m.change_of(&dev.node_id()),
        Some(&Change {
            node_id: dev.node_id(),
            state: MemberState::Full,
            stores: false,
            stores_ts: None,
            ts: 20,
            by: dev.node_id(),
        })
    );
    println!("[Step 2/2] the admitted device may manage");
    assert!(m.may(&dev.node_id(), octo_net::access::Action::Manage));
    assert!(
        !m.admit(&a, NOW).unwrap(),
        "the same admission again changes nothing"
    );
}

#[test]
fn an_admission_that_does_not_prove_the_phrase_is_refused() {
    let (mut m, _me, _host) = network();
    let net = m.network_id();
    let dev = NodeKey::generate();
    println!("[Step 1/4] another phrase");
    assert!(
        !m.admit(&admission(&phrase_key(8), &net, &dev, 20), NOW)
            .unwrap()
    );
    println!("[Step 2/4] another network");
    assert!(
        !m.admit(&admission(&phrase_key(7), &[9u8; 32], &dev, 20), NOW)
            .unwrap()
    );
    println!("[Step 3/4] a changed name or time");
    let mut a = admission(&phrase_key(7), &net, &dev, 20);
    a.name = "laptop".into();
    assert!(!m.admit(&a, NOW).unwrap());
    let mut a = admission(&phrase_key(7), &net, &dev, 20);
    a.ts = 21;
    assert!(!m.admit(&a, NOW).unwrap());
    println!("[Step 4/4] another key");
    let mut a = admission(&phrase_key(7), &net, &dev, 20);
    a.pubkey = NodeKey::generate().public();
    assert!(!m.admit(&a, NOW).unwrap());
    assert!(m.get(&dev.node_id()).is_none());
}

#[test]
fn no_admission_without_a_recovery_key_on_record() {
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let dev = NodeKey::generate();
    let a = admission(&phrase_key(7), &m.network_id(), &dev, 20);
    assert!(!m.admit(&a, NOW).unwrap());
    assert!(m.get(&dev.node_id()).is_none());
}

#[test]
fn after_a_new_phrase_the_old_one_admits_nobody() {
    let (mut m, _me, host) = network();
    let rec = Recovery {
        key: phrase_key(8).verifying_key().to_bytes(),
        net_sig: sign(&phrase_key(8), &net_message(&m.network_id())),
        ts: 11,
        by: host.node_id(),
    };
    assert!(m.apply_recovery(Some(&host.node_id()), rec).unwrap());
    let dev = NodeKey::generate();
    assert!(
        !m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 20), NOW)
            .unwrap()
    );
    assert!(
        m.admit(&admission(&phrase_key(8), &m.network_id(), &dev, 20), NOW)
            .unwrap()
    );
}

#[test]
fn a_replayed_admission_does_not_undo_a_later_removal() {
    let (mut m, _me, host) = network();
    let dev = NodeKey::generate();
    let a = admission(&phrase_key(7), &m.network_id(), &dev, 20);
    assert!(m.admit(&a, NOW).unwrap());
    println!("[Step 1/2] the host removes the device later");
    let removal = Change {
        node_id: dev.node_id(),
        state: MemberState::Removed,
        stores: false,
        stores_ts: None,
        ts: 30,
        by: host.node_id(),
    };
    assert!(m.apply_change(&host.node_id(), &removal).unwrap());
    assert!(m.is_removed(&dev.node_id()));
    println!("[Step 2/2] the old admission, sent again, changes nothing");
    assert!(!m.admit(&a, NOW).unwrap());
    assert!(m.is_removed(&dev.node_id()));
    assert!(m.get(&dev.node_id()).is_none());
}

#[test]
fn an_admission_raises_a_member_that_proves_the_phrase() {
    let (mut m, _me, host) = network();
    let dev = NodeKey::generate();
    let mut g = Member::new(dev.public(), "phone");
    g.private = PrivateAccess::None;
    m.add(g).unwrap();
    let guest = Change {
        node_id: dev.node_id(),
        state: MemberState::Public,
        stores: false,
        stores_ts: None,
        ts: 15,
        by: host.node_id(),
    };
    assert!(m.apply_change(&host.node_id(), &guest).unwrap());
    println!("[Step 1/2] an admission older than the decision on record is refused");
    assert!(
        !m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 14), NOW)
            .unwrap()
    );
    assert_eq!(m.get(&dev.node_id()).unwrap().private, PrivateAccess::None);
    println!("[Step 2/2] a newer one makes it full");
    assert!(
        m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 16), NOW)
            .unwrap()
    );
    let got = m.get(&dev.node_id()).unwrap();
    assert_eq!(got.private, PrivateAccess::Full);
    assert!(got.manages);
}

#[test]
fn an_admission_survives_the_wire() {
    let (m, _me, _host) = network();
    let dev = NodeKey::generate();
    let a = admission(&phrase_key(7), &m.network_id(), &dev, 20);
    let back: Admission = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert_eq!(back, a);
    assert!(back.verify(&phrase_key(7).verifying_key().to_bytes(), &m.network_id()));
}

#[test]
fn an_admission_from_far_in_the_future_is_refused() {
    // Such a decision could never be undone by a removal made now.
    let (mut m, _me, _host) = network();
    let dev = NodeKey::generate();
    let day = 24 * 60 * 60 * 1000;
    let far = admission(&phrase_key(7), &m.network_id(), &dev, NOW + day + 1);
    assert!(!m.admit(&far, NOW).unwrap());
    let near = admission(&phrase_key(7), &m.network_id(), &dev, NOW + day);
    assert!(m.admit(&near, NOW).unwrap());
}

#[test]
fn a_removal_heard_before_the_admission_still_wins() {
    // This member was offline while the device was admitted and removed: it hears the removal
    // of a device it never knew first, then the old admission.
    let (mut m, _me, host) = network();
    let dev = NodeKey::generate();
    let removal = Change {
        node_id: dev.node_id(),
        state: MemberState::Removed,
        stores: false,
        stores_ts: None,
        ts: 30,
        by: host.node_id(),
    };
    assert!(
        !m.apply_change(&host.node_id(), &removal).unwrap(),
        "kept, but nobody here changed"
    );
    assert_eq!(m.change_of(&dev.node_id()), Some(&removal));
    assert!(
        !m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 20), NOW)
            .unwrap()
    );
    assert!(m.get(&dev.node_id()).is_none());
    println!("a newer admission (the phrase typed again) lets it back in");
    assert!(
        m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 31), NOW)
            .unwrap()
    );
    assert_eq!(m.get(&dev.node_id()).unwrap().private, PrivateAccess::Full);
}

#[test]
fn a_removed_device_that_types_the_phrase_again_is_back_and_manages() {
    let (mut m, _me, host) = network();
    let dev = NodeKey::generate();
    assert!(
        m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 20), NOW)
            .unwrap()
    );
    let removal = Change {
        node_id: dev.node_id(),
        state: MemberState::Removed,
        stores: false,
        stores_ts: None,
        ts: 30,
        by: host.node_id(),
    };
    assert!(m.apply_change(&host.node_id(), &removal).unwrap());
    assert!(
        m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 31), NOW)
            .unwrap()
    );
    assert!(!m.is_removed(&dev.node_id()));
    let got = m.get(&dev.node_id()).unwrap();
    assert_eq!(got.private, PrivateAccess::Full);
    assert!(got.manages);
}

#[test]
fn a_managed_member_that_proves_the_phrase_manages_again() {
    let (mut m, _me, _host) = network();
    let dev = NodeKey::generate();
    let mut g = Member::new(dev.public(), "phone");
    g.manages = false;
    m.add(g).unwrap();
    assert!(
        m.admit(&admission(&phrase_key(7), &m.network_id(), &dev, 20), NOW)
            .unwrap()
    );
    assert!(m.get(&dev.node_id()).unwrap().manages);
}

#[test]
fn this_device_does_not_admit_itself_here() {
    let (mut m, me, _host) = network();
    assert!(
        !m.admit(&admission(&phrase_key(7), &m.network_id(), &me, 20), NOW)
            .unwrap()
    );
    assert!(m.get(&me.node_id()).is_none());
}

#[test]
fn an_admitted_device_gets_only_what_the_phrase_signed() {
    // Fields that are not signed are not on the wire: anything else a passing member adds is
    // ignored, and the device is named and dated here.
    let (mut m, _me, _host) = network();
    let dev = NodeKey::generate();
    let a = admission(&phrase_key(7), &m.network_id(), &dev, 20);
    let mut v = serde_json::to_value(&a).unwrap();
    v["agents"] = true.into();
    v["added_at"] = 1.into();
    v["manages"] = false.into();
    let a: Admission = serde_json::from_value(v).unwrap();
    assert!(m.admit(&a, NOW).unwrap());
    let got = m.get(&dev.node_id()).unwrap();
    assert!(!got.agents);
    assert!(got.manages);
    assert_ne!(got.added_at, 1);
    assert_eq!(got.name, "phone");
}

#[test]
fn an_admission_with_a_bad_name_is_refused() {
    let (mut m, _me, _host) = network();
    let dev = NodeKey::generate();
    let k = phrase_key(7);
    let name = "a\nb";
    let sig = sign(
        &k,
        &Admission::message(&m.network_id(), &dev.public(), name, 20),
    );
    let a = Admission {
        pubkey: dev.public(),
        name: name.into(),
        ts: 20,
        sig,
    };
    assert!(!m.admit(&a, NOW).unwrap());
}

#[test]
fn an_admission_taken_is_kept_to_pass_on_until_a_later_decision() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("membership.json");
    let (me, host) = (NodeKey::generate(), NodeKey::generate());
    let mut m = Membership::load_or_create(&path).unwrap();
    let mut h = Member::new(host.public(), "host");
    h.private = PrivateAccess::Full;
    m.add(h).unwrap();
    m.set_me(me.node_id());
    let rec = Recovery {
        key: phrase_key(7).verifying_key().to_bytes(),
        net_sig: sign(&phrase_key(7), &net_message(&m.network_id())),
        ts: 10,
        by: host.node_id(),
    };
    assert!(m.apply_recovery(Some(&host.node_id()), rec).unwrap());
    let dev = NodeKey::generate();
    let a = admission(&phrase_key(7), &m.network_id(), &dev, 20);
    assert!(m.admissions().is_empty());
    assert!(m.admit(&a, NOW).unwrap());
    println!("[Step 1/3] the admission is kept, on disk too");
    assert_eq!(m.admissions(), vec![&a]);
    let mut again = Membership::load_or_create(&path).unwrap();
    again.set_me(me.node_id());
    assert_eq!(again.admissions(), vec![&a]);
    println!("[Step 2/3] a later admission of the same device replaces it");
    let later = admission(&phrase_key(7), &m.network_id(), &dev, 25);
    assert!(m.admit(&later, NOW).unwrap());
    assert_eq!(m.admissions(), vec![&later]);
    println!("[Step 3/3] a later removal ends it");
    let removal = Change {
        node_id: dev.node_id(),
        state: MemberState::Removed,
        stores: false,
        stores_ts: None,
        ts: 30,
        by: host.node_id(),
    };
    assert!(m.apply_change(&host.node_id(), &removal).unwrap());
    assert!(m.admissions().is_empty());
    m.reset().unwrap();
    assert!(m.admissions().is_empty());
}

#[test]
fn a_self_made_decision_is_not_taken_from_an_announcement() {
    let (mut m, _me, host) = network();
    let dev = NodeKey::generate();
    let own = Change {
        node_id: dev.node_id(),
        state: MemberState::Full,
        stores: false,
        stores_ts: None,
        ts: 20,
        by: dev.node_id(),
    };
    println!("[Step 1/2] a member announcing a device that let itself in is not believed");
    let announced = Member::new(dev.public(), "phone");
    assert!(
        !m.add_announced(&host.node_id(), announced.clone(), Some(&own))
            .unwrap()
    );
    assert!(m.get(&dev.node_id()).is_none());
    println!("[Step 2/2] its admission, checked against the phrase, lets it in");
    let a = admission(&phrase_key(7), &m.network_id(), &dev, 20);
    assert!(m.admit(&a, NOW).unwrap());
    assert!(m.get(&dev.node_id()).is_some());
}
