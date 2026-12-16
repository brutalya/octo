mod common;
use common::*;
use octo_net::identity::NodeKey;
use octo_net::membership::Membership;
use octo_net::pairing::{PairHost, PairingCode, join, sas_from_hash, xx_state};
use octo_net::relay::RelayLimits;
use std::time::Duration;

const TTL: Duration = Duration::from_secs(300);

#[test]
fn code_roundtrip() {
    let k = NodeKey::generate();
    let t = octo_net::pairing::PairingToken::generate(k.node_id());
    let c = PairingCode {
        relay_url: "ws://h:1/relay".into(),
        token: t,
    };
    let s = c.to_string();
    assert!(s.starts_with("ws://h:1/relay#"));
    assert_eq!(PairingCode::parse(&s).unwrap().token, c.token);
    assert!(PairingCode::parse("no-hash").is_err());
    assert!(PairingCode::parse("ws://x#zzz").is_err());
}

#[test]
fn code_requires_ws_scheme_and_debug_is_redacted() {
    let k = NodeKey::generate();
    let t = octo_net::pairing::PairingToken::generate(k.node_id());
    let tok = t.to_string();
    for bad in ["http://h/relay", "h:1/relay", "file:///x", ""] {
        assert!(
            PairingCode::parse(&format!("{bad}#{tok}")).is_err(),
            "{bad}"
        );
    }
    assert!(PairingCode::parse(&format!("wss://h/relay#{tok}")).is_ok());
    let c = PairingCode::parse(&format!("ws://h/relay#{tok}")).unwrap();
    assert!(!format!("{c:?}").contains(&tok[26..]));
    assert!(!format!("{:?}", c.token).contains(&tok[26..]));
}

#[tokio::test]
async fn join_rejects_invalid_names() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let host = PairHost::start(&url(addr), &NodeKey::generate(), "a", TTL)
        .await
        .unwrap();
    let k = NodeKey::generate();
    for name in ["bad\nname".to_string(), "x".repeat(65)] {
        assert!(
            join(&host.code(), &k, &name, Duration::from_millis(300))
                .await
                .is_err()
        );
    }
}

#[tokio::test]
async fn failed_welcome_send_does_not_add_member() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut ma = Membership::ephemeral(octo_net::membership::NetworkKey::generate());
    // A member list too large for one relay frame makes the welcome send fail.
    for _ in 0..400 {
        ma.add(octo_net::membership::Member::new(
            NodeKey::generate().public(),
            &"n".repeat(64),
        ))
        .unwrap();
    }
    let mut host = PairHost::start(&url(addr), &ka, "a", TTL).await.unwrap();
    let code = host.code();
    let joiner = tokio::spawn(async move {
        let p = join(&code, &kb, "b", Duration::from_secs(3)).await.unwrap();
        let mut mb = Membership::ephemeral(octo_net::membership::NetworkKey::generate());
        let _ = p.finish(true, &mut mb).await;
    });
    let hp = host.wait_peer().await.unwrap();
    let peer = hp.peer_node_id();
    let r = hp
        .finish(true, octo_net::membership::Trust::Public, &mut ma)
        .await;
    assert!(r.is_err());
    assert!(ma.get(&peer).is_none());
    let _ = joiner.await;
}

/// Drive XX by hand. Returns (initiator hash, responder hash).
fn xx(
    secret: &[u8; 16],
    ki: &NodeKey,
    si: &[u8; 16],
    kr: &NodeKey,
    sr: &[u8; 16],
) -> Option<(Vec<u8>, Vec<u8>)> {
    let _ = secret;
    let mut i = xx_state(true, ki, si).unwrap();
    let mut r = xx_state(false, kr, sr).unwrap();
    let (mut buf, mut pl) = ([0u8; 1024], [0u8; 1024]);
    let n = i.write_message(&[], &mut buf).ok()?;
    r.read_message(&buf[..n], &mut pl).ok()?;
    let n = r.write_message(&[], &mut buf).ok()?;
    i.read_message(&buf[..n], &mut pl).ok()?;
    let n = i.write_message(b"name", &mut buf).ok()?;
    r.read_message(&buf[..n], &mut pl).ok()?;
    Some((
        i.get_handshake_hash().to_vec(),
        r.get_handshake_hash().to_vec(),
    ))
}

#[test]
fn sas_equal_on_both_sides() {
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    let s = [5u8; 16];
    let (hi, hr) = xx(&s, &b, &s, &a, &s).unwrap();
    let sas = sas_from_hash(&hi);
    assert_eq!(sas, sas_from_hash(&hr));
    assert_eq!(sas.len(), 6);
    assert!(sas.bytes().all(|c| c.is_ascii_digit()));
}

#[test]
fn sas_differs_under_mitm_that_swaps_keys() {
    // Relay M knows the (leaked) pairing secret, so it can complete a handshake with each side,
    // substituting its own key: B <-> M <-> A. The two legs must show different SAS.
    let (a, b, m) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let s = [9u8; 16];
    // Leg 1: B (initiator) <-> M (responder). Leg 2: M (initiator) <-> A (responder).
    let (b_hash, m_resp_hash) = xx(&s, &b, &s, &m, &s).unwrap();
    let (m_init_hash, a_hash) = xx(&s, &m, &s, &a, &s).unwrap();
    // Each leg is self-consistent, so neither side notices from the handshake alone...
    assert_eq!(sas_from_hash(&b_hash), sas_from_hash(&m_resp_hash));
    assert_eq!(sas_from_hash(&a_hash), sas_from_hash(&m_init_hash));
    // ...but the numbers the two humans compare differ.
    assert_ne!(sas_from_hash(&b_hash), sas_from_hash(&a_hash));
}

#[test]
fn handshake_without_secret_fails() {
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    assert!(xx(&[0; 16], &b, &[1; 16], &a, &[2; 16]).is_none());
}

#[tokio::test]
async fn full_pairing_over_relay() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let d = tempfile::tempdir().unwrap();
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut ma = Membership::load_or_create(&d.path().join("a.json")).unwrap();
    let mut mb = Membership::load_or_create(&d.path().join("b.json")).unwrap();
    let mut host = PairHost::start(&url(addr), &ka, "laptop", TTL)
        .await
        .unwrap();
    let code = host.code();
    let code_s = code.to_string();

    let joiner = tokio::spawn({
        let kb = kb.clone();
        async move {
            let code = PairingCode::parse(&code_s).unwrap();
            let p = join(&code, &kb, "phone", TTL).await.unwrap();
            let sas = p.sas().to_string();
            (p, sas)
        }
    });
    let hp = host.wait_peer().await.unwrap();
    let (jp, jsas) = joiner.await.unwrap();
    assert_eq!(hp.sas(), jsas);
    assert_eq!(hp.peer_name(), "phone");
    assert_eq!(hp.peer_node_id(), kb.node_id());

    let ja = tokio::spawn(async move {
        let mut mb = mb;
        jp.finish(true, &mut mb).await.map(|_| mb)
    });
    let member = hp
        .finish(true, octo_net::membership::Trust::Public, &mut ma)
        .await
        .unwrap();
    mb = ja.await.unwrap().unwrap();
    assert_eq!(member.node_id, kb.node_id());
    // Both sides now share the network key and know each other.
    assert_eq!(ma.network_id(), mb.network_id());
    assert_eq!(ma.get(&kb.node_id()).unwrap().pubkey, kb.public());
    assert_eq!(mb.get(&ka.node_id()).unwrap().pubkey, ka.public());
    assert_eq!(mb.get(&ka.node_id()).unwrap().name, "laptop");
    // Persisted.
    assert_eq!(
        Membership::load_or_create(&d.path().join("b.json"))
            .unwrap()
            .network_id(),
        ma.network_id()
    );
}

#[tokio::test]
async fn rejection_on_host_pairs_nothing() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut ma = Membership::ephemeral(octo_net::membership::NetworkKey::generate());
    let mb = Membership::ephemeral(octo_net::membership::NetworkKey::generate());
    let before = mb.network_id();
    let mut host = PairHost::start(&url(addr), &ka, "a", TTL).await.unwrap();
    let code = host.code();
    let j = tokio::spawn(async move {
        let p = join(&code, &kb, "b", TTL).await.unwrap();
        let mut mb2 = mb;
        let r = p.finish(true, &mut mb2).await;
        (r, mb2)
    });
    let hp = host.wait_peer().await.unwrap();
    assert!(
        hp.finish(false, octo_net::membership::Trust::Public, &mut ma)
            .await
            .is_err()
    );
    let (r, mb) = j.await.unwrap();
    assert!(r.is_err());
    assert!(ma.members().is_empty());
    assert!(mb.members().is_empty());
    assert_eq!(mb.network_id(), before);
}

#[tokio::test]
async fn token_is_one_time_and_expires() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb, kc) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let mut ma = Membership::ephemeral(octo_net::membership::NetworkKey::generate());
    let mut host = PairHost::start(&url(addr), &ka, "a", TTL).await.unwrap();
    let code = host.code();
    let c2 = code.clone();
    let j = tokio::spawn(async move { join(&c2, &kb, "b", TTL).await });
    let hp = host.wait_peer().await.unwrap();
    let _jp = j.await.unwrap().unwrap();
    // A second joiner using the same code after consumption gets nowhere.
    let r = join(&code, &kc, "c", Duration::from_millis(500)).await;
    assert!(r.is_err());
    drop(hp);
    let _ = &mut ma;

    // Expiry.
    let mut h2 = PairHost::start(&url(addr), &ka, "a", Duration::from_millis(200))
        .await
        .unwrap();
    assert!(h2.wait_peer().await.is_err());
    let k4 = NodeKey::generate();
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        join(&h2.code(), &k4, "d", Duration::from_millis(500))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn wrong_token_cannot_pair() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut host = PairHost::start(&url(addr), &ka, "a", Duration::from_secs(2))
        .await
        .unwrap();
    let mut code = host.code();
    // Same host id, different secret: lands in a different relay network and handshake prologue.
    let t2 = octo_net::pairing::PairingToken::generate(ka.node_id());
    code.token = t2;
    assert!(
        join(&code, &kb, "b", Duration::from_millis(500))
            .await
            .is_err()
    );
    assert!(host.wait_peer().await.is_err());
}

#[tokio::test]
async fn already_paired_node_cannot_join() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb, kx) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let host = PairHost::start(&url(addr), &ka, "a", TTL).await.unwrap();
    let code = host.code();
    let mut mb = Membership::ephemeral(octo_net::membership::NetworkKey::generate());
    mb.add(octo_net::membership::Member::new(kx.public(), "x"))
        .unwrap();
    let p = join(&code, &kb, "b", Duration::from_millis(500)).await;
    // Joining itself is allowed to start; finishing into a non-empty membership must fail.
    if let Ok(p) = p {
        assert!(p.finish(true, &mut mb).await.is_err());
    }
}

#[test]
fn announcement_applies_only_with_known_sender() {
    use octo_net::membership::Trust;
    use octo_net::pairing::{announcement, apply_announcement};
    let (a, b, c) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let nk = octo_net::membership::NetworkKey::generate();
    let mut mb = Membership::ephemeral(nk);
    let mut ma = octo_net::membership::Member::new(a.public(), "a");
    ma.set_trust(Trust::Full);
    mb.add(ma).unwrap();
    let cm = octo_net::membership::Member::new(c.public(), "c");
    let _ = announcement(&cm).unwrap();
    assert!(apply_announcement(&mut mb, &b.node_id(), cm.clone()).is_err());
    apply_announcement(&mut mb, &a.node_id(), cm).unwrap();
    assert!(mb.get(&c.node_id()).is_some());
}

#[test]
fn code_keeps_relay_key_and_debug_hides_it() {
    let k = NodeKey::generate();
    let tok = octo_net::pairing::PairingToken::generate(k.node_id()).to_string();
    let c = PairingCode::parse(&format!("wss://h/relay?key=s3cret-key#{tok}")).unwrap();
    assert_eq!(c.relay_url, "wss://h/relay?key=s3cret-key");
    assert!(!format!("{c:?}").contains("s3cret-key"), "{c:?}");
}

#[tokio::test]
async fn pairs_through_a_private_relay() {
    let (addr, _s) = spawn_private_relay("s3cret-key").await;
    let relay_url = format!("{}?key=s3cret-key", url(addr));
    let (kh, kj) = (NodeKey::generate(), NodeKey::generate());
    let mut host = PairHost::start(&relay_url, &kh, "host", TTL).await.unwrap();
    // The joiner learns the relay (with its key) from the code alone.
    let code = PairingCode::parse(&host.code().to_string()).unwrap();
    let joiner = tokio::spawn(async move { join(&code, &kj, "b", Duration::from_secs(5)).await });
    let hp = host.wait_peer().await.unwrap();
    let jp = joiner.await.unwrap().unwrap();
    assert_eq!(hp.sas(), jp.sas());
}

// ---------------------------------------------------------------- protocol v2: ack, abort, errors

use octo_net::membership::{NetworkKey, Trust};
use octo_net::pairing::{self as pairing_mod, HostPending, JoinPending, describe};
use std::time::Instant as StdInstant;

fn eph() -> Membership {
    Membership::ephemeral(NetworkKey::generate())
}

/// How long a vanished peer is waited for in these tests (production: `PEER_GRACE`).
const GRACE: Duration = Duration::from_secs(3);

/// Host + joiner up to the SAS on both sides.
async fn handshake(
    relay_url: &str,
    host_name: &str,
) -> (HostPending, JoinPending, NodeKey, NodeKey) {
    handshake_via(relay_url, relay_url, host_name, GRACE).await
}

/// Like [`handshake`], with the joiner reaching the relay at `joiner_url` (a proxy that can
/// cut it off) and both sides waiting `grace` for a peer that is away.
async fn handshake_via(
    relay_url: &str,
    joiner_url: &str,
    host_name: &str,
    grace: Duration,
) -> (HostPending, JoinPending, NodeKey, NodeKey) {
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut host = PairHost::start(relay_url, &ka, host_name, TTL)
        .await
        .unwrap();
    let mut code = host.code();
    code.relay_url = joiner_url.to_owned();
    let kb2 = kb.clone();
    let j = tokio::spawn(async move { join(&code, &kb2, "phone", TTL).await });
    let mut hp = host.wait_peer().await.unwrap();
    let mut jp = j.await.unwrap().unwrap();
    hp.set_grace(grace);
    jp.set_grace(grace);
    (hp, jp, ka, kb)
}

#[tokio::test]
async fn joiner_sees_the_host_display_name_before_confirming() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    println!("[Step 1/2] handshake with a host named laptop");
    let (hp, jp, _, _) = handshake(&url(addr), "laptop").await;
    println!("[Step 2/2] the joiner knows the name, not only the node id");
    assert_eq!(jp.host_name(), "laptop");
    assert_eq!(hp.sas(), jp.sas());
}

#[tokio::test]
async fn host_stores_the_joiner_only_after_its_ack() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (hp, jp, _, kb) = handshake(&url(addr), "laptop").await;
    let mut ma = eph();
    println!("[Step 1/3] joiner takes the welcome but fails to save it (no ack)");
    let j = tokio::spawn(async move {
        let mut mb = eph();
        let w = jp.accept(&mut mb).await.unwrap();
        assert_eq!(w.network_name(), None);
        w.abort().await;
    });
    println!("[Step 2/3] host accepts");
    let t0 = StdInstant::now();
    let r = hp.finish(true, Trust::Full, &mut ma).await;
    j.await.unwrap();
    println!("[Step 3/3] host reports failure at once and stored nothing");
    let e = r.unwrap_err();
    assert_eq!(describe(&e), pairing_mod::NOT_FINISHED);
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert!(ma.get(&kb.node_id()).is_none());
}

#[tokio::test]
async fn joiner_that_vanishes_after_the_welcome_leaves_nothing_on_the_host() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (hp, jp, _, kb) = handshake(&url(addr), "laptop").await;
    let mut ma = eph();
    let j = tokio::spawn(async move {
        let mut mb = eph();
        // Dropped without ack or abort: the process died.
        drop(jp.accept(&mut mb).await.unwrap());
    });
    let t0 = StdInstant::now();
    let r = hp.finish(true, Trust::Public, &mut ma).await;
    j.await.unwrap();
    assert!(r.is_err());
    assert!(t0.elapsed() < Duration::from_secs(20), "{:?}", t0.elapsed());
    assert!(ma.get(&kb.node_id()).is_none());
}

#[tokio::test]
async fn ack_completes_the_pairing_on_both_sides() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (hp, jp, ka, kb) = handshake(&url(addr), "laptop").await;
    let mut ma = eph();
    let j = tokio::spawn(async move {
        let mut mb = eph();
        let w = jp.accept(&mut mb).await?;
        w.ack().await?;
        Ok::<_, octo_net::error::NetError>(mb)
    });
    let m = hp.finish(true, Trust::Public, &mut ma).await.unwrap();
    let mb = j.await.unwrap().unwrap();
    assert_eq!(m.node_id, kb.node_id());
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.get(&ka.node_id()).is_some());
}

#[tokio::test]
async fn joiner_reject_reaches_the_host_while_it_decides() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (mut hp, jp, _, _) = handshake(&url(addr), "laptop").await;
    println!("[Step 1/2] joiner rejects before the host user decided");
    jp.reject().await;
    println!("[Step 2/2] the host learns it at once");
    let e = tokio::time::timeout(Duration::from_secs(3), hp.watch())
        .await
        .expect("host must leave confirm at once");
    assert_eq!(describe(&e), pairing_mod::REJECTED);
}

#[tokio::test]
async fn host_reject_reaches_the_joiner_before_it_confirms() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (hp, mut jp, _, _) = handshake(&url(addr), "laptop").await;
    hp.reject().await;
    let e = tokio::time::timeout(Duration::from_secs(3), jp.watch())
        .await
        .expect("joiner must leave confirm at once");
    assert_eq!(describe(&e), pairing_mod::REJECTED);
}

#[tokio::test]
async fn host_reject_after_the_joiner_confirmed_is_reported() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (hp, jp, _, _) = handshake(&url(addr), "laptop").await;
    let j = tokio::spawn(async move {
        let mut mb = eph();
        jp.accept(&mut mb).await.map(|_| ())
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    hp.reject().await;
    let e = tokio::time::timeout(Duration::from_secs(3), j)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(describe(&e), pairing_mod::REJECTED);
}

#[tokio::test]
async fn second_joiner_on_one_code_is_told_it_lost() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let ka = NodeKey::generate();
    let mut host = PairHost::start(&url(addr), &ka, "laptop", TTL)
        .await
        .unwrap();
    let code = host.code();
    println!("[Step 1/3] the first joiner completes the handshake");
    let c1 = code.clone();
    let j1 = tokio::spawn(async move { join(&c1, &NodeKey::generate(), "one", TTL).await });
    let mut hp = host.wait_peer().await.unwrap();
    let _jp1 = j1.await.unwrap().unwrap();
    println!("[Step 2/3] a second joiner uses the same code while the host is in confirm");
    let watch = tokio::spawn(async move { hp.watch().await });
    let t0 = StdInstant::now();
    let r = join(&code, &NodeKey::generate(), "two", TTL).await;
    println!("[Step 3/3] it is refused at once with a clear reason");
    let e = match r {
        Err(e) => e,
        Ok(mut jp) => jp.watch().await,
    };
    assert_eq!(describe(&e), pairing_mod::TAKEN);
    assert!(t0.elapsed() < Duration::from_secs(5));
    assert!(!watch.is_finished(), "the winner's pairing goes on");
    watch.abort();
}

#[tokio::test]
async fn racing_joiners_one_wins_the_other_is_told() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let ka = NodeKey::generate();
    let mut host = PairHost::start(&url(addr), &ka, "laptop", TTL)
        .await
        .unwrap();
    let code = host.code();
    let spawn_j = |name: &'static str| {
        let c = code.clone();
        tokio::spawn(async move {
            match join(&c, &NodeKey::generate(), name, TTL).await {
                // A loser hears TAKEN; the winner hears nothing while the host decides.
                Ok(mut jp) => tokio::time::timeout(Duration::from_secs(5), jp.watch())
                    .await
                    .ok()
                    .map(|e| describe(&e)),
                Err(e) => Some(describe(&e)),
            }
        })
    };
    let (a, b) = (spawn_j("one"), spawn_j("two"));
    let mut hp = host.wait_peer().await.unwrap();
    let h = tokio::spawn(async move { hp.watch().await });
    let outcomes = [a.await.unwrap(), b.await.unwrap()];
    assert_eq!(
        outcomes.iter().filter(|o| o.is_none()).count(),
        1,
        "{outcomes:?}"
    );
    assert!(
        outcomes
            .iter()
            .any(|o| o.as_deref() == Some(pairing_mod::TAKEN)),
        "{outcomes:?}"
    );
    h.abort();
}

#[tokio::test]
async fn relay_down_between_confirms_fails_both_sides_fast() {
    let (addr, mut relay) = RelayProc::start("127.0.0.1:0").unwrap();
    let (hp, jp, _, kb) = handshake(&url(addr), "laptop").await;
    let mut ma = eph();
    println!("[Step 1/3] joiner confirms and waits for the welcome");
    let j = tokio::spawn(async move {
        let mut mb = eph();
        jp.accept(&mut mb).await.map(|_| ())
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    println!("[Step 2/3] the relay dies before the host confirms");
    relay.kill();
    let t0 = StdInstant::now();
    let rh = hp.finish(true, Trust::Public, &mut ma).await;
    let rj = tokio::time::timeout(Duration::from_secs(15), j)
        .await
        .expect("joiner must not hang until the TTL")
        .unwrap();
    println!("[Step 3/3] both report failure, nothing stored");
    assert!(rh.is_err());
    assert!(rj.is_err());
    assert!(t0.elapsed() < Duration::from_secs(15));
    assert!(ma.get(&kb.node_id()).is_none());
}

#[tokio::test]
async fn wrong_relay_key_fails_fast_with_a_relay_error() {
    let (addr, _s) = spawn_private_relay("s3cret-key").await;
    let kh = NodeKey::generate();
    let host = PairHost::start(&format!("{}?key=s3cret-key", url(addr)), &kh, "h", TTL)
        .await
        .unwrap();
    let mut code = host.code();
    code.relay_url = format!("{}?key=wrong", url(addr));
    let t0 = StdInstant::now();
    let e = join(&code, &NodeKey::generate(), "b", TTL)
        .await
        .err()
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(12), "{:?}", t0.elapsed());
    assert!(
        describe(&e).starts_with("Relay unreachable"),
        "{}",
        describe(&e)
    );
}

#[tokio::test]
async fn unreachable_relay_port_fails_fast() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let kh = NodeKey::generate();
    let code = PairingCode {
        relay_url: url(addr),
        token: octo_net::pairing::PairingToken::generate(kh.node_id()),
    };
    let t0 = StdInstant::now();
    let e = join(&code, &NodeKey::generate(), "b", TTL)
        .await
        .err()
        .unwrap();
    assert!(t0.elapsed() < Duration::from_secs(12), "{:?}", t0.elapsed());
    assert!(
        describe(&e).starts_with("Relay unreachable"),
        "{}",
        describe(&e)
    );
}

#[tokio::test]
async fn cancelled_code_is_reported_as_gone() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let kh = NodeKey::generate();
    let host = PairHost::start(&url(addr), &kh, "h", TTL).await.unwrap();
    let code = host.code();
    drop(host);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let e = join(&code, &NodeKey::generate(), "b", TTL)
        .await
        .err()
        .unwrap();
    assert_eq!(describe(&e), pairing_mod::CODE_GONE);
}

// ---------------------------------------------------------------- #112: joiner away for a while

/// The joiner confirms, then its relay link is cut (the phone app went to the background) while
/// the host accepts. It comes back within the grace and the pairing completes on both sides.
#[tokio::test]
async fn joiner_cut_off_after_its_confirm_comes_back_and_pairs() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let proxy = CutProxy::start(addr).await;
    let (hp, jp, ka, kb) =
        handshake_via(&url(addr), &proxy.url(), "laptop", Duration::from_secs(10)).await;
    println!("[Step 1/4] the joiner confirms");
    let j = tokio::spawn(async move {
        let mut mb = eph();
        let w = jp.accept(&mut mb).await?;
        w.ack().await?;
        Ok::<_, octo_net::error::NetError>(mb)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    println!("[Step 2/4] the joiner is cut off; the host accepts meanwhile");
    proxy.cut();
    let mut ma = eph();
    let h = tokio::spawn(async move {
        let r = hp.finish(true, Trust::Full, &mut ma).await;
        (r, ma)
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!h.is_finished(), "the host must wait for the joiner");
    assert!(!j.is_finished(), "the joiner must wait for its link");
    println!("[Step 3/4] the joiner is back");
    proxy.restore();
    let (rh, ma) = tokio::time::timeout(Duration::from_secs(15), h)
        .await
        .expect("host must finish once the joiner is back")
        .unwrap();
    let mb = tokio::time::timeout(Duration::from_secs(15), j)
        .await
        .expect("joiner must finish once it is back")
        .unwrap()
        .unwrap();
    println!("[Step 4/4] both stored each other");
    assert_eq!(rh.unwrap().node_id, kb.node_id());
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.get(&ka.node_id()).is_some());
}

/// Cut off before confirming: neither side ends the pairing while the joiner is away; once
/// back, its user confirms and the pairing completes.
#[tokio::test]
async fn joiner_cut_off_before_its_confirm_can_still_confirm() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let proxy = CutProxy::start(addr).await;
    let (mut hp, mut jp, ka, kb) =
        handshake_via(&url(addr), &proxy.url(), "laptop", Duration::from_secs(10)).await;
    println!("[Step 1/3] the joiner is cut off while both users look at the numbers");
    proxy.cut();
    let (h, j) = tokio::join!(
        tokio::time::timeout(Duration::from_secs(3), hp.watch()),
        tokio::time::timeout(Duration::from_secs(3), jp.watch()),
    );
    assert!(
        h.is_err(),
        "host ended the pairing: {:?}",
        h.map(|e| describe(&e))
    );
    assert!(
        j.is_err(),
        "joiner ended the pairing: {:?}",
        j.map(|e| describe(&e))
    );
    println!("[Step 2/3] it is back; both accept");
    proxy.restore();
    let j = tokio::spawn(async move {
        let mut mb = eph();
        jp.finish(true, &mut mb).await.map(|_| mb)
    });
    let mut ma = eph();
    let rh = tokio::time::timeout(
        Duration::from_secs(15),
        hp.finish(true, Trust::Public, &mut ma),
    )
    .await
    .expect("host must finish");
    let mb = tokio::time::timeout(Duration::from_secs(15), j)
        .await
        .expect("joiner must finish")
        .unwrap()
        .unwrap();
    println!("[Step 3/3] both stored each other");
    assert!(rh.is_ok());
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.get(&ka.node_id()).is_some());
}

/// Away for longer than the grace: both sides fail and nothing is stored anywhere, also once
/// the joiner is back.
#[tokio::test]
async fn joiner_away_longer_than_the_grace_fails_on_both_sides() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let proxy = CutProxy::start(addr).await;
    let grace = Duration::from_secs(2);
    let (hp, jp, ka, kb) = handshake_via(&url(addr), &proxy.url(), "laptop", grace).await;
    println!("[Step 1/3] the joiner confirms and is cut off; the host accepts");
    let j = tokio::spawn(async move {
        let mut mb = eph();
        let r = jp.finish(true, &mut mb).await;
        (r, mb)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    proxy.cut();
    let t0 = StdInstant::now();
    let mut ma = eph();
    let rh = hp.finish(true, Trust::Full, &mut ma).await;
    println!("[Step 2/3] the host gives up after the grace");
    assert_eq!(describe(&rh.unwrap_err()), pairing_mod::PEER_GONE);
    assert!(
        t0.elapsed() < grace + Duration::from_secs(4),
        "{:?}",
        t0.elapsed()
    );
    assert!(ma.get(&kb.node_id()).is_none());
    println!("[Step 3/3] the joiner comes back too late and fails as well");
    tokio::time::sleep(Duration::from_secs(1)).await;
    proxy.restore();
    let (rj, mb) = tokio::time::timeout(Duration::from_secs(15), j)
        .await
        .expect("joiner must fail, not hang")
        .unwrap();
    assert!(rj.is_err());
    assert!(mb.get(&ka.node_id()).is_none());
    assert!(mb.members().is_empty());
}

/// The joiner holds the welcome but the host is gone before the ack reaches it (it gave up):
/// the ack fails, so the joiner undoes the network instead of keeping a one-sided pairing.
#[tokio::test]
async fn ack_to_a_host_that_gave_up_fails() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (hp, jp, _, _) = handshake(&url(addr), "laptop").await;
    println!("[Step 1/3] the host accepts and sends the welcome");
    let mut ma = eph();
    let h = tokio::spawn(async move { hp.finish(true, Trust::Full, &mut ma).await });
    let mut mb = eph();
    let w = jp.accept(&mut mb).await.unwrap();
    println!("[Step 2/3] the host is gone before the ack");
    h.abort();
    let _ = h.await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    println!("[Step 3/3] the ack reports the failure");
    let r = tokio::time::timeout(Duration::from_secs(10), w.ack())
        .await
        .expect("ack must not hang");
    assert_eq!(describe(&r.unwrap_err()), pairing_mod::NOT_FINISHED);
}

// ---------------------------------------------------------------- frames lost without an error

/// Waits for a pairing task, failing the test when it does not end in time.
async fn within<T>(what: &str, h: tokio::task::JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(15), h)
        .await
        .unwrap_or_else(|_| panic!("{what} must finish"))
        .unwrap()
}

/// The host's relay socket goes half-open after the welcome: the joiner's ack goes into the
/// stale connection without an error on either side. The host reconnects (its new connection
/// replaces the stale one at the relay) and the joiner, which saw nothing wrong, sends the ack
/// again: both store each other instead of the joiner keeping a network the host never stored.
#[tokio::test]
async fn ack_lost_silently_at_the_host_is_sent_again() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let hpx = CutProxy::start(addr).await;
    let (hp, jp, ka, kb) =
        handshake_via(&hpx.url(), &url(addr), "laptop", Duration::from_secs(10)).await;
    println!("[Step 1/4] the host accepts; the joiner gets the welcome");
    let h = tokio::spawn(async move {
        let mut ma = eph();
        let r = hp.finish(true, Trust::Full, &mut ma).await;
        (r, ma)
    });
    let mut mb = eph();
    let w = jp.accept(&mut mb).await.unwrap();
    println!("[Step 2/4] the host's socket goes half-open; the joiner acks into it");
    hpx.half_open(Dir::ToClient);
    let j = tokio::spawn(async move { w.ack().await.map(|()| mb) });
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!h.is_finished(), "the host cannot have the ack yet");
    println!("[Step 3/4] the host reconnects");
    hpx.reconnect();
    let (rh, ma) = within("host", h).await;
    let mb = within("joiner", j).await;
    println!("[Step 4/4] both stored each other");
    assert_eq!(rh.unwrap().node_id, kb.node_id());
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.unwrap().get(&ka.node_id()).is_some());
}

/// The joiner's confirm goes into a half-open host socket. Nothing tells the joiner; once the
/// host is back on the relay it asks for what it may have missed, and the pairing completes.
#[tokio::test]
async fn confirm_lost_silently_at_the_host_is_sent_again() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let hpx = CutProxy::start(addr).await;
    let (hp, jp, ka, kb) =
        handshake_via(&hpx.url(), &url(addr), "laptop", Duration::from_secs(10)).await;
    println!("[Step 1/3] the host's socket is half-open; the joiner confirms into it");
    hpx.half_open(Dir::ToClient);
    let j = tokio::spawn(async move {
        let mut mb = eph();
        jp.finish(true, &mut mb).await.map(|_| mb)
    });
    let h = tokio::spawn(async move {
        let mut ma = eph();
        let r = hp.finish(true, Trust::Public, &mut ma).await;
        (r, ma)
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    println!("[Step 2/3] the host reconnects");
    hpx.reconnect();
    let (rh, ma) = within("host", h).await;
    let mb = within("joiner", j).await;
    println!("[Step 3/3] both stored each other");
    assert!(rh.is_ok(), "{:?}", rh.map_err(|e| describe(&e)));
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.unwrap().get(&ka.node_id()).is_some());
}

/// The confirm is swallowed by the joiner's own half-open socket before it reaches the relay.
/// The joiner's link is replaced, and the confirm goes out again.
#[tokio::test]
async fn confirm_lost_silently_at_the_joiner_is_sent_again() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let jpx = CutProxy::start(addr).await;
    let (hp, jp, ka, kb) =
        handshake_via(&url(addr), &jpx.url(), "laptop", Duration::from_secs(10)).await;
    println!("[Step 1/3] the joiner's socket is half-open; it confirms into it");
    jpx.half_open(Dir::ToRelay);
    let j = tokio::spawn(async move {
        let mut mb = eph();
        jp.finish(true, &mut mb).await.map(|_| mb)
    });
    let h = tokio::spawn(async move {
        let mut ma = eph();
        let r = hp.finish(true, Trust::Public, &mut ma).await;
        (r, ma)
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    println!("[Step 2/3] the joiner reconnects");
    jpx.reconnect();
    let (rh, ma) = within("host", h).await;
    let mb = within("joiner", j).await;
    println!("[Step 3/3] both stored each other");
    assert!(rh.is_ok(), "{:?}", rh.map_err(|e| describe(&e)));
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.unwrap().get(&ka.node_id()).is_some());
}

/// The joiner switches networks after its confirm: the host's welcome goes into the stale
/// connection the relay still holds, and the joiner's reconnect replaces it. The joiner sends
/// its confirm again, which the host already read: that copy makes the host send the welcome
/// again.
#[tokio::test]
async fn welcome_lost_in_a_stale_joiner_link_is_sent_again() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let jpx = CutProxy::start(addr).await;
    let (hp, jp, ka, kb) =
        handshake_via(&url(addr), &jpx.url(), "laptop", Duration::from_secs(10)).await;
    println!("[Step 1/4] the joiner confirms");
    let j = tokio::spawn(async move {
        let mut mb = eph();
        jp.finish(true, &mut mb).await.map(|_| mb)
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    println!("[Step 2/4] its socket goes half-open; the host accepts into it");
    jpx.half_open(Dir::ToClient);
    let h = tokio::spawn(async move {
        let mut ma = eph();
        let r = hp.finish(true, Trust::Full, &mut ma).await;
        (r, ma)
    });
    tokio::time::sleep(Duration::from_secs(1)).await;
    println!("[Step 3/4] the joiner reconnects");
    jpx.reconnect();
    let (rh, ma) = within("host", h).await;
    let mb = within("joiner", j).await;
    println!("[Step 4/4] both stored each other");
    assert!(rh.is_ok(), "{:?}", rh.map_err(|e| describe(&e)));
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.unwrap().get(&ka.node_id()).is_some());
}

/// The joiner's socket goes half-open right after the welcome: its ack still reaches the host,
/// which stores it, but the `done` is lost. The joiner's link dropped since the ack, so it keeps
/// the network: both sides have each other.
#[tokio::test]
async fn joiner_link_dropping_after_the_ack_keeps_both_sides() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let jpx = CutProxy::start(addr).await;
    let (hp, jp, ka, kb) =
        handshake_via(&url(addr), &jpx.url(), "laptop", Duration::from_secs(10)).await;
    let h = tokio::spawn(async move {
        let mut ma = eph();
        let r = hp.finish(true, Trust::Full, &mut ma).await;
        (r, ma)
    });
    println!("[Step 1/3] the joiner gets the welcome; its socket goes half-open");
    let mut mb = eph();
    let w = jp.accept(&mut mb).await.unwrap();
    jpx.half_open(Dir::ToClient);
    let j = tokio::spawn(async move { w.ack().await.map(|()| mb) });
    let (rh, ma) = within("host", h).await;
    assert!(rh.is_ok(), "{:?}", rh.map_err(|e| describe(&e)));
    println!("[Step 2/3] the host stored it; the joiner reconnects");
    jpx.reconnect();
    let mb = within("joiner", j).await;
    println!("[Step 3/3] both stored each other");
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.unwrap().get(&ka.node_id()).is_some());
}

/// The host's link drops while the joiner acks (the relay reports it unavailable). Once back
/// it gets the ack again and both store each other.
#[tokio::test]
async fn host_link_dropping_during_the_ack_still_pairs() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let hpx = CutProxy::start(addr).await;
    let (hp, jp, ka, kb) =
        handshake_via(&hpx.url(), &url(addr), "laptop", Duration::from_secs(10)).await;
    let h = tokio::spawn(async move {
        let mut ma = eph();
        let r = hp.finish(true, Trust::Full, &mut ma).await;
        (r, ma)
    });
    println!("[Step 1/3] the joiner gets the welcome; the host is cut off");
    let mut mb = eph();
    let w = jp.accept(&mut mb).await.unwrap();
    hpx.cut();
    let j = tokio::spawn(async move { w.ack().await.map(|()| mb) });
    tokio::time::sleep(Duration::from_secs(2)).await;
    println!("[Step 2/3] the host is back");
    hpx.restore();
    let (rh, ma) = within("host", h).await;
    let mb = within("joiner", j).await;
    println!("[Step 3/3] both stored each other");
    assert!(rh.is_ok(), "{:?}", rh.map_err(|e| describe(&e)));
    assert!(ma.get(&kb.node_id()).is_some());
    assert!(mb.unwrap().get(&ka.node_id()).is_some());
}
