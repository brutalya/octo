use octo_core::Config;
use octo_desktop::start_server;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

async fn get(addr: std::net::SocketAddr, path: &str, token: Option<&str>) -> (u16, String) {
    let mut s = TcpStream::connect(addr).await.unwrap();
    let auth = token
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    let req = format!("GET {path} HTTP/1.1\r\nHost: x\r\n{auth}Connection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut buf = String::new();
    s.read_to_string(&mut buf).await.unwrap();
    let status = buf.split(' ').nth(1).unwrap().parse().unwrap();
    (status, buf)
}

#[tokio::test]
async fn embedded_server_serves_ui_and_guards_api() {
    let tmp = tempfile::tempdir().unwrap();
    let web = tmp.path().join("web");
    std::fs::create_dir(&web).unwrap();
    std::fs::write(web.join("index.html"), "<html>octo-ui</html>").unwrap();
    let cfg = Config::new(Some(tmp.path().join("data")));
    let server = start_server(cfg, Some(octo_server::WebAssets::Dir(web)))
        .await
        .unwrap();

    assert_ne!(server.addr.port(), 0);
    assert!(server.addr.ip().is_loopback());
    assert_eq!(server.token.len(), 64);

    let (st, body) = get(server.addr, "/", None).await;
    assert_eq!(st, 200);
    assert!(body.contains("octo-ui"));
    assert_eq!(get(server.addr, "/api/providers", None).await.0, 401);
    assert_eq!(
        get(server.addr, "/api/providers", Some("nope")).await.0,
        401
    );
    let tok = server.token.clone();
    assert_eq!(get(server.addr, "/api/providers", Some(&tok)).await.0, 200);
    // The node service runs here too (pairing, sync and the tunnel need it).
    assert_eq!(get(server.addr, "/api/nodes", Some(&tok)).await.0, 200);
    server.shutdown().await;
}

#[test]
fn tokens_are_unique_and_injected() {
    assert_ne!(octo_desktop::new_token(), octo_desktop::new_token());
    let js = octo_desktop::init_script("abc", "http://127.0.0.1:4321");
    assert!(js.contains("__OCTO_TOKEN__ = \"abc\""));
    assert!(js.contains("location.origin === \"http://127.0.0.1:4321\""));
    // the UI renders links without target=_blank inside the app, so a tap is a navigation
    // the guard opens in the system browser (Android has no new-window handler)
    assert!(js.contains("window.__OCTO_APP__ = true"));
}

#[test]
fn navigation_is_limited_to_the_embedded_server() {
    let addr: std::net::SocketAddr = "127.0.0.1:4321".parse().unwrap();
    let ok = |u: &str| octo_desktop::is_app_url(&u.parse().unwrap(), addr);
    assert!(ok("http://127.0.0.1:4321/"));
    assert!(ok("http://127.0.0.1:4321/some/route?x=1#y"));
    for bad in [
        "http://127.0.0.1:4322/",
        "https://127.0.0.1:4321/",
        "http://localhost:4321/",
        "http://127.0.0.1.evil.example:4321/",
        "http://evil.example/",
        "http://127.0.0.1@evil.example:4321/",
        "file:///etc/passwd",
        "javascript:alert(1)",
    ] {
        assert!(!ok(bad), "{bad}");
    }
}

#[test]
fn only_web_links_outside_the_app_go_to_the_browser() {
    let addr: std::net::SocketAddr = "127.0.0.1:4321".parse().unwrap();
    let link = |u: &str| octo_desktop::external_link(&u.parse().unwrap(), addr);
    assert_eq!(
        link("https://example.com/a?b=1").as_deref(),
        Some("https://example.com/a?b=1")
    );
    assert_eq!(
        link("http://example.com/").as_deref(),
        Some("http://example.com/")
    );
    for none in [
        "http://127.0.0.1:4321/",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "intent://x#Intent;end",
    ] {
        assert_eq!(link(none), None, "{none}");
    }
}

#[test]
fn pages_of_open_web_ports_load_unless_meant_for_the_browser() {
    let addr: std::net::SocketAddr = "127.0.0.1:4321".parse().unwrap();
    let page = |u: &str| octo_desktop::is_port_page(&u.parse().unwrap(), |p| p == 3000 || p == 80);
    assert!(page("http://127.0.0.1:3000/a?b=1#c"));
    assert!(page("http://127.0.0.1/"));
    assert!(page("http://localhost:3000/login"));
    assert!(page("blob:http://127.0.0.1:3000/0f"));
    for no in [
        "http://127.0.0.1:3001/",
        "http://localhost:3001/",
        "blob:http://127.0.0.1:3001/0f",
        "blob:https://example.com/0f",
        "https://127.0.0.1:3000/",
        "http://example.com:3000/",
        "http://127.0.0.1:3000/a#octo-outside",
    ] {
        assert!(!page(no), "{no}");
    }
    let out = "http://127.0.0.1:3000/a#octo-outside".parse().unwrap();
    assert_eq!(
        octo_desktop::external_link(&out, addr).as_deref(),
        Some("http://127.0.0.1:3000/a")
    );
    // A frame that a page loads by itself opens no browser.
    let followed = |u: &str| octo_desktop::is_followed(&u.parse().unwrap());
    assert!(followed("https://example.com/#octo-outside"));
    assert!(!followed("https://example.com/#a"));
    // The page's own fragment stays.
    let out = "http://127.0.0.1:3000/#/users#octo-outside"
        .parse()
        .unwrap();
    assert!(!page("http://127.0.0.1:3000/#/users#octo-outside"));
    assert_eq!(
        octo_desktop::external_link(&out, addr).as_deref(),
        Some("http://127.0.0.1:3000/#/users")
    );
}

/// On Android the navigation guard runs on the UI thread and the opener waits for that same
/// thread: opening inline hangs the app (ANR). The open must not need the calling thread.
#[test]
fn a_link_opens_without_holding_the_calling_thread() {
    use std::sync::mpsc;
    use std::time::Duration;
    let (caller_free_tx, caller_free_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel();
    octo_desktop::open_detached(move || {
        // like the opener: needs the calling thread to be free again
        let freed = caller_free_rx.recv_timeout(Duration::from_secs(2)).is_ok();
        let _ = done_tx.send(freed);
    });
    let _ = caller_free_tx.send(());
    let freed = done_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(freed, "the open ran on the calling thread");
}

/// A failed start names the step, so a phone's logcat says what was refused.
#[tokio::test]
async fn start_errors_name_the_failing_step() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("keys"), b"not a dir").unwrap();
    let Err(e) = start_server(Config::new(Some(data.clone())), None).await else {
        panic!("start must fail when keys/ is a file");
    };
    let msg = format!("{e:#}");
    assert!(msg.starts_with("node key"), "{msg}");

    std::fs::remove_file(data.join("keys")).unwrap();
    std::fs::create_dir_all(data.join("octo.db")).unwrap();
    let Err(e) = start_server(Config::new(Some(data)), None).await else {
        panic!("start must fail when octo.db is a directory");
    };
    assert!(format!("{e:#}").starts_with("open data"), "{e:#}");
}
