//! Two devices that reach each other directly and through a relay, and the choice between them.
mod net;

use axum::http::StatusCode;
use http_body_util::BodyExt;
use net::{N, pair, start_with};
use octo_net::relay::{Relay, router};
use octo_server::node::{LanOpts, NodeOpts};
use serde_json::{Value, json};
use std::time::Duration;

fn opts() -> NodeOpts {
    NodeOpts {
        connect_timeout: Duration::from_millis(1500),
        lan: LanOpts {
            bind: Some("127.0.0.1:0".parse().unwrap()),
            on: true,
        },
        ..Default::default()
    }
}

/// Only connects itself: it says 127.0.0.1, where nothing listens.
fn phone() -> NodeOpts {
    let mut o = opts();
    o.lan.bind = Some("127.0.0.2:0".parse().unwrap());
    o
}

/// A relay that is off, connections included, once this is dropped.
struct On(Option<tokio::runtime::Runtime>);

impl Drop for On {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

async fn relay() -> (String, On) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .unwrap();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.set_nonblocking(true).unwrap();
    let addr = l.local_addr().unwrap();
    rt.spawn(async move {
        let l = tokio::net::TcpListener::from_std(l).unwrap();
        let _ = axum::serve(l, router(Relay::new(Default::default()).unwrap())).await;
    });
    (format!("ws://{addr}/relay"), On(Some(rt)))
}

async fn node(n: &N, id: &str) -> Value {
    let (_, v) = n.json("GET", "/api/nodes", None).await;
    let all = v.as_array().unwrap().clone();
    all.into_iter()
        .find(|x| x["node_id"] == id)
        .unwrap_or(Value::Null)
}

/// Waits until `n` reaches `id` over `way` (`null`: not at all).
async fn reaches(n: &N, id: &str, way: Value) -> Value {
    let mut last = Value::Null;
    for _ in 0..300 {
        last = node(n, id).await;
        if last["link"]["in_use"] == way {
            return last;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("wanted {way}, got {last}");
}

async fn threads(n: &N, id: &str) -> StatusCode {
    n.call("GET", &format!("/api/nodes/{id}/threads"), None)
        .await
        .status()
}

/// Asks until it works: a change of the way may cost the request that was under way.
async fn works(n: &N, id: &str) {
    for _ in 0..40 {
        if threads(n, id).await == StatusCode::OK {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("no answer");
}

async fn over(n: &N, id: &str, way: &str) {
    let uri = format!("/api/nodes/{id}/connect-over");
    let r = n.call("PATCH", &uri, Some(json!({"over": way}))).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
}

async fn lan(n: &N, on: bool) {
    let r = n
        .call("PATCH", "/api/settings", Some(json!({"lan": on})))
        .await;
    assert_eq!(r.status(), StatusCode::OK);
}

async fn two(url: &str) -> (N, N, String, String) {
    two_with(url, opts()).await
}

async fn two_with(url: &str, second: NodeOpts) -> (N, N, String, String) {
    let a = start_with(url, "alpha", opts()).await;
    let b = start_with(url, "beta", second).await;
    pair(&a, &b, true).await;
    let (ia, ib) = (a.id().await, b.id().await);
    (a, b, ia, ib)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn at_home_devices_connect_directly_and_do_without_the_relay() {
    let (url, on) = relay().await;
    let (a, b, ia, ib) = two(&url).await;
    reaches(&a, &ib, json!("wifi")).await;
    reaches(&b, &ia, json!("wifi")).await;
    works(&a, &ib).await;
    drop(on);
    tokio::time::sleep(Duration::from_millis(500)).await;
    for _ in 0..5 {
        assert_eq!(threads(&a, &ib).await, StatusCode::OK);
        assert_eq!(threads(&b, &ia).await, StatusCode::OK);
    }
    let n = node(&a, &ib).await;
    assert_eq!(
        (&n["online"], &n["link"]["wifi"]),
        (&json!(true), &json!(true))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn when_the_direct_way_goes_the_relay_takes_over_and_back() {
    let (url, _rt) = relay().await;
    let (a, b, ia, ib) = two(&url).await;
    reaches(&a, &ib, json!("wifi")).await;
    lan(&b, false).await;
    let n = reaches(&a, &ib, json!("relay")).await;
    assert_eq!(n["link"]["wifi"], false);
    works(&a, &ib).await;
    works(&b, &ia).await;
    let (_, v) = b.json("GET", "/api/lan", None).await;
    assert_eq!((&v["on"], &v["port"]), (&json!(false), &Value::Null));
    assert_eq!(node(&b, &ia).await["link"]["wifi_problem"], "off_here");
    lan(&b, true).await;
    reaches(&a, &ib, json!("wifi")).await;
    works(&a, &ib).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_relay_chosen_by_hand_is_used_at_home_too() {
    let (url, _rt) = relay().await;
    let (a, b, ia, ib) = two(&url).await;
    reaches(&a, &ib, json!("wifi")).await;
    over(&a, &ib, "relay").await;
    let n = reaches(&a, &ib, json!("relay")).await;
    assert_eq!(n["link"]["over"], "relay");
    // Both directions: the other device follows.
    reaches(&b, &ia, json!("relay")).await;
    works(&a, &ib).await;
    works(&b, &ia).await;
    // It stays so, though both could connect directly.
    tokio::time::sleep(Duration::from_secs(4)).await;
    assert_eq!(node(&a, &ib).await["link"]["wifi"], false);
    assert_eq!(node(&b, &ia).await["link"]["wifi"], false);
    over(&a, &ib, "auto").await;
    reaches(&a, &ib, json!("wifi")).await;
    works(&a, &ib).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wifi_chosen_by_hand_never_falls_back_to_the_relay() {
    let (url, _rt) = relay().await;
    let (a, b, _, ib) = two(&url).await;
    reaches(&a, &ib, json!("wifi")).await;
    over(&a, &ib, "wifi").await;
    works(&a, &ib).await;
    lan(&b, false).await;
    let n = reaches(&a, &ib, Value::Null).await;
    assert_eq!(
        (&n["online"], &n["link"]["over"]),
        (&json!(false), &json!("wifi"))
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_ne!(
        threads(&a, &ib).await,
        StatusCode::OK,
        "the relay is not used"
    );
    // Changed back by hand: the relay carries it at once.
    over(&a, &ib, "auto").await;
    reaches(&a, &ib, json!("relay")).await;
    works(&a, &ib).await;
}

/// A phone takes no connections: it has to learn that the computer takes them again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_follows_when_the_computer_goes_from_relay_to_wifi_only() {
    let (url, _rt) = relay().await;
    let (a, b, ia, ib) = two_with(&url, phone()).await;
    reaches(&a, &ib, json!("wifi")).await;
    over(&a, &ib, "relay").await;
    reaches(&b, &ia, json!("relay")).await;
    works(&a, &ib).await;
    over(&a, &ib, "wifi").await;
    reaches(&a, &ib, json!("wifi")).await;
    works(&a, &ib).await;
}

/// Nothing can be told over the relay then: the phone tries where the computer was.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_phone_comes_back_to_a_computer_on_wifi_only_that_was_off() {
    let (url, _rt) = relay().await;
    let mut pc = opts();
    // The same port again after off and on, as on a real computer.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    pc.lan.bind = Some(free.local_addr().unwrap());
    drop(free);
    let a = start_with(&url, "alpha", pc).await;
    let b = start_with(&url, "beta", phone()).await;
    pair(&a, &b, true).await;
    let ib = b.id().await;
    reaches(&a, &ib, json!("wifi")).await;
    over(&a, &ib, "wifi").await;
    lan(&a, false).await;
    reaches(&a, &ib, Value::Null).await;
    lan(&a, true).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let r = b.call("POST", "/api/network/wake", None).await;
    assert_eq!(r.status(), StatusCode::NO_CONTENT);
    reaches(&a, &ib, json!("wifi")).await;
    works(&a, &ib).await;
}

/// A download that is running when the devices find each other goes on where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_running_download_survives_the_change_to_the_direct_way() {
    let (url, _rt) = relay().await;
    let (a, b, _, ib) = two(&url).await;
    lan(&b, false).await;
    reaches(&a, &ib, json!("relay")).await;
    works(&a, &ib).await;
    download(&a, &b, &ib, async || {
        lan(&b, true).await;
        reaches(&a, &ib, json!("wifi")).await;
    })
    .await;
}

/// Reads a big file from `b` and calls `then` once a part of it is here.
async fn download(a: &N, b: &N, ib: &str, then: impl AsyncFnOnce()) {
    let data: Vec<u8> = (0..12_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(b.hub.files().public_dir().join("big.bin"), &data).unwrap();
    let uri = format!("/api/nodes/{ib}/files/public/content?path=big.bin");
    let mut body = a.call("GET", &uri, None).await.into_body();
    let (mut got, mut then) = (Vec::new(), Some(then));
    while let Some(f) = body.frame().await {
        got.extend_from_slice(&f.expect("the download goes on").into_data().unwrap());
        if got.len() > 1_000_000
            && let Some(then) = then.take()
        {
            then().await;
        }
    }
    assert!(
        then.is_none() && got == data,
        "{} of {}",
        got.len(),
        data.len()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_choice_that_keeps_the_way_interrupts_nothing() {
    let (url, _rt) = relay().await;
    let (a, b, _, ib) = two(&url).await;
    reaches(&a, &ib, json!("wifi")).await;
    works(&a, &ib).await;
    download(&a, &b, &ib, async || {
        over(&a, &ib, "wifi").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        over(&a, &ib, "auto").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    })
    .await;
}

/// It does not use the relay for the one that removed it, and was away then.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_device_on_wifi_only_learns_it_directly() {
    let (url, _rt) = relay().await;
    let (a, b, ia, ib) = two(&url).await;
    reaches(&b, &ia, json!("wifi")).await;
    over(&b, &ia, "wifi").await;
    lan(&b, false).await;
    reaches(&b, &ia, Value::Null).await;
    let r = a.call("DELETE", &format!("/api/nodes/{ib}"), None).await;
    assert!(r.status().is_success());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!node(&b, &ia).await.is_null(), "not told yet");
    lan(&b, true).await;
    for _ in 0..200 {
        if node(&b, &ia).await.is_null() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("it was never told");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_device_loses_the_direct_connection() {
    let (url, _rt) = relay().await;
    let (a, b, ia, ib) = two(&url).await;
    reaches(&b, &ia, json!("wifi")).await;
    let r = a.call("DELETE", &format!("/api/nodes/{ib}"), None).await;
    assert!(r.status().is_success());
    for _ in 0..100 {
        if node(&b, &ia).await.is_null() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(node(&b, &ia).await.is_null(), "it was told");
    let r = a
        .call(
            "PATCH",
            &format!("/api/nodes/{ib}/connect-over"),
            Some(json!({"over": "wifi"})),
        )
        .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}
