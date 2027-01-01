//! Direct connections to OpenAI-compatible APIs: settings, policy and chats against a fake
//! server (axum on a random port).
use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use octo_core::apis::ApiInput;
use octo_core::policy::PolicyError;
use octo_core::providers::{AgentEvent, ProviderKind};
use octo_core::storage::{Approval, Space};
use octo_core::{Config, CoreError, Hub};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<(Option<String>, Value)>>>;

fn auth(h: &HeaderMap) -> Option<String> {
    h.get("authorization")
        .and_then(|x| x.to_str().ok())
        .map(String::from)
}

async fn chat(State(seen): State<Seen>, h: HeaderMap, body: Bytes) -> Response {
    let v = serde_json::from_slice(&body).unwrap();
    seen.lock().unwrap().push((auth(&h), v));
    concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n",
        "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":1}}\n\n",
        "data: [DONE]\n\n"
    )
    .into_response()
}

async fn serve(app: Router) -> String {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    format!("http://{addr}")
}

async fn fake_api() -> (String, Seen) {
    let seen = Seen::default();
    let app = Router::new()
        .route(
            "/v1/models",
            get(|h: HeaderMap| async move {
                if auth(&h).as_deref() == Some("Bearer wrong") {
                    let e = json!({"error": {"message": "bad key"}}).to_string();
                    return (StatusCode::UNAUTHORIZED, e).into_response();
                }
                json!({"data": [{"id": "qwen3", "context_length": 4096}, {"id": "llama"}]})
                    .to_string()
                    .into_response()
            }),
        )
        .route("/v1/chat/completions", post(chat))
        .with_state(seen.clone());
    (serve(app).await + "/v1", seen)
}

fn hub() -> (Hub, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let cfg = Config::new(Some(dir.path().to_path_buf()));
    (Hub::new(cfg, "test-node").unwrap(), dir)
}

fn input(url: &str, key: Option<&str>) -> ApiInput {
    ApiInput {
        id: None,
        name: "Home model".into(),
        url: url.into(),
        key: key.map(String::from),
        model: "qwen3".into(),
    }
}

/// Saves a connection and returns its id.
fn add(hub: &Hub, url: &str, key: Option<&str>) -> String {
    let v = hub.save_api(input(url, key)).unwrap();
    v.apis.last().unwrap().id.clone()
}

async fn say(hub: &Hub, id: &str, text: &str) -> Vec<AgentEvent> {
    let mut rx = hub.send_message(id, text, &[]).await.unwrap();
    let mut out = vec![];
    while let Some(e) = rx.recv().await {
        out.push(e);
    }
    out
}

fn start(hub: &Hub, space: Space, api: &str) -> Result<octo_core::storage::Thread, CoreError> {
    hub.create_api_thread(space, Approval::Confirm, api, None)
}

fn refused(r: Result<impl Sized, CoreError>) -> bool {
    matches!(r, Err(CoreError::Policy(PolicyError::PrivateNonLocal)))
}

#[tokio::test]
async fn a_private_chat_runs_on_a_local_api_with_its_model() {
    let (url, seen) = fake_api().await;
    let (hub, _d) = hub();
    let api = add(&hub, &url, None);
    let t = start(&hub, Space::Private, &api).unwrap();
    assert_eq!(t.provider, ProviderKind::Api);
    assert_eq!(t.connection.as_deref(), Some(api.as_str()));
    assert_eq!(t.model.as_deref(), Some("qwen3"), "the connection's model");
    let evs = say(&hub, &t.id, "hello").await;
    assert_eq!(evs[0], AgentEvent::TextDelta { text: "Hi".into() });
    assert!(evs.contains(&AgentEvent::Usage {
        used: 8,
        limit: Some(4096)
    }));
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
    let (key, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(key, None, "no key, no header");
    assert_eq!(body["model"], "qwen3");
    // nothing but what the user wrote
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": "hello"}])
    );
    // the connection is stored with the chat
    let stored = hub.list_threads().unwrap();
    assert_eq!(stored[0].connection.as_deref(), Some(api.as_str()));
}

#[tokio::test]
async fn the_key_is_sent_and_never_shown() {
    let (url, seen) = fake_api().await;
    let (hub, dir) = hub();
    let api = add(&hub, &url, Some("sk-secret-key-ABCD1234"));
    let t = start(&hub, Space::Public, &api).unwrap();
    say(&hub, &t.id, "hello").await;
    assert_eq!(
        seen.lock().unwrap()[0].0.as_deref(),
        Some("Bearer sk-secret-key-ABCD1234")
    );
    let view = serde_json::to_string(&hub.settings()).unwrap();
    assert!(!view.contains("secret"), "{view}");
    assert!(view.contains("sk-...1234"), "{view}");
    // it survives a restart
    drop(hub);
    let cfg = Config::new(Some(dir.path().to_path_buf()));
    let again = Hub::new(cfg, "test-node").unwrap();
    assert_eq!(again.settings().apis.len(), 1);
}

#[tokio::test]
async fn a_remote_api_is_for_public_chats_only() {
    let (hub, _d) = hub();
    let api = add(&hub, "https://api.example.com/v1", Some("k"));
    assert!(!hub.settings().apis[0].is_local);
    assert!(refused(start(&hub, Space::Private, &api)));
    assert!(start(&hub, Space::Public, &api).is_ok());
}

#[tokio::test]
async fn a_private_chat_stops_when_its_api_moves_away() {
    let (url, seen) = fake_api().await;
    let (hub, _d) = hub();
    let api = add(&hub, &url, None);
    let t = start(&hub, Space::Private, &api).unwrap();
    hub.save_api(ApiInput {
        id: Some(api),
        ..input("https://api.example.com/v1", None)
    })
    .unwrap();
    assert!(refused(hub.send_message(&t.id, "secret", &[]).await));
    assert!(seen.lock().unwrap().is_empty());
    assert!(hub.list_messages(&t.id).unwrap().is_empty());
}

/// A local server that answers with a redirect must not carry a Private chat elsewhere.
#[tokio::test]
async fn a_local_api_cannot_redirect_a_chat() {
    let (target, seen) = fake_api().await;
    let to = format!("{target}/chat/completions");
    let app = Router::new().route(
        "/v1/chat/completions",
        post(move || async move { (StatusCode::TEMPORARY_REDIRECT, [("location", to)], "") }),
    );
    let url = serve(app).await + "/v1";
    let (hub, _d) = hub();
    let api = add(&hub, &url, None);
    let t = start(&hub, Space::Private, &api).unwrap();
    let evs = say(&hub, &t.id, "secret").await;
    assert!(
        matches!(evs.last(), Some(AgentEvent::Error { .. })),
        "{evs:?}"
    );
    assert!(seen.lock().unwrap().is_empty(), "the redirect was followed");
}

#[tokio::test]
async fn the_same_holds_for_ollama() {
    let (target, seen) = fake_api().await;
    let to = format!("{target}/chat/completions");
    let app = Router::new().route(
        "/api/chat",
        post(move || async move { (StatusCode::TEMPORARY_REDIRECT, [("location", to)], "") }),
    );
    let url = serve(app).await;
    let (hub, _d) = hub();
    hub.update_settings(octo_core::settings::SettingsPatch {
        ollama_url: Some(url),
        ..Default::default()
    })
    .unwrap();
    let t = hub
        .create_thread_in(
            ProviderKind::Ollama,
            Space::Private,
            Approval::Confirm,
            Some("m"),
            None,
        )
        .unwrap();
    let evs = say(&hub, &t.id, "secret").await;
    assert!(
        matches!(evs.last(), Some(AgentEvent::Error { .. })),
        "{evs:?}"
    );
    assert!(seen.lock().unwrap().is_empty(), "the redirect was followed");
}

#[tokio::test]
async fn editing_keeps_the_key_only_for_the_same_address() {
    let (hub, _d) = hub();
    let id = add(
        &hub,
        "http://127.0.0.1:1/v1",
        Some("sk-secret-key-ABCD1234"),
    );
    let edit = |url: &str, key: Option<&str>| {
        let v = hub
            .save_api(ApiInput {
                id: Some(id.clone()),
                ..input(url, key)
            })
            .unwrap();
        assert_eq!(v.apis.len(), 1);
        v.apis[0].key.clone()
    };
    assert_eq!(
        edit("http://127.0.0.1:1/v1/", None).as_deref(),
        Some("sk-...1234")
    );
    assert_eq!(
        edit("http://127.0.0.1:2/v1", None),
        None,
        "another server never gets the old key"
    );
    edit("http://127.0.0.1:2/v1", Some("sk-secret-key-ABCD1234"));
    assert_eq!(edit("http://127.0.0.1:2/v1", Some("")), None, "cleared");
}

#[tokio::test]
async fn a_removed_api_leaves_its_chats_readable() {
    let (url, _) = fake_api().await;
    let (hub, _d) = hub();
    let api = add(&hub, &url, None);
    let t = start(&hub, Space::Public, &api).unwrap();
    say(&hub, &t.id, "hello").await;
    assert!(hub.remove_api(&api).unwrap().apis.is_empty());
    assert!(matches!(hub.remove_api(&api), Err(CoreError::NotFound)));
    assert_eq!(hub.list_messages(&t.id).unwrap().len(), 2);
    let e = hub.send_message(&t.id, "more", &[]).await.unwrap_err();
    assert_eq!(e.to_string(), "this chat's API is no longer in Settings");
}

#[tokio::test]
async fn bad_input_changes_nothing() {
    let (hub, _d) = hub();
    for bad in [
        ApiInput {
            name: " ".into(),
            ..input("http://127.0.0.1:1", None)
        },
        ApiInput {
            model: "".into(),
            ..input("http://127.0.0.1:1", None)
        },
        input("ftp://127.0.0.1", None),
        input("http://user:pw@127.0.0.1", None),
        input("http://127.0.0.1:1", Some("line\nbreak")),
    ] {
        assert!(matches!(hub.save_api(bad), Err(CoreError::Invalid(_))));
    }
    let gone = ApiInput {
        id: Some("nope".into()),
        ..input("http://127.0.0.1:1", None)
    };
    assert!(matches!(hub.save_api(gone), Err(CoreError::NotFound)));
    assert!(hub.settings().apis.is_empty());
    assert!(matches!(
        start(&hub, Space::Public, "nope"),
        Err(CoreError::Invalid(_))
    ));
    // without a connection there is nothing to talk to
    let r = hub.create_thread_in(
        ProviderKind::Api,
        Space::Private,
        Approval::Confirm,
        Some("m"),
        None,
    );
    assert!(matches!(r, Err(CoreError::Invalid(_))));
}

#[tokio::test]
async fn checking_lists_the_models_without_saving() {
    let (url, _) = fake_api().await;
    let (hub, _d) = hub();
    let ids =
        |m: Vec<octo_core::providers::ModelInfo>| m.into_iter().map(|m| m.id).collect::<Vec<_>>();
    let found = hub.check_api(input(&url, None)).await.unwrap();
    assert_eq!(ids(found), ["qwen3", "llama"]);
    assert!(hub.settings().apis.is_empty());
    let e = hub.check_api(input(&url, Some("wrong"))).await.unwrap_err();
    assert_eq!(e.to_string(), "bad key");
    // an edit is checked with the stored key when none is typed
    let id = add(&hub, &url, Some("wrong"));
    let stored = ApiInput {
        id: Some(id.clone()),
        ..input(&url, None)
    };
    assert!(hub.check_api(stored).await.is_err());
    hub.save_api(ApiInput {
        id: Some(id.clone()),
        ..input(&url, Some(""))
    })
    .unwrap();
    assert_eq!(ids(hub.api_models(&id).await.unwrap()), ["qwen3", "llama"]);
}

#[tokio::test]
async fn every_connection_is_an_assistant() {
    let (hub, _d) = hub();
    let a = add(&hub, "http://127.0.0.1:1/v1", None);
    let b = add(&hub, "https://api.example.com/v1", None);
    let list: Vec<_> = hub
        .providers()
        .await
        .into_iter()
        .filter(|p| p.kind == ProviderKind::Api)
        .collect();
    assert_eq!(list.len(), 2);
    let ids: Vec<_> = list
        .iter()
        .map(|p| p.connection.as_ref().unwrap().id.clone())
        .collect();
    assert_eq!(ids, [a, b]);
    assert!(list[0].is_local && !list[1].is_local);
    assert!(list.iter().all(|p| p.installed));
}

/// A server whose `/models` answers `body` (`None`: never) and counts how often it is asked.
async fn with_models(body: Option<&'static str>) -> (String, Seen, Arc<Mutex<usize>>) {
    let (seen, asked) = (Seen::default(), Arc::new(Mutex::new(0)));
    let count = asked.clone();
    let app = Router::new()
        .route(
            "/v1/models",
            get(move || async move {
                *count.lock().unwrap() += 1;
                match body {
                    Some(b) => b,
                    None => std::future::pending().await,
                }
            }),
        )
        .route("/v1/chat/completions", post(chat))
        .with_state(seen.clone());
    (serve(app).await + "/v1", seen, asked)
}

async fn idle(hub: &Hub, id: &str) {
    for _ in 0..300 {
        if !hub.is_running(id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("run did not finish");
}

#[tokio::test]
async fn an_unknown_window_is_asked_for_once_and_never_holds_a_reply() {
    for body in [Some(r#"{"data": [{"id": "qwen3"}]}"#), None] {
        let (url, _, asked) = with_models(body).await;
        let (hub, _d) = hub();
        let api = add(&hub, &url, None);
        let t = start(&hub, Space::Private, &api).unwrap();
        let at = std::time::Instant::now();
        for _ in 0..2 {
            let evs = say(&hub, &t.id, "hello").await;
            assert!(evs.contains(&AgentEvent::Usage {
                used: 8,
                limit: None
            }));
            assert_eq!(evs.last(), Some(&AgentEvent::Done));
            idle(&hub, &t.id).await;
        }
        assert!(at.elapsed() < std::time::Duration::from_secs(6), "{body:?}");
        assert_eq!(*asked.lock().unwrap(), 1, "{body:?}");
    }
}

#[tokio::test]
async fn an_answer_without_a_model_list_is_no_success() {
    for body in ["<html></html>", "{}", r#"{"error": "no such page"}"#] {
        let (url, _, _) = with_models(Some(body)).await;
        let (hub, _d) = hub();
        let e = hub.check_api(input(&url, None)).await.unwrap_err();
        assert_eq!(
            e.to_string(),
            "Home model sent no list of models; is the address complete (often it ends in /v1)?"
        );
    }
}

#[tokio::test]
async fn an_address_with_a_query_or_fragment_is_refused() {
    let (hub, _d) = hub();
    for url in [
        "https://a.example.com/v1?key=x",
        "https://a.example.com/v1#x",
    ] {
        assert!(matches!(
            hub.save_api(input(url, None)),
            Err(CoreError::Invalid(_))
        ));
    }
}

/// Strict chat templates refuse two user messages in a row or a history that starts with the
/// assistant.
#[tokio::test]
async fn roles_alternate_after_a_failed_turn_and_after_trimming() {
    let (url, seen) = fake_api().await;
    let (hub, _d) = hub();
    let api = add(&hub, "http://127.0.0.1:1/v1", None);
    let t = start(&hub, Space::Private, &api).unwrap();
    say(&hub, &t.id, "one").await;
    idle(&hub, &t.id).await;
    hub.save_api(ApiInput {
        id: Some(api),
        ..input(&url, None)
    })
    .unwrap();
    say(&hub, &t.id, "two").await;
    idle(&hub, &t.id).await;
    let messages = |n: usize| seen.lock().unwrap()[n].1["messages"].clone();
    assert_eq!(
        messages(0),
        json!([{"role": "user", "content": "one\n\ntwo"}])
    );
    hub.update_settings(octo_core::settings::SettingsPatch {
        history_char_budget: Some(8),
        ..Default::default()
    })
    .unwrap();
    say(&hub, &t.id, "three").await;
    assert_eq!(messages(1), json!([{"role": "user", "content": "three"}]));
}
