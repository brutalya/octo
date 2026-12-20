use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt;
use octo_core::{Config, Hub};
use octo_server::AppConfig;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use tower::ServiceExt;

const SELF: &str = "selfnode";

fn app_at(root: &Path) -> Router {
    let mut cfg = Config::new(Some(root.to_path_buf()));
    cfg.claude_bin = root.join("no-such-claude");
    cfg.agy_bin = root.join("no-such-agy");
    cfg.claude_projects_dir = root.join("none");
    cfg.agy_dir = root.join("none");
    octo_server::app(Arc::new(Hub::new(cfg, SELF).unwrap()), AppConfig::default())
}

async fn json(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut b = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            b = b.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let r = app.clone().oneshot(b.body(body).unwrap()).await.unwrap();
    let s = r.status();
    let bytes = r.into_body().collect().await.unwrap().to_bytes();
    (s, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

fn pin(kind: &str, r: &str, place: &str) -> Value {
    json!({"device_id": SELF, "kind": kind, "ref": r, "title": format!("w {r}"), "place": place})
}

#[tokio::test]
async fn pins_start_empty_round_trip_and_survive_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_at(dir.path());
    assert_eq!(
        json(&app, "GET", "/api/windows/pins", None).await,
        (StatusCode::OK, json!([]))
    );

    let mut renamed = pin("chat", "t1", "device");
    renamed["label"] = json!("Notes");
    let list = json!([
        pin("port", "3000", "pinned"),
        renamed,
        pin("terminal", "bash", "pinned")
    ]);
    let (s, v) = json(&app, "PUT", "/api/windows/pins", Some(list.clone())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v, list);
    assert_eq!(json(&app, "GET", "/api/windows/pins", None).await.1, list);

    // Settings stay as they were and do not carry the pins.
    let (_, settings) = json(&app, "GET", "/api/settings", None).await;
    assert!(settings.get("pins").is_none());

    drop(app);
    let again = app_at(dir.path());
    assert_eq!(json(&again, "GET", "/api/windows/pins", None).await.1, list);
}

#[tokio::test]
async fn a_bad_list_is_refused_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_at(dir.path());
    let good = json!([pin("chat", "t1", "pinned")]);
    assert_eq!(
        json(&app, "PUT", "/api/windows/pins", Some(good.clone()))
            .await
            .0,
        StatusCode::OK
    );
    for bad in [
        json!([pin("port", "web", "pinned")]),
        json!([pin("chat", "", "pinned")]),
        json!([pin("window", "x", "pinned")]),
        json!([pin("chat", "x", "sidebar")]),
        json!({"pins": []}),
    ] {
        let (s, _) = json(&app, "PUT", "/api/windows/pins", Some(bad.clone())).await;
        assert!(s.is_client_error(), "{bad}: {s}");
    }
    assert_eq!(json(&app, "GET", "/api/windows/pins", None).await.1, good);
}

#[tokio::test]
async fn without_a_network_only_this_devices_pins_stay() {
    let dir = tempfile::tempdir().unwrap();
    let app = app_at(dir.path());
    let mut other = pin("chat", "t2", "pinned");
    other["device_id"] = json!("othernode");
    let (s, v) = json(
        &app,
        "PUT",
        "/api/windows/pins",
        Some(json!([pin("chat", "t1", "pinned"), other])),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!([pin("chat", "t1", "pinned")]));
}
