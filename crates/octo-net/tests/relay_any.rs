//! "Deliver to any listener": a device that does not know anyone's node id yet (recovery with
//! the phrase) sends to `NodeId::ANY` on an address and the relay hands the frame to one of
//! the devices listening there; the conversation then goes on by node id.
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
async fn a_frame_to_any_reaches_one_listener_and_the_answer_comes_back() {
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
    for round in 0..8 {
        println!("[Round {}/8] the seeker sends to any listener", round + 1);
        seeker.send(NodeId::ANY, b"hello".to_vec()).await.unwrap();
        let (got1, got2) = (next(&mut l1).await, next(&mut l2).await);
        let (listener, key) = match (got1, got2) {
            (Some(e), None) => (e, &kl1),
            (None, Some(e)) => (e, &kl2),
            other => panic!("expected exactly one listener to get it: {other:?}"),
        };
        assert_eq!(
            listener,
            Event::Frame {
                from: ks.node_id(),
                payload: b"hello".to_vec()
            }
        );
        let back = if key.node_id() == kl1.node_id() {
            &l1
        } else {
            &l2
        };
        back.send(ks.node_id(), b"welcome".to_vec()).await.unwrap();
        assert_eq!(
            next(&mut seeker).await,
            Some(Event::Frame {
                from: key.node_id(),
                payload: b"welcome".to_vec()
            })
        );
    }
    println!("[Final] a member that does not listen never gets a frame to any");
    assert_eq!(next(&mut quiet).await, None);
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
