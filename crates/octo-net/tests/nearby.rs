//! Devices on the same local network, over real multicast on this machine.
use octo_net::identity::NodeKey;
use octo_net::nearby::{Announced, Looking};
use octo_net::pairing::{PairingCode, PairingToken};
use std::time::Duration;
use tokio::time::{sleep, timeout};

const WAIT: Duration = Duration::from_secs(20);

/// A port of its own for each test, away from the real one: nothing on the network is seen.
fn port() -> u16 {
    let s = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    s.local_addr().unwrap().port()
}

fn code(url: &str) -> PairingCode {
    let dir = tempfile::tempdir().unwrap();
    let key = NodeKey::load_or_create(&dir.path().join("k")).unwrap();
    PairingCode {
        relay_url: url.into(),
        token: PairingToken::generate(key.node_id()),
    }
}

async fn found(l: &Looking, n: usize) -> Vec<octo_net::nearby::Found> {
    timeout(WAIT, async {
        loop {
            let f = l.found();
            if f.len() == n {
                return f;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("expected {n} devices, found {:?}", l.found()))
}

#[tokio::test]
async fn a_device_is_found_and_gets_the_code_meant_for_it() {
    let p = port();
    let mut b = Announced::start(p, "pc-2", "0.2.29").unwrap();
    let mut c = Announced::start(p, "media-box", "0.2.21").unwrap();
    let a = Looking::start(p).unwrap();
    let f = found(&a, 2).await;
    assert_eq!(
        f.iter()
            .map(|d| (d.name.as_str(), d.version.as_str()))
            .collect::<Vec<_>>(),
        [("media-box", "0.2.21"), ("pc-2", "0.2.29")]
    );
    // A long relay code (own path and key) does not fit one TXT string.
    let url = format!(
        "wss://relay.example.com/{}?key={}",
        "p".repeat(200),
        "k".repeat(64)
    );
    let sent = code(&url);
    assert!(a.offer(&f[1].id, &sent).unwrap());
    let got = timeout(WAIT, b.offered()).await.unwrap().unwrap();
    assert_eq!(got.to_string(), sent.to_string());
    assert!(timeout(Duration::from_secs(2), c.offered()).await.is_err());
}

#[tokio::test]
async fn a_device_that_stops_is_no_longer_listed() {
    let p = port();
    let b = Announced::start(p, "pc-2", "0.2.29").unwrap();
    let a = Looking::start(p).unwrap();
    let id = found(&a, 1).await[0].id.clone();
    drop(b);
    found(&a, 0).await;
    assert!(!a.offer(&id, &code("wss://relay.example.com")).unwrap());
}

#[tokio::test]
async fn looking_announces_nothing() {
    let p = port();
    let a = Looking::start(p).unwrap();
    let other = Looking::start(p).unwrap();
    sleep(Duration::from_secs(2)).await;
    assert!(other.found().is_empty() && a.found().is_empty());
}
