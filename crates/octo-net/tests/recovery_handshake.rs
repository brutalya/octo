//! Recovery over the relay: a device that knows only the recovery phrase (so its recovery key
//! and certificate key) reaches any member listening on the address derived from the phrase,
//! tells a member from a stranger by its certificate, and gets in with its admission. The
//! member it reached is only a way in: it gets no say in what this device takes as decided.
mod common;
use common::*;

use octo_net::NetError;
use octo_net::access::PrivateAccess;
use octo_net::admission::{Admission, cert_message, net_message};
use octo_net::identity::{NodeId, NodeKey};
use octo_net::membership::{Change, Member, MemberState, Membership, NetworkKey, Recovery};
use octo_net::recovery::{Listener, Recovered, recover_net_id, seek};
use octo_net::relay::RelayLimits;
use octo_net::relay_client::{Event, RelayHandle};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::task::JoinHandle;

const NOW: u64 = 1_000_000;
const WAIT: Duration = Duration::from_secs(8);

fn key(seed: u8) -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[seed; 32])
}

fn sign(k: &ed25519_dalek::SigningKey, msg: &[u8]) -> [u8; 64] {
    use ed25519_dalek::Signer;
    k.sign(msg).to_bytes()
}

/// The phrase as the recovering device knows it: recovery key 7, certificate key 8.
struct Phrase {
    recovery: ed25519_dalek::SigningKey,
    cert: ed25519_dalek::SigningKey,
}

fn phrase() -> Phrase {
    Phrase {
        recovery: key(7),
        cert: key(8),
    }
}

impl Phrase {
    fn recovery_pub(&self) -> [u8; 32] {
        self.recovery.verifying_key().to_bytes()
    }
    fn cert_pub(&self) -> [u8; 32] {
        self.cert.verifying_key().to_bytes()
    }
    fn certify(&self, net: &[u8; 32], node: &NodeKey) -> [u8; 64] {
        sign(&self.cert, &cert_message(net, &node.public()))
    }
    /// What the device holding the words signs when the phrase is made.
    fn name_net(&self, net: &[u8; 32]) -> [u8; 64] {
        sign(&self.recovery, &net_message(net))
    }
}

fn admission(k: &ed25519_dalek::SigningKey, net: &[u8; 32], pubkey: [u8; 32]) -> Admission {
    Admission {
        pubkey,
        name: "phone".into(),
        ts: 500,
        sig: sign(k, &Admission::message(net, &pubkey, "phone", 500)),
    }
}

/// A network of a managing full `owner` and a storing guest `me` (the listener), with the
/// recovery key of the phrase on record.
fn network(p: &Phrase) -> (Membership, NodeKey, NodeKey) {
    let mut m = Membership::ephemeral(NetworkKey::generate());
    let (me, owner) = (NodeKey::generate(), NodeKey::generate());
    let mut o = Member::new(owner.public(), "owner");
    o.private = PrivateAccess::Full;
    o.manages = true;
    m.add(o).unwrap();
    m.set_me(me.node_id());
    let rec = Recovery {
        key: p.recovery_pub(),
        net_sig: p.name_net(&m.network_id()),
        ts: 10,
        by: owner.node_id(),
    };
    assert!(m.apply_recovery(Some(&owner.node_id()), rec).unwrap());
    (m, me, owner)
}

/// What a listening member heard: the admissions it took.
type Taken = Arc<Mutex<Vec<Admission>>>;

/// A member listening on the phrase's recovery address with its certificate.
fn listen(
    addr: SocketAddr,
    node: NodeKey,
    cert: [u8; 64],
    membership: Arc<Mutex<Membership>>,
) -> (Taken, JoinHandle<()>) {
    let net = membership.lock().unwrap().network_id();
    listen_with(addr, node, cert, phrase().name_net(&net), membership)
}

fn listen_with(
    addr: SocketAddr,
    node: NodeKey,
    cert: [u8; 64],
    net_sig: [u8; 64],
    membership: Arc<Mutex<Membership>>,
) -> (Taken, JoinHandle<()>) {
    let taken: Taken = Arc::default();
    let t = taken.clone();
    let task = tokio::spawn(async move {
        let recovery = membership.lock().unwrap().recovery().unwrap().key;
        let mut cfg = fast_cfg(addr, &node, recover_net_id(&recovery));
        cfg.listen = true;
        let mut relay = RelayHandle::connect(cfg);
        relay.wait_online(Duration::from_secs(5)).await.unwrap();
        let mut l = Listener::new(node, cert, net_sig, "storage");
        while let Some(ev) = relay.recv().await {
            let Event::Frame { from, payload } = ev else {
                continue;
            };
            let heard = {
                let mut m = membership.lock().unwrap();
                l.recv(&mut m, from, &payload, NOW)
            };
            if let Some(a) = heard.admitted {
                t.lock().unwrap().push(a);
            }
            if let Some(f) = heard.reply {
                let _ = relay.send(from, f).await;
            }
        }
    });
    (taken, task)
}

async fn seek_with(
    addr: SocketAddr,
    p: &Phrase,
    dev: &NodeKey,
    signer: &ed25519_dalek::SigningKey,
    pubkey: [u8; 32],
) -> octo_net::Result<Recovered> {
    seek(
        &url(addr),
        dev,
        &p.recovery_pub(),
        &p.cert_pub(),
        |net| admission(signer, net, pubkey),
        WAIT,
    )
    .await
}

#[tokio::test]
async fn a_device_with_the_phrase_finds_a_member_and_gets_in() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, owner) = network(&p);
    let net = m.network_id();
    let cert = p.certify(&net, &me);
    let m = Arc::new(Mutex::new(m));
    let (taken, _l) = listen(addr, me.clone(), cert, m.clone());

    let dev = NodeKey::generate();
    let got = seek_with(addr, &p, &dev, &p.recovery, dev.public())
        .await
        .unwrap();

    assert_eq!(got.network_id(), net);
    assert_eq!(got.listener, me.node_id());
    // When and by whom the phrase in force was made, to date the master key from the words.
    assert_eq!(got.phrase_made, (10, owner.node_id()));
    let own = got.own_change();
    assert_eq!(
        (own.node_id, own.state, own.ts, own.by),
        (dev.node_id(), MemberState::Full, 500, dev.node_id())
    );
    let ids: Vec<NodeId> = got.members.iter().map(|m| m.node_id).collect();
    assert!(ids.contains(&owner.node_id()));
    assert!(ids.contains(&me.node_id()));
    assert!(!ids.contains(&dev.node_id()));
    let o = got.members.iter().find(|x| x.node_id == owner.node_id());
    assert!(o.is_some_and(|o| o.private == PrivateAccess::Full && o.manages));

    let m = m.lock().unwrap();
    let d = m.get(&dev.node_id()).expect("admitted");
    assert!(d.private == PrivateAccess::Full && d.manages);
    assert_eq!(taken.lock().unwrap().len(), 1);
    assert_eq!(taken.lock().unwrap()[0].pubkey, dev.public());
}

#[tokio::test]
async fn the_member_reached_gets_no_say_by_being_reached() {
    // The listener could be a removed device that still holds the master key (so it can sign
    // certificates): whatever it says about itself, it starts as a guest that decides nothing.
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, _owner) = network(&p);
    let cert = p.certify(&m.network_id(), &me);
    let (_t, _l) = listen(addr, me.clone(), cert, Arc::new(Mutex::new(m)));

    let dev = NodeKey::generate();
    let got = seek_with(addr, &p, &dev, &p.recovery, dev.public())
        .await
        .unwrap();
    let l = got.members.iter().find(|x| x.node_id == me.node_id());
    assert!(l.is_some_and(|l| l.private == PrivateAccess::None));
}

#[tokio::test]
async fn the_recovered_network_is_adopted_with_this_device_full_and_managing() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, owner) = network(&p);
    let net = m.network_id();
    let cert = p.certify(&net, &me);
    let (_t, _l) = listen(addr, me.clone(), cert, Arc::new(Mutex::new(m)));

    let dev = NodeKey::generate();
    let got = seek_with(addr, &p, &dev, &p.recovery, dev.public())
        .await
        .unwrap();
    let mut mine = Membership::ephemeral(NetworkKey::generate());
    mine.set_me(dev.node_id());
    got.adopt(&mut mine).unwrap();
    assert_eq!(mine.network_id(), net);
    assert!(mine.get(&owner.node_id()).is_some());
    assert!(
        mine.own_state()
            .is_some_and(|c| c.state == MemberState::Full)
    );
}

#[tokio::test]
async fn a_listener_without_a_valid_certificate_is_passed_over() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    // A stranger on the address: same recovery key on record, certificate by another key.
    let (sm, stranger, _) = network(&p);
    let forged = sign(&key(9), &cert_message(&sm.network_id(), &stranger.public()));
    let (s_taken, _s) = listen(addr, stranger.clone(), forged, Arc::new(Mutex::new(sm)));
    let (m, me, _) = network(&p);
    let cert = p.certify(&m.network_id(), &me);
    let (taken, _l) = listen(addr, me.clone(), cert, Arc::new(Mutex::new(m)));

    let dev = NodeKey::generate();
    for _ in 0..3 {
        let got = seek_with(addr, &p, &dev, &p.recovery, dev.public())
            .await
            .unwrap();
        assert_eq!(got.listener, me.node_id());
    }
    assert!(s_taken.lock().unwrap().is_empty());
    assert!(!taken.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_certificate_of_another_member_key_does_not_pass() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, owner) = network(&p);
    // A real certificate, but of the owner, replayed by `me`.
    let cert = p.certify(&m.network_id(), &owner);
    let (taken, _l) = listen(addr, me, cert, Arc::new(Mutex::new(m)));
    let dev = NodeKey::generate();
    let e = seek_with(addr, &p, &dev, &p.recovery, dev.public()).await;
    assert!(matches!(e, Err(NetError::Timeout)), "{e:?}");
    assert!(taken.lock().unwrap().is_empty());
}

#[tokio::test]
async fn an_admission_signed_without_the_phrase_is_refused() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, _) = network(&p);
    let cert = p.certify(&m.network_id(), &me);
    let m = Arc::new(Mutex::new(m));
    let (taken, _l) = listen(addr, me, cert, m.clone());
    let dev = NodeKey::generate();
    // Signed with the certificate key: a device that held only the master key.
    let e = seek_with(addr, &p, &dev, &p.cert, dev.public()).await;
    assert!(matches!(e, Err(NetError::Pairing(_))), "{e:?}");
    assert!(taken.lock().unwrap().is_empty());
    assert!(m.lock().unwrap().get(&dev.node_id()).is_none());
}

#[tokio::test]
async fn an_admission_of_another_device_key_is_refused() {
    // A captured admission does not let another device in under its own key.
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, _) = network(&p);
    let cert = p.certify(&m.network_id(), &me);
    let m = Arc::new(Mutex::new(m));
    let (taken, _l) = listen(addr, me, cert, m.clone());
    let (dev, victim) = (NodeKey::generate(), NodeKey::generate());
    let e = seek_with(addr, &p, &dev, &p.recovery, victim.public()).await;
    assert!(matches!(e, Err(NetError::Pairing(_))), "{e:?}");
    assert!(taken.lock().unwrap().is_empty());
    assert!(m.lock().unwrap().get(&victim.node_id()).is_none());
}

#[tokio::test]
async fn a_removed_device_is_not_let_back_in_by_an_old_admission() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (mut m, me, owner) = network(&p);
    let dev = NodeKey::generate();
    let removal = Change {
        node_id: dev.node_id(),
        state: MemberState::Removed,
        stores: false,
        stores_ts: None,
        ts: 900,
        by: owner.node_id(),
    };
    m.apply_change(&owner.node_id(), &removal).unwrap();
    let cert = p.certify(&m.network_id(), &me);
    let (taken, _l) = listen(addr, me, cert, Arc::new(Mutex::new(m)));
    let e = seek_with(addr, &p, &dev, &p.recovery, dev.public()).await;
    assert!(matches!(e, Err(NetError::Pairing(_))), "{e:?}");
    assert!(taken.lock().unwrap().is_empty());
}

#[tokio::test]
async fn asking_again_after_getting_in_gets_the_network_again() {
    // The answer was lost: the device tries again with the same admission.
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, _) = network(&p);
    let net = m.network_id();
    let cert = p.certify(&net, &me);
    let (taken, _l) = listen(addr, me, cert, Arc::new(Mutex::new(m)));
    let dev = NodeKey::generate();
    for _ in 0..2 {
        let got = seek_with(addr, &p, &dev, &p.recovery, dev.public())
            .await
            .unwrap();
        assert_eq!(got.network_id(), net);
    }
    assert_eq!(taken.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn with_nobody_listening_seeking_ends_at_its_deadline() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let dev = NodeKey::generate();
    let started = tokio::time::Instant::now();
    let e = seek(
        &url(addr),
        &dev,
        &p.recovery_pub(),
        &p.cert_pub(),
        |net| admission(&p.recovery, net, dev.public()),
        Duration::from_secs(2),
    )
    .await;
    assert!(matches!(e, Err(NetError::Timeout)), "{e:?}");
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn another_phrase_reaches_nobody() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, _) = network(&p);
    let cert = p.certify(&m.network_id(), &me);
    let (taken, _l) = listen(addr, me, cert, Arc::new(Mutex::new(m)));
    let other = Phrase {
        recovery: key(17),
        cert: key(18),
    };
    let dev = NodeKey::generate();
    let e = seek(
        &url(addr),
        &dev,
        &other.recovery_pub(),
        &other.cert_pub(),
        |net| admission(&other.recovery, net, dev.public()),
        Duration::from_secs(2),
    )
    .await;
    assert!(matches!(e, Err(NetError::Timeout)), "{e:?}");
    assert!(taken.lock().unwrap().is_empty());
}

#[test]
fn the_recovery_address_is_fixed_and_belongs_to_its_key() {
    let p = phrase();
    let a = recover_net_id(&p.recovery_pub());
    assert_eq!(a, recover_net_id(&p.recovery_pub()));
    assert_ne!(a, recover_net_id(&key(17).verifying_key().to_bytes()));
    // A recovery address is no network id of the key itself.
    assert_ne!(a, p.recovery_pub());
}

#[test]
fn a_listener_ignores_garbage_and_strangers_frames() {
    let p = phrase();
    let (mut m, me, _) = network(&p);
    let cert = p.certify(&m.network_id(), &me);
    let net_sig = p.name_net(&m.network_id());
    let mut l = Listener::new(me, cert, net_sig, "storage");
    let from = NodeKey::generate().node_id();
    for f in [
        vec![],
        vec![1],
        vec![99, 0x31],
        vec![1, 0x33, 1, 2, 3],
        vec![1, 0x34, 9, 9],
        vec![1, 0x77],
    ] {
        let h = l.recv(&mut m, from, &f, NOW);
        assert!(h.admitted.is_none() && h.reply.is_none(), "{f:?}");
    }
}

#[tokio::test]
async fn a_listener_that_refuses_does_not_end_the_search() {
    // One copy of the network has this device removed (or could not save): another lets it in.
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, me, owner) = network(&p);
    let dev = NodeKey::generate();
    let mut removed = m.clone();
    let removal = Change {
        node_id: dev.node_id(),
        state: MemberState::Removed,
        stores: false,
        stores_ts: None,
        ts: 900,
        by: owner.node_id(),
    };
    removed.apply_change(&owner.node_id(), &removal).unwrap();
    let other = NodeKey::generate();
    removed.set_me(other.node_id());
    let net = m.network_id();
    let (r_taken, _r) = listen(
        addr,
        other.clone(),
        p.certify(&net, &other),
        Arc::new(Mutex::new(removed)),
    );
    let (taken, _l) = listen(
        addr,
        me.clone(),
        p.certify(&net, &me),
        Arc::new(Mutex::new(m)),
    );
    let got = seek_with(addr, &p, &dev, &p.recovery, dev.public())
        .await
        .unwrap();
    assert_eq!(got.listener, me.node_id());
    assert!(r_taken.lock().unwrap().is_empty());
    assert_eq!(taken.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_certified_listener_of_a_network_the_phrase_does_not_name_is_passed_over() {
    // A removed device holds the certificate key, so it can certify itself for a network of
    // its own; it cannot name that network with the recovery key.
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (fake, removed, _) = network(&p);
    let net = fake.network_id();
    let cert = p.certify(&net, &removed);
    let by_cert_key = sign(&p.cert, &net_message(&net));
    let fake = Arc::new(Mutex::new(fake));
    let (taken, _l) = listen_with(addr, removed, cert, by_cert_key, fake.clone());
    let dev = NodeKey::generate();
    let e = seek(
        &url(addr),
        &dev,
        &p.recovery_pub(),
        &p.cert_pub(),
        |net| admission(&p.recovery, net, dev.public()),
        Duration::from_secs(3),
    )
    .await;
    assert!(matches!(e, Err(NetError::Timeout)), "{e:?}");
    assert!(taken.lock().unwrap().is_empty());
    assert!(fake.lock().unwrap().get(&dev.node_id()).is_none());
}

/// A listener that answers as scripted: `hello` as its msg2 payload, `reply` sealed after msg3.
fn scripted(
    addr: SocketAddr,
    p: &Phrase,
    hello: serde_json::Value,
    reply: serde_json::Value,
) -> (NodeKey, JoinHandle<()>) {
    let dir = tempfile::tempdir().unwrap();
    let secret = [42u8; 32];
    std::fs::write(dir.path().join("node.key"), secret).unwrap();
    let node = NodeKey::load_or_create(&dir.path().join("node.key")).unwrap();
    let recovery = p.recovery_pub();
    let n = node.clone();
    let task = tokio::spawn(async move {
        let mut cfg = fast_cfg(addr, &n, recover_net_id(&recovery));
        cfg.listen = true;
        let mut relay = RelayHandle::connect(cfg);
        relay.wait_online(Duration::from_secs(5)).await.unwrap();
        let mut hs = None;
        let mut buf = vec![0u8; 65535];
        while let Some(ev) = relay.recv().await {
            let Event::Frame { from, payload } = ev else {
                continue;
            };
            match payload.as_slice() {
                [1, 0x30] => relay.send(from, vec![1, 0x31]).await.unwrap(),
                [1, 0x32, body @ ..] => {
                    let pro = [b"octo-recover-v1".as_slice(), &recovery].concat();
                    let mut h = snow::Builder::new(octo_net::XX_PARAMS.parse().unwrap())
                        .local_private_key(&secret)
                        .unwrap()
                        .prologue(&pro)
                        .unwrap()
                        .build_responder()
                        .unwrap();
                    h.read_message(body, &mut buf).unwrap();
                    let n = h
                        .write_message(&serde_json::to_vec(&hello).unwrap(), &mut buf)
                        .unwrap();
                    let mut f = vec![1, 0x33];
                    f.extend_from_slice(&buf[..n]);
                    relay.send(from, f).await.unwrap();
                    hs = Some(h);
                }
                [1, 0x34, body @ ..] => {
                    let Some(mut h) = hs.take() else { continue };
                    h.read_message(body, &mut buf).unwrap();
                    let mut t = h.into_transport_mode().unwrap();
                    let n = t
                        .write_message(&serde_json::to_vec(&reply).unwrap(), &mut buf)
                        .unwrap();
                    let mut f = vec![1, 0x35];
                    f.extend_from_slice(&buf[..n]);
                    relay.send(from, f).await.unwrap();
                }
                _ => {}
            }
        }
        drop(dir);
    });
    (node, task)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[tokio::test]
async fn a_welcome_with_a_key_of_another_network_is_not_taken() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, _, owner) = network(&p);
    let net = m.network_id();
    let node_pub = {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("k"), [42u8; 32]).unwrap();
        NodeKey::load_or_create(&dir.path().join("k"))
            .unwrap()
            .public()
    };
    let hello = serde_json::json!({
        "net": hex(&net),
        "net_sig": hex(&p.name_net(&net)),
        "cert": hex(&sign(&p.cert, &cert_message(&net, &node_pub))),
        "name": "storage",
    });
    let reply = serde_json::json!({
        "t": "welcome",
        "members": [Member::new(owner.public(), "owner")],
        "network_key": hex(&[5u8; 32]),
        "phrase_ts": 10,
        "phrase_by": owner.node_id(),
    });
    let (_node, _l) = scripted(addr, &p, hello, reply);
    let dev = NodeKey::generate();
    let e = seek(
        &url(addr),
        &dev,
        &p.recovery_pub(),
        &p.cert_pub(),
        |net| admission(&p.recovery, net, dev.public()),
        Duration::from_secs(3),
    )
    .await;
    assert!(matches!(e, Err(NetError::Timeout)), "{e:?}");
}

#[tokio::test]
async fn a_listener_that_lists_itself_as_full_is_still_a_guest() {
    let p = phrase();
    let (addr, _relay) = spawn_relay(RelayLimits::default()).await;
    let (m, _, owner) = network(&p);
    let net = m.network_id();
    let node_pub = {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("k"), [42u8; 32]).unwrap();
        NodeKey::load_or_create(&dir.path().join("k"))
            .unwrap()
            .public()
    };
    let mut me_full = Member::new(node_pub, "storage");
    me_full.private = PrivateAccess::Full;
    let hello = serde_json::json!({
        "net": hex(&net),
        "net_sig": hex(&p.name_net(&net)),
        "cert": hex(&sign(&p.cert, &cert_message(&net, &node_pub))),
        "name": "storage",
    });
    let reply = serde_json::json!({
        "t": "welcome",
        "members": [me_full, Member::new(owner.public(), "owner")],
        "network_key": hex(m.network_key().as_bytes()),
        "phrase_ts": 10,
        "phrase_by": owner.node_id(),
    });
    let (node, _l) = scripted(addr, &p, hello, reply);
    let dev = NodeKey::generate();
    let got = seek_with(addr, &p, &dev, &p.recovery, dev.public())
        .await
        .unwrap();
    let l: Vec<&Member> = got
        .members
        .iter()
        .filter(|x| x.node_id == node.node_id())
        .collect();
    assert_eq!(l.len(), 1);
    assert_eq!(l[0].private, PrivateAccess::None);
}

#[test]
fn a_full_listener_drops_its_oldest_handshake() {
    let p = phrase();
    let (mut m, me, _) = network(&p);
    let net = m.network_id();
    let mut l = Listener::new(
        me.clone(),
        p.certify(&net, &me),
        p.name_net(&net),
        "storage",
    );
    let pro = [b"octo-recover-v1".as_slice(), &p.recovery_pub()].concat();
    let mut buf = vec![0u8; 65535];
    // Nine devices start; the first is dropped, the last finishes.
    let mut started = Vec::new();
    for _ in 0..9 {
        let b = snow::Builder::new(octo_net::XX_PARAMS.parse().unwrap());
        let kp = b.generate_keypair().unwrap();
        let mut h = snow::Builder::new(octo_net::XX_PARAMS.parse().unwrap())
            .local_private_key(&kp.private)
            .unwrap()
            .prologue(&pro)
            .unwrap()
            .build_initiator()
            .unwrap();
        let n = h.write_message(&[], &mut buf).unwrap();
        let mut f = vec![1, 0x32];
        f.extend_from_slice(&buf[..n]);
        let pubkey: [u8; 32] = kp.public.clone().try_into().unwrap();
        let from = NodeId::from_pubkey(&pubkey);
        let heard = l.recv(&mut m, from, &f, NOW);
        let msg2 = heard.reply.expect("msg2");
        h.read_message(&msg2[2..], &mut buf).unwrap();
        started.push((h, pubkey, from));
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut finish = |(mut h, pubkey, from): (snow::HandshakeState, [u8; 32], NodeId)| {
        let a = serde_json::to_vec(&admission(&p.recovery, &net, pubkey)).unwrap();
        let n = h.write_message(&a, &mut buf).unwrap();
        let mut f = vec![1, 0x34];
        f.extend_from_slice(&buf[..n]);
        l.recv(&mut m, from, &f, NOW)
    };
    let last = started.pop().unwrap();
    let first = started.remove(0);
    assert!(finish(first).reply.is_none());
    let h = finish(last);
    assert!(h.reply.is_some() && h.admitted.is_some());
}
