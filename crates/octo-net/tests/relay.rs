mod common;
use common::*;

use octo_net::identity::NodeKey;
use octo_net::relay::{MAX_PAYLOAD, RelayLimits};
use octo_net::relay_client::{ERR_PEER_UNAVAILABLE, Event, RelayHandle};
use octo_net::session::{Handled, Sessions};
use std::time::Duration;

const NET1: [u8; 32] = [1; 32];
const NET2: [u8; 32] = [2; 32];

async fn next(h: &mut RelayHandle) -> Event {
    loop {
        match tokio::time::timeout(Duration::from_secs(5), h.recv()).await {
            Ok(Some(Event::Connected)) => continue,
            Ok(Some(e)) => return e,
            other => panic!("no event: {other:?}"),
        }
    }
}

async fn silent(h: &mut RelayHandle) {
    let r = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match h.recv().await {
                Some(Event::Frame { .. }) => return true,
                Some(_) => continue,
                None => return false,
            }
        }
    })
    .await;
    assert!(r.is_err(), "unexpected frame delivered");
}

#[tokio::test]
async fn routes_between_same_network_nodes() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let a = online(addr, &ka, NET1).await;
    let mut b = online(addr, &kb, NET1).await;
    a.send(kb.node_id(), b"hello".to_vec()).await.unwrap();
    match next(&mut b).await {
        Event::Frame { from, payload } => {
            assert_eq!(from, ka.node_id());
            assert_eq!(payload, b"hello");
        }
        e => panic!("{e:?}"),
    }
}

#[tokio::test]
async fn isolation_between_networks() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb, kc) = (
        NodeKey::generate(),
        NodeKey::generate(),
        NodeKey::generate(),
    );
    let mut a = online(addr, &ka, NET1).await;
    let mut b = online(addr, &kb, NET1).await;
    let mut c = online(addr, &kc, NET2).await;
    // A -> C (other network): not delivered, A told the peer is unavailable.
    a.send(kc.node_id(), b"for c".to_vec()).await.unwrap();
    assert!(matches!(
        next(&mut a).await,
        Event::RelayError(ERR_PEER_UNAVAILABLE)
    ));
    silent(&mut c).await;
    // C -> A and C -> B: nothing arrives either.
    c.send(ka.node_id(), b"intrude".to_vec()).await.unwrap();
    c.send(kb.node_id(), b"intrude".to_vec()).await.unwrap();
    assert!(matches!(
        next(&mut c).await,
        Event::RelayError(ERR_PEER_UNAVAILABLE)
    ));
    silent(&mut a).await;
    silent(&mut b).await;
    // Same-network still fine.
    a.send(kb.node_id(), b"ok".to_vec()).await.unwrap();
    assert!(matches!(next(&mut b).await, Event::Frame { .. }));
}

#[tokio::test]
async fn same_node_id_in_two_networks_is_independent() {
    // The same key registered in two networks must receive only its own network's traffic.
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut a1 = online(addr, &ka, NET1).await;
    let mut a2 = online(addr, &ka, NET2).await;
    let b = online(addr, &kb, NET1).await;
    b.send(ka.node_id(), b"x".to_vec()).await.unwrap();
    assert!(matches!(next(&mut a1).await, Event::Frame { .. }));
    silent(&mut a2).await;
}

#[tokio::test]
async fn oversize_payload_rejected_client_side() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let k = NodeKey::generate();
    let a = online(addr, &k, NET1).await;
    assert!(a.send(k.node_id(), vec![0; MAX_PAYLOAD + 1]).await.is_err());
    a.send(k.node_id(), vec![0; MAX_PAYLOAD]).await.unwrap();
}

#[tokio::test]
async fn burst_over_limit_is_delayed_not_dropped() {
    let limits = RelayLimits {
        msgs_per_sec: 400.0,
        msg_burst: 10.0,
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let a = online(addr, &ka, NET1).await;
    let mut b = online(addr, &kb, NET1).await;
    const N: u32 = 600;
    let t0 = std::time::Instant::now();
    let tx = tokio::spawn(async move {
        for i in 0..N {
            a.send(kb.node_id(), i.to_be_bytes().to_vec())
                .await
                .unwrap();
        }
        a
    });
    for i in 0..N {
        match next(&mut b).await {
            Event::Frame { payload, .. } => assert_eq!(payload, i.to_be_bytes(), "frame {i}"),
            e => panic!("{e:?}"),
        }
    }
    // 600 frames at 400/s with burst 10 cannot finish instantly.
    assert!(t0.elapsed() >= Duration::from_secs(1), "{:?}", t0.elapsed());
    let mut a = tx.await.unwrap();
    // The sender never saw a rate-limit error.
    let r = tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            if let Some(Event::RelayError(c)) = a.recv().await {
                return c;
            }
        }
    })
    .await;
    assert!(r.is_err(), "unexpected relay error {r:?}");
}

#[tokio::test]
async fn a_paced_stream_longer_than_abuse_after_is_not_cut() {
    // A sender held back by the rate limit is throttled, not abusive: a transfer streaming
    // at the limit for longer than `abuse_after` must arrive whole on one connection.
    let limits = RelayLimits {
        msgs_per_sec: 100.0,
        msg_burst: 5.0,
        abuse_after: Duration::from_millis(500),
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let a = online(addr, &ka, NET1).await;
    let mut b = online(addr, &kb, NET1).await;
    // 250 frames at 100/s: about 2.5 s, five times `abuse_after`
    const N: u32 = 250;
    let t0 = std::time::Instant::now();
    let tx = tokio::spawn(async move {
        for i in 0..N {
            let mut m = i.to_be_bytes().to_vec();
            m.resize(1024, 7);
            a.send(kb.node_id(), m).await.unwrap();
        }
        a
    });
    for i in 0..N {
        match next(&mut b).await {
            Event::Frame { payload, .. } => assert_eq!(payload[..4], i.to_be_bytes(), "frame {i}"),
            e => panic!("frame {i}: {e:?}"),
        }
    }
    assert!(t0.elapsed() >= Duration::from_secs(2), "{:?}", t0.elapsed());
    let mut a = tx.await.unwrap();
    let r = tokio::time::timeout(Duration::from_millis(300), async {
        loop {
            match a.recv().await {
                Some(e @ (Event::Disconnected | Event::RelayError(_))) => return e,
                Some(_) => continue,
                None => return Event::Disconnected,
            }
        }
    })
    .await;
    assert!(r.is_err(), "paced sender was cut: {r:?}");
}

#[tokio::test]
async fn a_flood_to_an_unreachable_peer_is_cut() {
    // Over the limit with nothing delivered, for longer than `abuse_after`: abusive.
    let limits = RelayLimits {
        msgs_per_sec: 20.0,
        msg_burst: 2.0,
        abuse_after: Duration::from_millis(500),
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    let (ka, kc) = (NodeKey::generate(), NodeKey::generate());
    let mut a = online(addr, &ka, NET1).await;
    for _ in 0..2000 {
        if a.send(kc.node_id(), vec![1; 10]).await.is_err() {
            break;
        }
    }
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(e) = a.recv().await {
            if e == Event::Disconnected {
                return true;
            }
        }
        false
    })
    .await;
    assert_eq!(closed, Ok(true), "flooding connection not closed");
}

#[test]
fn the_message_rate_carries_the_byte_rate_in_mux_frames() {
    // Each relay message carries one mux frame of up to 16 KiB; the message limit must not
    // cap a transfer below the byte limit, whatever that is set to.
    for l in [
        RelayLimits::default(),
        RelayLimits::with_max_rate(1),
        RelayLimits::with_max_rate(200),
    ] {
        assert!(
            l.msgs_per_sec * 16_384.0 >= l.bytes_per_sec * 2.0,
            "{} msgs/s",
            l.msgs_per_sec
        );
        assert!(
            l.msgs_per_sec >= 1024.0,
            "small messages at a low byte rate"
        );
    }
    assert_eq!(
        RelayLimits::with_max_rate(200).bytes_per_sec,
        200.0 * 1024.0 * 1024.0
    );
}

#[tokio::test]
async fn garbage_before_auth_is_dropped() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::Message;
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let (mut ws, _) = tokio_tungstenite::connect_async(url(addr)).await.unwrap();
    ws.send(Message::Binary(vec![9; 40].into())).await.unwrap();
    let r = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match ws.next().await {
                None | Some(Err(_)) | Some(Ok(Message::Close(_))) => return,
                _ => continue,
            }
        }
    })
    .await;
    assert!(r.is_ok(), "relay must close unauthenticated garbage");
}

#[tokio::test]
async fn client_reconnects_after_relay_restart() {
    let (addr, mut srv) = RelayProc::start("127.0.0.1:0").unwrap();
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut a = online(addr, &ka, NET1).await;
    let b = online(addr, &kb, NET1).await;
    srv.kill();
    for _ in 0..100 {
        if !b.is_online() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!b.is_online());
    assert!(b.send(ka.node_id(), vec![1]).await.is_err());
    let mut srv2 = None;
    for _ in 0..100 {
        if let Ok(x) = RelayProc::start(&addr.to_string()) {
            srv2 = Some(x);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let _srv2 = srv2.expect("rebind");
    a.wait_online(Duration::from_secs(10)).await.unwrap();
    b.wait_online(Duration::from_secs(10)).await.unwrap();
    b.send(ka.node_id(), b"back".to_vec()).await.unwrap();
    loop {
        match next(&mut a).await {
            Event::Disconnected => continue,
            Event::Frame { payload, .. } => {
                assert_eq!(payload, b"back");
                break;
            }
            e => panic!("{e:?}"),
        }
    }
}

#[tokio::test]
async fn noise_ik_session_end_to_end_over_relay() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    let ((ka, ma), (kb, mb)) = two_nodes();
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let nid = ma.network_id();
    assert_eq!(nid, mb.network_id());
    let (mut ha, mut hb) = (online(addr, &ka, nid).await, online(addr, &kb, nid).await);
    let (mut sa, mut sb) = (Sessions::new(ka), Sessions::new(kb));
    ha.send(idb, sa.connect(&ma, idb).unwrap()).await.unwrap();
    let Event::Frame { from, payload } = next(&mut hb).await else {
        panic!()
    };
    let Handled::Reply(r) = sb.handle(&mb, from, &payload).unwrap() else {
        panic!()
    };
    hb.send(from, r).await.unwrap();
    let Event::Frame { from, payload } = next(&mut ha).await else {
        panic!()
    };
    assert!(matches!(
        sa.handle(&ma, from, &payload).unwrap(),
        Handled::Established
    ));
    ha.send(idb, sa.encrypt(idb, b"private thread").unwrap())
        .await
        .unwrap();
    let Event::Frame { from, payload } = next(&mut hb).await else {
        panic!()
    };
    assert_eq!(from, ida);
    assert!(
        matches!(sb.handle(&mb, from, &payload).unwrap(), Handled::Data(d) if d == b"private thread")
    );
}

// ---- raw protocol client (to act as a misbehaving peer)

type RawWs =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct Raw {
    ws: RawWs,
    t: snow::TransportState,
    id: octo_net::identity::NodeId,
}

impl Raw {
    async fn connect(addr: std::net::SocketAddr, net: [u8; 32]) -> Self {
        use futures_util::{SinkExt, StreamExt};
        use tokio_tungstenite::tungstenite::Message;
        let params = "Noise_XX_25519_ChaChaPoly_BLAKE2s";
        let kp = snow::Builder::new(params.parse().unwrap())
            .generate_keypair()
            .unwrap();
        let id = octo_net::identity::NodeId::from_pubkey(&kp.public.clone().try_into().unwrap());
        let mut hs = snow::Builder::new(params.parse().unwrap())
            .local_private_key(&kp.private)
            .unwrap()
            .prologue(b"octo-relay-v1")
            .unwrap()
            .build_initiator()
            .unwrap();
        let (mut ws, _) = tokio_tungstenite::connect_async(url(addr)).await.unwrap();
        let mut buf = vec![0u8; 65_535];
        let n = hs.write_message(&[], &mut buf).unwrap();
        let mut m1 = vec![1u8];
        m1.extend_from_slice(&buf[..n]);
        ws.send(Message::Binary(m1.into())).await.unwrap();
        let Some(Ok(Message::Binary(m2))) = ws.next().await else {
            panic!("no msg2")
        };
        hs.read_message(&m2, &mut buf).unwrap();
        let n = hs.write_message(&net, &mut buf).unwrap();
        ws.send(Message::Binary(buf[..n].to_vec().into()))
            .await
            .unwrap();
        let mut me = Self {
            ws,
            t: hs.into_transport_mode().unwrap(),
            id,
        };
        assert_eq!(me.recv().await.unwrap(), [0x13]);
        me
    }

    async fn send(&mut self, pt: &[u8]) {
        use futures_util::SinkExt;
        let mut out = vec![0u8; pt.len() + 16];
        let n = self.t.write_message(pt, &mut out).unwrap();
        self.ws
            .send(tokio_tungstenite::tungstenite::Message::Binary(
                out[..n].to_vec().into(),
            ))
            .await
            .unwrap();
    }

    /// Next decrypted message; `None` once the relay closed the connection.
    async fn recv(&mut self) -> Option<Vec<u8>> {
        use futures_util::StreamExt;
        use tokio_tungstenite::tungstenite::Message;
        loop {
            match self.ws.next().await {
                Some(Ok(Message::Binary(b))) => {
                    let mut out = vec![0u8; b.len()];
                    let n = self.t.read_message(&b, &mut out).unwrap();
                    out.truncate(n);
                    return Some(out);
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => continue,
                _ => return None,
            }
        }
    }
}

#[tokio::test]
async fn a_full_queue_slows_the_sender_and_loses_nothing() {
    let limits = RelayLimits {
        msgs_per_sec: 1e9,
        msg_burst: 1e9,
        bytes_per_sec: 1e12,
        byte_burst: 1e12,
        queue: 4,
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let a = online(addr, &ka, NET1).await;
    let mut b = online(addr, &kb, NET1).await;
    // far more than b's event queue, the relay queue and the socket buffers hold
    const N: u32 = 4000;
    let tx = tokio::spawn(async move {
        for i in 0..N {
            let mut m = i.to_be_bytes().to_vec();
            m.resize(16_384, 7);
            a.send(kb.node_id(), m).await.unwrap();
        }
        a
    });
    // b reads nothing for a while: everything backs up to the relay
    tokio::time::sleep(Duration::from_secs(2)).await;
    for i in 0..N {
        match next(&mut b).await {
            Event::Frame { payload, .. } => assert_eq!(payload[..4], i.to_be_bytes(), "frame {i}"),
            e => panic!("frame {i}: {e:?}"),
        }
    }
    let mut a = tokio::time::timeout(Duration::from_secs(30), tx)
        .await
        .expect("sender done")
        .unwrap();
    let r = tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            if let Some(Event::RelayError(c)) = a.recv().await {
                return c;
            }
        }
    })
    .await;
    assert!(r.is_err(), "unexpected relay error {r:?}");
}

#[tokio::test]
async fn bidirectional_bulk_does_not_deadlock() {
    let limits = RelayLimits {
        msgs_per_sec: 1e9,
        msg_burst: 1e9,
        bytes_per_sec: 1e12,
        byte_burst: 1e12,
        queue: 1024,
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    let (ka, kb) = (NodeKey::generate(), NodeKey::generate());
    let mut a = online(addr, &ka, NET1).await;
    let mut b = online(addr, &kb, NET1).await;
    const N: usize = 500;
    let (ida, idb) = (ka.node_id(), kb.node_id());
    let all = async {
        let (ra, rb) = (&a, &b);
        tokio::join!(
            async {
                for _ in 0..N {
                    ra.send(idb, vec![1; 60_000]).await.unwrap();
                }
            },
            async {
                for _ in 0..N {
                    rb.send(ida, vec![2; 60_000]).await.unwrap();
                }
            }
        );
        for _ in 0..N {
            assert!(matches!(next(&mut a).await, Event::Frame { .. }));
            assert!(matches!(next(&mut b).await, Event::Frame { .. }));
        }
    };
    tokio::time::timeout(Duration::from_secs(90), all)
        .await
        .expect("bulk both ways must complete");
}

#[tokio::test]
async fn stalled_reader_is_closed_by_write_timeout() {
    let limits = RelayLimits {
        msgs_per_sec: 1e9,
        msg_burst: 1e9,
        bytes_per_sec: 1e12,
        byte_burst: 1e12,
        write_timeout: Duration::from_millis(300),
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    let kb = NodeKey::generate();
    // `stalled` authenticates, then never reads again.
    let stalled = Raw::connect(addr, NET1).await;
    let mut b = online(addr, &kb, NET1).await;
    let big = vec![3u8; 60_000];
    let end = std::time::Instant::now() + Duration::from_secs(15);
    let mut seen = false;
    while !seen && std::time::Instant::now() < end {
        b.send(stalled.id, big.clone()).await.unwrap();
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_millis(5), b.recv()).await {
            seen |= ev == Event::RelayError(ERR_PEER_UNAVAILABLE);
        }
    }
    assert!(seen, "relay must drop the stalled connection");
}

#[tokio::test]
async fn silent_connections_time_out_and_keepalive_keeps_alive() {
    let limits = RelayLimits {
        idle_timeout: Duration::from_millis(400),
        handshake_timeout: Duration::from_millis(300),
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    // Pre-auth silence.
    let (mut ws, _) = tokio_tungstenite::connect_async(url(addr)).await.unwrap();
    let closed = tokio::time::timeout(
        Duration::from_secs(3),
        futures_util::StreamExt::next(&mut ws),
    )
    .await;
    assert!(matches!(
        closed,
        Ok(None | Some(Err(_)) | Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))))
    ));
    // Authenticated silence.
    let mut quiet = Raw::connect(addr, NET1).await;
    let r = tokio::time::timeout(Duration::from_secs(3), quiet.recv()).await;
    assert!(matches!(r, Ok(None)), "idle connection must be closed");
    // Keepalives hold the connection open well past the idle timeout and still route.
    let mut live = Raw::connect(addr, NET1).await;
    for _ in 0..8 {
        live.send(&[0x14]).await;
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    let mut send = vec![0x10];
    send.extend_from_slice(&[9; 16]);
    send.push(1);
    live.send(&send).await;
    assert_eq!(live.recv().await.unwrap(), [0x12, ERR_PEER_UNAVAILABLE]);
}

#[tokio::test]
async fn failed_upgrades_do_not_leak_connection_permits() {
    use tokio::io::AsyncWriteExt;
    let limits = RelayLimits {
        max_connections: 3,
        ..RelayLimits::default()
    };
    let (addr, _s) = spawn_relay(limits).await;
    for _ in 0..6 {
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /relay HTTP/1.1\r\nHost: {addr}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
        );
        s.write_all(req.as_bytes()).await.unwrap();
        drop(s);
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    let k = NodeKey::generate();
    online(addr, &k, NET1).await;
}

/// `wss://` must speak TLS: the first byte on the wire is a TLS handshake record (0x16).
#[tokio::test]
async fn wss_url_starts_tls_handshake() {
    use tokio::io::AsyncReadExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let key = NodeKey::generate();
    let mut cfg = fast_cfg(l.local_addr().unwrap(), &key, NET1);
    cfg.url = format!("wss://localhost:{port}/relay");
    let _h = RelayHandle::connect(cfg);
    let (mut s, _) = tokio::time::timeout(Duration::from_secs(5), l.accept())
        .await
        .expect("client never connected")
        .unwrap();
    let mut b = [0u8; 1];
    s.read_exact(&mut b).await.unwrap();
    assert_eq!(b[0], 0x16, "expected a TLS ClientHello");
}

async fn reaches_online(url: String) -> bool {
    let key = NodeKey::generate();
    let mut cfg = fast_cfg("127.0.0.1:1".parse().unwrap(), &key, NET1);
    cfg.url = url;
    let h = RelayHandle::connect(cfg);
    h.wait_online(Duration::from_secs(2)).await.is_ok()
}

#[tokio::test]
async fn private_relay_admits_only_the_right_key() {
    let (addr, _s) = spawn_private_relay("s3cret-key").await;
    assert!(reaches_online(format!("{}?key=s3cret-key", url(addr))).await);
    assert!(!reaches_online(url(addr)).await, "no key");
    assert!(
        !reaches_online(format!("{}?key=wrong", url(addr))).await,
        "wrong key"
    );
}

#[tokio::test]
async fn private_relay_refuses_upgrade_without_key() {
    // Rejected before the WebSocket upgrade: plain HTTP 401.
    let (addr, _s) = spawn_private_relay("s3cret-key").await;
    let err = tokio_tungstenite::connect_async(url(addr))
        .await
        .unwrap_err();
    let tokio_tungstenite::tungstenite::Error::Http(r) = err else {
        panic!("expected an HTTP error, got {err:?}");
    };
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn open_relay_ignores_a_key() {
    let (addr, _s) = spawn_relay(RelayLimits::default()).await;
    assert!(reaches_online(format!("{}?key=anything", url(addr))).await);
}

/// The key travels in the Authorization header, never in the request line (proxy logs).
#[tokio::test]
async fn key_is_sent_as_header_not_in_the_path() {
    use tokio::io::AsyncReadExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let key = NodeKey::generate();
    let mut cfg = fast_cfg(addr, &key, NET1);
    cfg.url = format!("ws://{addr}/relay?key=s3cret-key");
    let _h = RelayHandle::connect(cfg);
    let (mut s, _) = tokio::time::timeout(Duration::from_secs(5), l.accept())
        .await
        .unwrap()
        .unwrap();
    let mut buf = vec![0u8; 4096];
    let mut req = String::new();
    while !req.contains("\r\n\r\n") {
        let n = s.read(&mut buf).await.unwrap();
        assert!(n > 0, "connection closed before headers");
        req.push_str(&String::from_utf8_lossy(&buf[..n]));
    }
    let line = req.lines().next().unwrap();
    assert_eq!(line, "GET /relay HTTP/1.1");
    assert!(
        req.lines()
            .any(|h| h.eq_ignore_ascii_case("authorization: Bearer s3cret-key")),
        "{req}"
    );
}

#[tokio::test]
async fn link_reports_a_rejected_key_and_clears_it_when_connected() {
    let (addr, _s) = spawn_private_relay("s3cret-key").await;
    let key = NodeKey::generate();
    let mut cfg = fast_cfg(addr, &key, NET1);
    let h = RelayHandle::connect(cfg.clone());
    let status = h.status();
    let mut err = None;
    for _ in 0..100 {
        err = status.last_error();
        if err.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let err = err.expect("no error recorded");
    assert!(err.contains("key"), "{err}");
    assert!(!status.online());
    drop(h);
    cfg.url = format!("{}?key=s3cret-key", url(addr));
    let h = RelayHandle::connect(cfg);
    h.wait_online(Duration::from_secs(5)).await.unwrap();
    assert!(h.status().online());
    assert_eq!(h.status().last_error(), None);
}

#[tokio::test]
async fn probe_tells_ok_wrong_key_and_unreachable_apart() {
    use octo_net::relay_client::probe;
    let (addr, _s) = spawn_private_relay("s3cret-key").await;
    let t = Duration::from_secs(5);
    probe(&format!("{}?key=s3cret-key", url(addr)), t)
        .await
        .unwrap();
    let e = probe(&url(addr), t).await.unwrap_err().to_string();
    assert!(e.contains("key"), "{e}");
    let dead = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let e = probe(&url(dead), t).await.unwrap_err().to_string();
    assert!(!e.contains("key"), "{e}");
}

/// A TCP forwarder whose open connections can go silent (a link that died while the phone
/// slept: no error, nothing arrives). Connections made afterwards pass normally.
struct Blackhole {
    addr: std::net::SocketAddr,
    opened: std::sync::Arc<std::sync::atomic::AtomicU64>,
    muted_upto: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Blackhole {
    async fn to(target: std::net::SocketAddr) -> Self {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let opened = Arc::new(AtomicU64::new(0));
        let muted_upto = Arc::new(AtomicU64::new(0));
        let (o, m) = (opened.clone(), muted_upto.clone());
        tokio::spawn(async move {
            while let Ok((c, _)) = l.accept().await {
                let Ok(s) = tokio::net::TcpStream::connect(target).await else {
                    continue;
                };
                let id = o.fetch_add(1, Ordering::SeqCst) + 1;
                let (mut cr, mut cw) = c.into_split();
                let (mut sr, mut sw) = s.into_split();
                let (m1, m2) = (m.clone(), m.clone());
                tokio::spawn(async move {
                    let mut b = vec![0u8; 65536];
                    while let Ok(n) = cr.read(&mut b).await {
                        if n == 0 {
                            break;
                        }
                        if id > m1.load(Ordering::SeqCst) && sw.write_all(&b[..n]).await.is_err() {
                            break;
                        }
                    }
                });
                tokio::spawn(async move {
                    let mut b = vec![0u8; 65536];
                    while let Ok(n) = sr.read(&mut b).await {
                        if n == 0 {
                            break;
                        }
                        if id > m2.load(Ordering::SeqCst) && cw.write_all(&b[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        });
        Self {
            addr,
            opened,
            muted_upto,
        }
    }

    /// Every connection open now goes silent for good.
    fn mute(&self) {
        let n = self.opened.load(std::sync::atomic::Ordering::SeqCst);
        self.muted_upto
            .store(n, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
async fn wake_on_a_healthy_link_keeps_it() {
    eprintln!("[Step 1/2] a client online on a working relay");
    let (addr, _srv) = spawn_relay(RelayLimits::default()).await;
    let k = NodeKey::generate();
    let mut h = online(addr, &k, NET1).await;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(50), h.recv()).await {}
    eprintln!("[Step 2/2] waking probes the link; the relay answers, nothing reconnects");
    h.wake();
    let r = tokio::time::timeout(Duration::from_secs(4), h.recv()).await;
    assert!(r.is_err(), "unexpected event: {r:?}");
    assert!(h.is_online());
}

#[tokio::test]
async fn wake_on_a_dead_link_reconnects_at_once() {
    eprintln!("[Step 1/3] a client online through a forwarder");
    let (addr, _srv) = spawn_relay(RelayLimits::default()).await;
    let bh = Blackhole::to(addr).await;
    let k = NodeKey::generate();
    let mut h = online(bh.addr, &k, NET1).await;
    while let Ok(Some(_)) = tokio::time::timeout(Duration::from_millis(50), h.recv()).await {}
    eprintln!("[Step 2/3] the link dies silently (the phone slept)");
    bh.mute();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(h.is_online(), "nothing tells the client yet");
    eprintln!("[Step 3/3] waking finds it dead and reconnects within a few seconds");
    let t = std::time::Instant::now();
    h.wake();
    let got = tokio::time::timeout(Duration::from_secs(5), h.recv()).await;
    assert_eq!(
        got.ok().flatten(),
        Some(Event::Disconnected),
        "the dead link was not noticed"
    );
    let got = tokio::time::timeout(Duration::from_secs(5), h.recv()).await;
    assert_eq!(got.ok().flatten(), Some(Event::Connected));
    assert!(
        t.elapsed() < Duration::from_secs(6),
        "took {:?}",
        t.elapsed()
    );
}

#[tokio::test]
async fn wake_skips_the_reconnect_backoff() {
    eprintln!("[Step 1/2] the relay is down; the client waits a long backoff");
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let k = NodeKey::generate();
    let mut cfg = fast_cfg(addr, &k, NET1);
    cfg.backoff_base = Duration::from_secs(30);
    cfg.backoff_max = Duration::from_secs(30);
    let h = RelayHandle::connect(cfg);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let tl = tokio::net::TcpListener::bind(addr).await.unwrap();
    let _srv = serve_on(tl, RelayLimits::default());
    eprintln!("[Step 2/2] the relay is back; waking connects now, not in 30 s");
    h.wake();
    h.wait_online(Duration::from_secs(3)).await.unwrap();
}
