//! "Deliver to any listener": a device that does not know anyone's node id yet (recovery with
//! the phrase) sends to `NodeId::ANY` on an address and the relay hands the frame to the
//! devices listening there (at most `MAX_ANY_LISTENERS`, picked at random); the conversation then goes on by node id.
mod common;
use common::*;

use octo_net::identity::{NodeId, NodeKey};
use octo_net::relay::RelayLimits;
use octo_net::relay_client::{ERR_NO_LISTENER, Event, RelayHandle};
use std::time::Duration;

const NET: [u8; 32] = [7; 32];
const OTHER: [u8; 32] = [8; 32];

async fn listening(addr: std::net::SocketAddr, key: &NodeKey, net: [u8; 32]) -> RelayHandle {
    let mut cfg = fast_cfg(addr, key, net);
    cfg.listen = true;
    let h = RelayHandle::connect(cfg);
    h.wait_online(Duration::from_secs(5)).await.unwrap();
    h
}

async fn next(h: &mut RelayHandle) -> Option<Event> {
    loop {
        match tokio::time::timeout(Duration::from_millis(700), h.recv()).await {
            Ok(Some(Event::Connected)) => continue,
            Ok(e) => return e,
            Err(_) => return None,
        }
    }
}

#[tokio::test]
async fn a_frame_to_any_reaches_every_listener_and_the_answers_come_back() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (kl1, kl2, kq, ks) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let mut l1 = listening(addr, &kl1, NET).await;
    let mut l2 = listening(addr, &kl2, NET).await;
    let mut quiet = online(addr, &kq, NET).await;
    let mut seeker = online(addr, &ks, NET).await;
    for round in 0..4 {
        println!("[Round {}/4] the seeker sends to any listener", round + 1);
        seeker.send(NodeId::ANY, b"hello".to_vec()).await.unwrap();
        let hello = Some(Event::Frame {
            from: ks.node_id(),
            payload: b"hello".to_vec(),
        });
        assert_eq!(next(&mut l1).await, hello);
        assert_eq!(next(&mut l2).await, hello);
        l1.send(ks.node_id(), b"one".to_vec()).await.unwrap();
        l2.send(ks.node_id(), b"two".to_vec()).await.unwrap();
        let mut answers = vec![next(&mut seeker).await, next(&mut seeker).await];
        answers.sort_by_key(|e| format!("{e:?}"));
        let mut want = vec![
            Some(Event::Frame {
                from: kl1.node_id(),
                payload: b"one".to_vec(),
            }),
            Some(Event::Frame {
                from: kl2.node_id(),
                payload: b"two".to_vec(),
            }),
        ];
        want.sort_by_key(|e| format!("{e:?}"));
        assert_eq!(answers, want);
    }
    println!("[Final] a member that does not listen never gets a frame to any");
    assert_eq!(next(&mut quiet).await, None);
}

#[tokio::test]
async fn a_frame_to_any_reaches_at_most_eight_listeners() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let ks = NodeKey::generate();
    let mut listeners = Vec::new();
    for _ in 0..11 {
        listeners.push(listening(addr, &NodeKey::generate(), NET).await);
    }
    let seeker = online(addr, &ks, NET).await;
    seeker.send(NodeId::ANY, b"hi".to_vec()).await.unwrap();
    let mut got = 0;
    for l in listeners.iter_mut() {
        if next(l).await.is_some() {
            got += 1;
        }
    }
    assert_eq!(got, octo_net::relay::MAX_ANY_LISTENERS);
}

#[tokio::test]
async fn a_listener_that_leaves_or_stops_listening_is_not_reached() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (kl, ks) = (NodeKey::generate(), NodeKey::generate());
    let mut seeker = online(addr, &ks, NET).await;
    println!("[Step 1/2] the only listener disconnects");
    let l = listening(addr, &kl, NET).await;
    drop(l);
    tokio::time::sleep(Duration::from_millis(300)).await;
    seeker.send(NodeId::ANY, b"x".to_vec()).await.unwrap();
    assert_eq!(
        next(&mut seeker).await,
        Some(Event::RelayError(ERR_NO_LISTENER))
    );
    println!("[Step 2/2] it comes back without listening");
    let mut back = online(addr, &kl, NET).await;
    seeker.send(NodeId::ANY, b"x".to_vec()).await.unwrap();
    assert_eq!(
        next(&mut seeker).await,
        Some(Event::RelayError(ERR_NO_LISTENER))
    );
    assert_eq!(next(&mut back).await, None);
}

#[tokio::test]
async fn no_listener_is_told_and_a_listener_never_reaches_itself() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (kl, ks, ko) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    println!("[Step 1/3] nobody listens on the address: the seeker is told so");
    let mut seeker = online(addr, &ks, NET).await;
    seeker.send(NodeId::ANY, b"x".to_vec()).await.unwrap();
    assert_eq!(
        next(&mut seeker).await,
        Some(Event::RelayError(ERR_NO_LISTENER))
    );
    println!("[Step 2/3] a listener on another address is not reached");
    let mut elsewhere = listening(addr, &ko, OTHER).await;
    seeker.send(NodeId::ANY, b"x".to_vec()).await.unwrap();
    assert_eq!(
        next(&mut seeker).await,
        Some(Event::RelayError(ERR_NO_LISTENER))
    );
    assert_eq!(next(&mut elsewhere).await, None);
    println!("[Step 3/3] the only listener sending to any is not given its own frame");
    let mut l = listening(addr, &kl, NET).await;
    l.send(NodeId::ANY, b"me".to_vec()).await.unwrap();
    assert_eq!(next(&mut l).await, Some(Event::RelayError(ERR_NO_LISTENER)));
}

#[tokio::test]
async fn a_listener_is_still_reachable_by_its_node_id() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (kl, ks) = (NodeKey::generate(), NodeKey::generate());
    let mut l = listening(addr, &kl, NET).await;
    let s = online(addr, &ks, NET).await;
    s.send(kl.node_id(), b"direct".to_vec()).await.unwrap();
    assert_eq!(
        next(&mut l).await,
        Some(Event::Frame {
            from: ks.node_id(),
            payload: b"direct".to_vec()
        })
    );
}
