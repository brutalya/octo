#![cfg(unix)] // uses tests/fixtures/fake_cli.sh; unix only
use axum::Router;
use axum::body::Body;
use axum::http::{Request, Response, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tower::ServiceExt;

fn app() -> (Router, tempfile::TempDir) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    let fake = PathBuf::from(format!(
        "{}/../../tests/fixtures/fake_cli.sh",
        env!("CARGO_MANIFEST_DIR")
    ));
    // agy's own data dir must exist for confirm mode; keep it inside the temp dir, not the real home
    let agy_dir = dir.join("gemini").join("antigravity-cli");
    std::fs::create_dir_all(&agy_dir).unwrap();
    let cfg = Config {
        data_dir: dir,
        agy_dir,
        claude_bin: fake.clone(),
        agy_bin: fake,
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    (
        octo_server::app(
            Arc::new(Hub::new(cfg, "test-node").unwrap()),
            Default::default(),
        ),
        tmp,
    )
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> Response<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    app.clone().oneshot(b.body(body).unwrap()).await.unwrap()
}

async fn text(r: Response<Body>) -> String {
    String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap()
}

async fn json_of(r: Response<Body>) -> Value {
    serde_json::from_str(&text(r).await).unwrap()
}

async fn new_thread(app: &Router, provider: &str, space: &str) -> String {
    let r = call(
        app,
        "POST",
        "/api/threads",
        Some(json!({"provider": provider, "space": space})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    json_of(r).await["id"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn providers_listed() {
    let (app, _d) = app();
    let v = json_of(call(&app, "GET", "/api/providers", None).await).await;
    let v = v.as_array().unwrap();
    assert_eq!(v.len(), 4);
    assert_eq!(v[0]["kind"], "claude");
    assert_eq!(v[0]["installed"], true);
    assert_eq!(v[0]["version"], "9.9.9 (fake)");
    assert_eq!(v[0]["is_local"], false);
}

#[tokio::test]
async fn private_non_local_rejected_on_create() {
    let (app, _d) = app();
    for provider in ["claude", "antigravity"] {
        let r = call(
            &app,
            "POST",
            "/api/threads",
            Some(json!({"provider": provider, "space": "private"})),
        )
        .await;
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }
    let t = json_of(call(&app, "GET", "/api/threads", None).await).await;
    assert!(t.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn send_streams_and_persists() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let r = call(
        &app,
        "POST",
        &format!("/api/threads/{id}/messages"),
        Some(json!({"content": "hello there"})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/event-stream")
    );
    let body = text(r).await;
    assert!(body.contains("event: session"), "{body}");
    assert!(body.contains("event: text_delta"), "{body}");
    assert!(body.contains(r#""text":"ok""#), "{body}");
    assert!(body.contains("event: done"), "{body}");

    let m = json_of(call(&app, "GET", &format!("/api/threads/{id}/messages"), None).await).await;
    assert_eq!(m[0]["role"], "user");
    assert_eq!(m[0]["content"], "hello there");
    assert_eq!(m[1]["role"], "assistant");
    assert_eq!(m[1]["content"], "ok");

    let t = json_of(call(&app, "GET", "/api/threads", None).await).await;
    assert_eq!(t[0]["title"], "hello there");

    // follow-up resumes (fake picks the resume fixture) and appends
    let r = call(
        &app,
        "POST",
        &format!("/api/threads/{id}/messages"),
        Some(json!({"content": "again"})),
    )
    .await;
    assert!(text(r).await.contains("event: done"));
    let m = json_of(call(&app, "GET", &format!("/api/threads/{id}/messages"), None).await).await;
    assert_eq!(m.as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn antigravity_streams() {
    let (app, _d) = app();
    let id = new_thread(&app, "antigravity", "public").await;
    let r = call(
        &app,
        "POST",
        &format!("/api/threads/{id}/messages"),
        Some(json!({"content": "hi"})),
    )
    .await;
    let body = text(r).await;
    assert!(
        body.contains("event: text_delta") && body.contains("event: done"),
        "{body}"
    );
}

#[tokio::test]
async fn process_failure_persists_error() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let r = call(
        &app,
        "POST",
        &format!("/api/threads/{id}/messages"),
        Some(json!({"content": "FAIL"})),
    )
    .await;
    assert!(text(r).await.contains("event: error"));
    let m = json_of(call(&app, "GET", &format!("/api/threads/{id}/messages"), None).await).await;
    assert_eq!(m[1]["role"], "error");
    assert!(m[1]["content"].as_str().unwrap().contains("fake failure"));
}

#[tokio::test]
async fn concurrent_run_409_then_cancel() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let uri = format!("/api/threads/{id}/messages");
    let mut first = call(&app, "POST", &uri, Some(json!({"content": "SLOW"}))).await;
    assert_eq!(first.status(), StatusCode::OK);
    let frame = first.body_mut().frame().await.unwrap().unwrap();
    let mut body = String::from_utf8_lossy(frame.data_ref().unwrap()).to_string();
    let second = call(&app, "POST", &uri, Some(json!({"content": "x"}))).await;
    assert_eq!(second.status(), StatusCode::CONFLICT);
    let c = call(&app, "POST", &format!("/api/threads/{id}/cancel"), None).await;
    assert_eq!(c.status(), StatusCode::NO_CONTENT);
    body += &tokio::time::timeout(Duration::from_secs(5), text(first))
        .await
        .unwrap();
    assert!(body.contains("event: session"), "{body}");
    assert!(!body.contains("event: done"));
}

/// A client reloads the thread as soon as the cancel is answered (#140).
#[tokio::test]
async fn cancel_answers_once_the_partial_reply_is_stored() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let uri = format!("/api/threads/{id}/messages");
    eprintln!("[Step 1/3] a run streams text and does not end");
    let mut first = call(&app, "POST", &uri, Some(json!({"content": "PARTIAL"}))).await;
    let mut body = String::new();
    while !body.contains("event: text_delta") {
        let frame = tokio::time::timeout(Duration::from_secs(5), first.body_mut().frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        body += &String::from_utf8_lossy(frame.data_ref().unwrap());
    }
    let rest = tokio::spawn(text(first));
    eprintln!("[Step 2/3] cancel: the CLI ignores SIGTERM, so the run takes a while to end");
    let c = call(&app, "POST", &format!("/api/threads/{id}/cancel"), None).await;
    assert_eq!(c.status(), StatusCode::NO_CONTENT);
    eprintln!("[Step 3/3] at once: the run is over, its text is stored, a new one may start");
    let r = call(&app, "GET", &format!("/api/threads/{id}/run"), None).await;
    assert_eq!(json_of(r).await, json!({"running": false}));
    let m = json_of(call(&app, "GET", &uri, None).await).await;
    assert_eq!(m.as_array().unwrap().len(), 2, "{m}");
    assert_eq!(m[1]["role"], "assistant");
    assert!(!rest.await.unwrap().contains("event: done"));
    let next = call(&app, "POST", &uri, Some(json!({"content": "x"}))).await;
    assert_eq!(next.status(), StatusCode::OK);
}

#[tokio::test]
async fn cancel_without_a_run_answers_at_once() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    for id in [id.as_str(), "nope"] {
        let uri = format!("/api/threads/{id}/cancel");
        let c = tokio::time::timeout(Duration::from_secs(1), call(&app, "POST", &uri, None));
        assert_eq!(c.await.unwrap().status(), StatusCode::NO_CONTENT);
    }
}

#[tokio::test]
async fn run_state_follows_the_run() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let run = format!("/api/threads/{id}/run");
    eprintln!("[Step 1/4] idle thread: not running");
    let r = call(&app, "GET", &run, None).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(json_of(r).await, json!({"running": false}));
    eprintln!("[Step 2/4] a slow run is going: running, also with no client reading");
    let uri = format!("/api/threads/{id}/messages");
    let mut first = call(&app, "POST", &uri, Some(json!({"content": "SLOW"}))).await;
    assert_eq!(first.status(), StatusCode::OK);
    first.body_mut().frame().await.unwrap().unwrap();
    drop(first);
    assert_eq!(
        json_of(call(&app, "GET", &run, None).await).await,
        json!({"running": true})
    );
    eprintln!("[Step 3/4] cancelled: not running any more");
    call(&app, "POST", &format!("/api/threads/{id}/cancel"), None).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let v = json_of(call(&app, "GET", &run, None).await).await;
        if v == json!({"running": false}) {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "still running: {v}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    eprintln!("[Step 4/4] unknown thread: 404");
    let r = call(&app, "GET", "/api/threads/nope/run", None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn delete_thread_and_unknown() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    assert_eq!(
        call(&app, "DELETE", &format!("/api/threads/{id}"), None)
            .await
            .status(),
        StatusCode::NO_CONTENT
    );
    let r = call(
        &app,
        "POST",
        &format!("/api/threads/{id}/messages"),
        Some(json!({"content": "x"})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn serves_web_dir_with_index_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("index.html"), "<html>octo</html>").unwrap();
    let (_, d) = app();
    let cfg = Config {
        data_dir: d.path().to_path_buf(),
        claude_bin: "x".into(),
        agy_bin: "x".into(),
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    let app = octo_server::app(
        Arc::new(Hub::new(cfg, "test-node").unwrap()),
        octo_server::AppConfig {
            web: Some(octo_server::WebAssets::Dir(tmp.path().to_path_buf())),
            ..Default::default()
        },
    );
    for uri in ["/", "/some/client/route"] {
        let r = call(&app, "GET", uri, None).await;
        assert_eq!(r.status(), StatusCode::OK, "{uri}");
        assert_eq!(text(r).await, "<html>octo</html>");
    }
    let r = call(&app, "GET", "/api/threads", None).await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn serves_embedded_assets_with_index_fallback() {
    let (_, d) = app();
    let cfg = Config {
        data_dir: d.path().to_path_buf(),
        claude_bin: "x".into(),
        agy_bin: "x".into(),
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    let assets = octo_server::WebAssets::Embedded(Arc::new(|path: &str| match path {
        "index.html" => Some((b"<html>octo</html>".to_vec(), "text/html".to_string())),
        "assets/app.js" => Some((b"console.log(1)".to_vec(), "text/javascript".to_string())),
        _ => None,
    }));
    let app = octo_server::app(
        Arc::new(Hub::new(cfg, "test-node").unwrap()),
        octo_server::AppConfig {
            web: Some(assets),
            ..Default::default()
        },
    );
    for uri in ["/", "/some/client/route"] {
        let r = call(&app, "GET", uri, None).await;
        assert_eq!(r.status(), StatusCode::OK, "{uri}");
        assert_eq!(text(r).await, "<html>octo</html>");
    }
    let r = call(&app, "GET", "/assets/app.js", None).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(r.headers()["content-type"], "text/javascript");
    assert_eq!(text(r).await, "console.log(1)");
    let r = call(&app, "GET", "/api/threads", None).await;
    assert_eq!(r.status(), StatusCode::OK);
}

#[tokio::test]
async fn approval_defaults_to_confirm_and_can_be_patched() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let t = json_of(call(&app, "GET", "/api/threads", None).await).await;
    assert_eq!(t[0]["approval"], "confirm");

    let r = call(
        &app,
        "POST",
        "/api/threads",
        Some(json!({"provider": "claude", "space": "public", "approval": "auto"})),
    )
    .await;
    assert_eq!(json_of(r).await["approval"], "auto");

    let r = call(
        &app,
        "PATCH",
        &format!("/api/threads/{id}"),
        Some(json!({"approval": "auto"})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(json_of(r).await["approval"], "auto");
    let t = json_of(call(&app, "GET", "/api/threads", None).await).await;
    assert!(
        t.as_array()
            .unwrap()
            .iter()
            .any(|x| x["id"] == id.as_str() && x["approval"] == "auto")
    );

    let r = call(
        &app,
        "PATCH",
        &format!("/api/threads/{id}"),
        Some(json!({"approval": "bogus"})),
    )
    .await;
    assert!(r.status().is_client_error());
    let r = call(
        &app,
        "PATCH",
        "/api/threads/nope",
        Some(json!({"approval": "auto"})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

fn web_app(web: octo_server::WebAssets) -> (Router, tempfile::TempDir) {
    let (_, d) = app();
    let cfg = Config {
        data_dir: d.path().to_path_buf(),
        claude_bin: "x".into(),
        agy_bin: "x".into(),
        openrouter_base: String::new(),
        ..Config::new(None)
    };
    let app = octo_server::app(
        Arc::new(Hub::new(cfg, "test-node").unwrap()),
        octo_server::AppConfig {
            web: Some(web),
            ..Default::default()
        },
    );
    (app, d)
}

#[tokio::test]
async fn web_assets_have_csp_and_unknown_files_are_404() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::create_dir(tmp.path().join("assets")).unwrap();
    std::fs::write(tmp.path().join("index.html"), "<html>octo</html>").unwrap();
    std::fs::write(tmp.path().join("assets/app.js"), "1").unwrap();
    let embedded = octo_server::WebAssets::Embedded(Arc::new(|p: &str| match p {
        "index.html" => Some((b"<html>octo</html>".to_vec(), "text/html".to_string())),
        "assets/app.js" => Some((b"1".to_vec(), "text/javascript".to_string())),
        _ => None,
    }));
    let dir = octo_server::WebAssets::Dir(tmp.path().to_path_buf());
    for web in [dir, embedded] {
        let (app, _d) = web_app(web);
        for (uri, status) in [
            ("/", StatusCode::OK),
            ("/some/client/route", StatusCode::OK),
            ("/assets/app.js", StatusCode::OK),
            ("/assets/missing.js", StatusCode::NOT_FOUND),
            ("/missing.png", StatusCode::NOT_FOUND),
            ("/a/b/c.map", StatusCode::NOT_FOUND),
        ] {
            let r = call(&app, "GET", uri, None).await;
            assert_eq!(r.status(), status, "{uri}");
            let csp = r.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .to_string();
            assert!(
                csp.contains("default-src 'self'") && csp.contains("frame-ancestors 'none'"),
                "{uri} {csp}"
            );
            assert!(csp.contains("object-src 'none'"));
            assert_eq!(r.headers()["x-content-type-options"], "nosniff", "{uri}");
            if status == StatusCode::NOT_FOUND {
                assert_ne!(
                    text(r).await,
                    "<html>octo</html>",
                    "{uri} must not be index.html"
                );
            }
        }
    }
}

/// A node installed on a server shows its page in a port tab of another device: only pages of
/// that device's own loopback may frame it, and only when the node asks for a token.
#[tokio::test]
async fn the_page_can_be_framed_on_loopback_only_with_a_token() {
    for (framed, token, expected) in [
        (
            true,
            Some("secret"),
            "frame-ancestors http://127.0.0.1:* http://localhost:*",
        ),
        (true, None, "frame-ancestors 'none'"),
        (false, Some("secret"), "frame-ancestors 'none'"),
    ] {
        let d = tempfile::tempdir().unwrap();
        let web = octo_server::WebAssets::Embedded(Arc::new(|p: &str| {
            (p == "index.html").then(|| (b"octo".to_vec(), "text/html".to_string()))
        }));
        let app = octo_server::app(
            Arc::new(Hub::new(Config::new(Some(d.path().into())), "test-node").unwrap()),
            octo_server::AppConfig {
                web: Some(web),
                token: token.map(String::from),
                framed,
                ..Default::default()
            },
        );
        let r = call(&app, "GET", "/", None).await;
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.ends_with(expected), "{framed} {token:?}: {csp}");
        assert_eq!(csp.matches("frame-ancestors").count(), 1);
    }
}

#[tokio::test]
async fn server_errors_do_not_leak_internals() {
    let (app, d) = app();
    let db = rusqlite::Connection::open(d.path().join("octo.db")).unwrap();
    db.execute_batch("DROP TABLE threads;").unwrap();
    let r = call(&app, "GET", "/api/threads", None).await;
    assert_eq!(r.status(), StatusCode::INTERNAL_SERVER_ERROR);
    let v = json_of(r).await;
    assert_eq!(v, json!({"error": "internal error"}));
}

/// #96: API answers carry Private titles, messages and file names; the browser must never
/// store them. Static assets stay cacheable.
#[tokio::test]
async fn api_responses_are_never_stored_by_the_browser() {
    let embedded = octo_server::WebAssets::Embedded(Arc::new(|p: &str| match p {
        "index.html" => Some((b"<html>octo</html>".to_vec(), "text/html".to_string())),
        "assets/app.js" => Some((b"1".to_vec(), "text/javascript".to_string())),
        _ => None,
    }));
    let (app, _d) = web_app(embedded);
    println!("[Step 1/3] a thread exists");
    let id = new_thread(&app, "claude", "public").await;
    println!("[Step 2/3] every /api answer says no-store, errors included");
    for uri in [
        "/api/threads".to_string(),
        format!("/api/threads/{id}/messages"),
        "/api/files/private".to_string(),
        "/api/settings".to_string(),
        "/api/threads/nope/messages".to_string(),
        "/api/doesnotexist".to_string(),
    ] {
        let r = call(&app, "GET", &uri, None).await;
        assert_eq!(
            r.headers()
                .get("cache-control")
                .map(|v| v.to_str().unwrap()),
            Some("no-store"),
            "{uri}"
        );
    }
    println!("[Step 3/3] static assets are not marked no-store");
    let r = call(&app, "GET", "/assets/app.js", None).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert!(
        r.headers()
            .get("cache-control")
            .is_none_or(|v| v != "no-store")
    );
}

/// #98: an unknown /api path is a JSON 404 for every method, never the web UI's index.html.
#[tokio::test]
async fn unknown_api_paths_are_json_404_not_the_web_ui() {
    let embedded = octo_server::WebAssets::Embedded(Arc::new(|p: &str| match p {
        "index.html" => Some((b"<html>octo</html>".to_vec(), "text/html".to_string())),
        _ => None,
    }));
    let (app, _d) = web_app(embedded);
    for (method, uri) in [
        ("GET", "/api/doesnotexist"),
        ("GET", "/api/sync/private/manifest"),
        ("POST", "/api/doesnotexist"),
        ("DELETE", "/api/a/b/c"),
    ] {
        let r = call(&app, method, uri, None).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "{method} {uri}");
        assert!(
            r.headers()["content-type"]
                .to_str()
                .unwrap()
                .starts_with("application/json"),
            "{method} {uri}"
        );
        assert_eq!(json_of(r).await, json!({"error": "not found"}));
    }
    // a known route with the wrong method stays 405; client routes still get the web UI
    let r = call(&app, "PUT", "/api/threads", None).await;
    assert_eq!(r.status(), StatusCode::METHOD_NOT_ALLOWED);
    let r = call(&app, "GET", "/some/client/route", None).await;
    assert_eq!(text(r).await, "<html>octo</html>");
}

#[tokio::test]
async fn model_and_effort_can_be_patched_and_are_validated() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let uri = format!("/api/threads/{id}");

    let r = call(
        &app,
        "PATCH",
        &uri,
        Some(json!({"model": "opus", "effort": "high"})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::OK);
    let t = json_of(r).await;
    assert_eq!(
        (t["model"].as_str(), t["effort"].as_str()),
        (Some("opus"), Some("high"))
    );
    assert_eq!(t["approval"], "confirm", "approval untouched");

    // approval alone keeps the model
    let t = json_of(call(&app, "PATCH", &uri, Some(json!({"approval": "auto"}))).await).await;
    assert_eq!(
        (t["model"].as_str(), t["approval"].as_str()),
        (Some("opus"), Some("auto"))
    );

    // back to the CLI's default
    let t = json_of(call(&app, "PATCH", &uri, Some(json!({"model": null}))).await).await;
    assert!(t["model"].is_null() && t["effort"].is_null());

    for bad in [
        json!({"model": "--dangerously-skip-permissions"}),
        json!({"model": "opus", "effort": "extreme"}),
        json!({"model": "a\nb"}),
        json!({"model": "x".repeat(201)}),
    ] {
        let r = call(&app, "PATCH", &uri, Some(bad.clone())).await;
        assert!(r.status().is_client_error(), "{bad}");
    }
}

#[tokio::test]
async fn http_threads_need_a_model_and_take_no_effort() {
    let (app, _d) = app();
    let r = call(
        &app,
        "POST",
        "/api/threads",
        Some(json!({"provider": "openrouter", "space": "public", "model": "a/b"})),
    )
    .await;
    let id = json_of(r).await["id"].as_str().unwrap().to_string();
    let uri = format!("/api/threads/{id}");
    let r = call(&app, "PATCH", &uri, Some(json!({"model": null}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let r = call(
        &app,
        "PATCH",
        &uri,
        Some(json!({"model": "c/d", "effort": "high"})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    let t = json_of(call(&app, "PATCH", &uri, Some(json!({"model": "c/d"}))).await).await;
    assert_eq!(t["model"], "c/d");
}

#[tokio::test]
async fn cli_threads_cannot_be_created_with_a_flag_as_model() {
    let (app, _d) = app();
    let r = call(
        &app,
        "POST",
        "/api/threads",
        Some(json!({"provider": "claude", "space": "public", "model": "-x"})),
    )
    .await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn cli_model_lists() {
    let (app, _d) = app();
    let v = json_of(call(&app, "GET", "/api/providers/claude/models", None).await).await;
    assert_eq!(v[0]["id"], "opus");
    assert_eq!(
        v[0]["efforts"],
        json!(["low", "medium", "high", "xhigh", "max"])
    );
    let v = json_of(call(&app, "GET", "/api/providers/antigravity/models", None).await).await;
    assert_eq!(
        v,
        json!([{"id": "fake-model", "name": "Fake Model", "efforts": ["low", "high"]}])
    );
}

#[tokio::test]
async fn context_breakdown_of_a_claude_thread() {
    let (app, _d) = app();
    let id = new_thread(&app, "claude", "public").await;
    let uri = format!("/api/threads/{id}/context");
    eprintln!("[Step 1/4] before the first turn: empty");
    let r = call(&app, "GET", &uri, None).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(json_of(r).await, json!({"model": null, "categories": []}));
    eprintln!("[Step 2/4] after a turn: the /context categories");
    let msg = format!("/api/threads/{id}/messages");
    text(call(&app, "POST", &msg, Some(json!({"content": "hi"}))).await).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let v = loop {
        let r = call(&app, "GET", &uri, None).await;
        if r.status() == StatusCode::OK {
            break json_of(r).await;
        }
        assert!(std::time::Instant::now() < deadline, "{}", r.status());
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    let cats = v["categories"].as_array().unwrap();
    assert_eq!(cats.len(), 10, "{v}");
    assert_eq!(
        cats[0],
        json!({"name": "System prompt", "tokens": 3800, "percent": 0.4})
    );
    eprintln!("[Step 3/4] not a Claude thread: 400");
    let agy = new_thread(&app, "antigravity", "public").await;
    let r = call(&app, "GET", &format!("/api/threads/{agy}/context"), None).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    eprintln!("[Step 4/4] unknown thread: 404");
    let r = call(&app, "GET", "/api/threads/nope/context", None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn apis_are_saved_checked_and_removed() {
    let (app, _d) = app();
    let api = json!({"name": "Home", "url": "http://127.0.0.1:1/v1", "key": "sk-secret-key-ABCD1234", "model": "qwen3"});
    let r = call(&app, "POST", "/api/settings/apis", Some(api.clone())).await;
    assert_eq!(r.status(), StatusCode::OK);
    let v = json_of(r).await;
    assert_eq!(v["apis"][0]["key"], "sk-...1234");
    assert_eq!(v["apis"][0]["is_local"], true);
    let id = v["apis"][0]["id"].as_str().unwrap().to_string();

    let new =
        |connection: &str| json!({"provider": "api", "space": "private", "connection": connection});
    let r = call(&app, "POST", "/api/threads", Some(new(&id))).await;
    assert_eq!(r.status(), StatusCode::OK);
    let t = json_of(r).await;
    assert_eq!(
        (&t["model"], &t["connection"]),
        (&json!("qwen3"), &json!(id))
    );
    let r = call(&app, "POST", "/api/threads", Some(new("nope"))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // nothing listens there
    let r = call(&app, "POST", "/api/settings/apis/check", Some(api)).await;
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);
    assert_eq!(json_of(r).await["error"], "cannot reach Home");
    let models = format!("/api/providers/api/models?connection={id}");
    let r = call(&app, "GET", &models, None).await;
    assert_eq!(r.status(), StatusCode::BAD_GATEWAY);

    let one = format!("/api/settings/apis/{id}");
    let r = call(&app, "DELETE", &one, None).await;
    assert_eq!(json_of(r).await["apis"], json!([]));
    let r = call(&app, "DELETE", &one, None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_tools_of_a_chat_are_set_and_its_calls_listed() {
    let (app, _d) = app();
    let api = json!({"name": "Home", "url": "http://127.0.0.1:1/v1", "model": "qwen3"});
    let v = json_of(call(&app, "POST", "/api/settings/apis", Some(api)).await).await;
    let new = json!({"provider": "api", "space": "private", "connection": v["apis"][0]["id"]});
    let t = json_of(call(&app, "POST", "/api/threads", Some(new)).await).await;
    assert!(t.get("tools").is_none());
    let at = format!("/api/threads/{}", t["id"].as_str().unwrap());

    let tools = json!({"products": {"add": "auto"}});
    let r = call(&app, "PATCH", &at, Some(json!({"tools": tools}))).await;
    assert_eq!(r.status(), StatusCode::OK);
    assert_eq!(json_of(r).await["tools"], tools);
    let r = call(&app, "PATCH", &at, Some(json!({"tools": {"weather": {}}}))).await;
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    let r = call(&app, "GET", &format!("{at}/calls"), None).await;
    assert_eq!(json_of(r).await, json!([]));
    let r = call(&app, "GET", "/api/threads/nope/calls", None).await;
    assert_eq!(r.status(), StatusCode::NOT_FOUND);
}
