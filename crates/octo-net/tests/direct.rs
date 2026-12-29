//! Direct links between two devices over TCP on loopback.
use octo_net::direct::{DirectEvent, Timing, accept, begin, connect};
use octo_net::identity::{NodeId, NodeKey};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

const NET: [u8; 32] = [7; 32];

fn quick() -> Timing {
    Timing {
        handshake: Duration::from_millis(800),
        keepalive: Duration::from_millis(100),
        idle: Duration::from_millis(400),
    }
}

async fn listener() -> (TcpListener, SocketAddr) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = l.local_addr().unwrap();
    (l, a)
}

/// Both ends of a link between `a` (dials) and `b`.
async fn pair(a: &NodeKey, b: &NodeKey) -> (octo_net::direct::Conn, octo_net::direct::Conn) {
    let (l, addr) = listener().await;
    let (a2, b2) = (a.clone(), b.clone());
    let known = a.public();
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        accept(s, &b2, &NET, |k| *k == known, quick()).await
    });
    let c = connect(addr, &a2, &b.public(), &NET, quick())
        .await
        .unwrap();
    (c, server.await.unwrap().unwrap())
}

async fn next(rx: &mut mpsc::Receiver<DirectEvent>) -> DirectEvent {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("an event in time")
        .expect("open")
}

#[tokio::test]
async fn frames_go_both_ways_in_order_and_name_the_peer() {
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    let (ca, cb) = pair(&a, &b).await;
    assert_eq!(ca.peer(), b.node_id());
    assert_eq!(cb.peer(), a.node_id());
    let (ta, mut ra) = mpsc::channel(64);
    let (tb, mut rb) = mpsc::channel(64);
    let (la, lb) = (ca.start(1, ta), cb.start(2, tb));
    for i in 0..200u32 {
        la.send(i.to_be_bytes().to_vec()).await.unwrap();
    }
    for i in 0..200u32 {
        let DirectEvent::Frame {
            from,
            link,
            payload,
        } = next(&mut rb).await
        else {
            panic!("a frame");
        };
        assert_eq!((from, link), (a.node_id(), 2));
        assert_eq!(payload, i.to_be_bytes());
    }
    let big = vec![9u8; octo_net::direct::MAX_PAYLOAD];
    lb.send(big.clone()).await.unwrap();
    assert!(matches!(next(&mut ra).await, DirectEvent::Frame { payload, .. } if payload == big));
    assert!(
        la.send(vec![0; octo_net::direct::MAX_PAYLOAD + 1])
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_stranger_gets_no_answer_at_all() {
    let (stranger, b) = (NodeKey::generate(), NodeKey::generate());
    let (l, addr) = listener().await;
    let b2 = b.clone();
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        accept(s, &b2, &NET, |_| false, quick()).await
    });
    assert!(
        connect(addr, &stranger, &b.public(), &NET, quick())
            .await
            .is_err()
    );
    assert!(server.await.unwrap().is_err());

    // Somebody who does not know the key hears nothing either: not even which program this is.
    let (l, addr) = listener().await;
    tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        accept(s, &b, &NET, |_| true, quick()).await
    });
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(&[0, 96]).await.unwrap();
    s.write_all(&[5; 96]).await.unwrap();
    let mut got = Vec::new();
    let _ = s.read_to_end(&mut got).await;
    assert!(got.is_empty());
}

#[tokio::test]
async fn another_device_at_the_address_or_another_network_is_refused() {
    let (a, b, other) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    for (key, net) in [(&other, NET), (&b, [8; 32])] {
        let (l, addr) = listener().await;
        let key = key.clone();
        let server = tokio::spawn(async move {
            let (s, _) = l.accept().await.unwrap();
            accept(s, &key, &net, |_| true, quick()).await
        });
        assert!(connect(addr, &a, &b.public(), &NET, quick()).await.is_err());
        assert!(server.await.unwrap().is_err());
    }
}

/// A device with two addresses is tried at both: only the connection that is used counts.
#[tokio::test]
async fn a_connection_that_is_not_confirmed_is_never_taken() {
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    let (l, addr) = listener().await;
    let (known, b2) = (a.public(), b.clone());
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        accept(s, &b2, &NET, |k| *k == known, quick()).await
    });
    let c = begin(addr, &a, &b.public(), &NET, quick()).await.unwrap();
    drop(c);
    assert!(server.await.unwrap().is_err());
}

/// A recorded first message proves nothing: no link comes up from it.
#[tokio::test]
async fn a_replayed_first_message_opens_no_link() {
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    let (tap, tap_addr) = listener().await;
    let record = tokio::spawn(async move {
        let (mut s, _) = tap.accept().await.unwrap();
        let n = s.read_u16().await.unwrap();
        let mut m = vec![0; n as usize];
        s.read_exact(&mut m).await.unwrap();
        [n.to_be_bytes().to_vec(), m].concat()
    });
    assert!(
        connect(tap_addr, &a, &b.public(), &NET, quick())
            .await
            .is_err()
    );
    let recorded = record.await.unwrap();
    let (l, addr) = listener().await;
    let known = a.public();
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        accept(s, &b, &NET, |k| *k == known, quick()).await
    });
    let mut s = TcpStream::connect(addr).await.unwrap();
    s.write_all(&recorded).await.unwrap();
    assert!(server.await.unwrap().is_err());
}

#[tokio::test]
async fn an_idle_link_stays_up_and_a_dead_one_ends_soon() {
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    // A proxy that can go silent without closing, like a phone that left the Wi-Fi.
    let (l, addr) = listener().await;
    let (p, paddr) = listener().await;
    let (cut_tx, cut_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        let (c, _) = p.accept().await.unwrap();
        let s = TcpStream::connect(addr).await.unwrap();
        let ((mut cr, mut cw), (mut sr, mut sw)) = (c.into_split(), s.into_split());
        let mut cut = cut_rx.clone();
        tokio::select! {
            _ = tokio::io::copy(&mut cr, &mut sw) => {}
            _ = tokio::io::copy(&mut sr, &mut cw) => {}
            _ = cut.wait_for(|c| *c) => {}
        }
        std::future::pending::<()>().await;
    });
    let (known, b2) = (a.public(), b.clone());
    let server = tokio::spawn(async move {
        let (s, _) = l.accept().await.unwrap();
        accept(s, &b2, &NET, |k| *k == known, quick())
            .await
            .unwrap()
    });
    let ca = connect(paddr, &a, &b.public(), &NET, quick())
        .await
        .unwrap();
    let cb = server.await.unwrap();
    let (ta, mut ra) = mpsc::channel(8);
    let (tb, mut rb) = mpsc::channel(8);
    let (la, _lb) = (ca.start(1, ta), cb.start(2, tb));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert!(
        ra.try_recv().is_err() && rb.try_recv().is_err(),
        "nothing happened"
    );
    assert!(la.is_up());
    cut_tx.send(true).unwrap();
    assert_eq!(
        next(&mut ra).await,
        DirectEvent::Down {
            from: b.node_id(),
            link: 1
        }
    );
    assert_eq!(
        next(&mut rb).await,
        DirectEvent::Down {
            from: a.node_id(),
            link: 2
        }
    );
    assert!(!la.is_up());
}

#[tokio::test]
async fn dropping_the_handle_sends_what_was_queued_then_closes() {
    let (a, b) = (NodeKey::generate(), NodeKey::generate());
    let (ca, cb) = pair(&a, &b).await;
    let (ta, mut ra) = mpsc::channel(8);
    let (tb, mut rb) = mpsc::channel(64);
    let la = ca.start(1, ta);
    let _lb = cb.start(2, tb);
    for i in 0..20u8 {
        la.send(vec![i]).await.unwrap();
    }
    drop(la);
    for i in 0..20u8 {
        assert!(
            matches!(next(&mut rb).await, DirectEvent::Frame { payload, .. } if payload == [i])
        );
    }
    assert_eq!(
        next(&mut rb).await,
        DirectEvent::Down {
            from: NodeId::from_pubkey(&a.public()),
            link: 2
        }
    );
    assert_eq!(
        next(&mut ra).await,
        DirectEvent::Down {
            from: b.node_id(),
            link: 1
        }
    );
}
