#![cfg(unix)] // bash fake ACP server (tests/fixtures/fake_agy_acp.sh)
//! Antigravity in `confirm` mode: a full ACP session against the fake server, with tool
//! permission requests going through the hub's approval flow.
use octo_core::providers::{AgentEvent, ProviderKind};
use octo_core::storage::{Approval, Role, Space};
use octo_core::{Config, CoreError, Hub};
use serde_json::Value;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc::Receiver;

struct Env {
    hub: Hub,
    data: tempfile::TempDir,
    agy: tempfile::TempDir,
    cwd: tempfile::TempDir,
}

fn fake() -> PathBuf {
    PathBuf::from(format!(
        "{}/../../tests/fixtures/fake_cli.sh",
        env!("CARGO_MANIFEST_DIR")
    ))
}

fn env_with(timeout: Duration, agy_dir: Option<&str>) -> Env {
    let data = tempfile::tempdir().unwrap();
    let agy = tempfile::tempdir().unwrap();
    let cwd = tempfile::tempdir().unwrap();
    let agy_dir = match agy_dir {
        Some(sub) => data.path().join(sub),
        None => agy.path().join("antigravity-cli"),
    };
    let hub = Hub::new(
        Config {
            data_dir: data.path().to_path_buf(),
            claude_bin: fake(),
            agy_bin: fake(),
            agy_dir,
            openrouter_base: String::new(),
            approval_timeout: timeout,
            ..Config::new(None)
        },
        "test-node",
    )
    .unwrap();
    Env {
        hub,
        data,
        agy,
        cwd,
    }
}

fn env() -> Env {
    env_with(Duration::from_secs(60), None)
}

fn thread_with(e: &Env, approval: Approval, model: Option<&str>) -> String {
    e.hub
        .create_thread_in(
            ProviderKind::Antigravity,
            Space::Public,
            approval,
            model,
            Some(e.cwd.path().to_str().unwrap()),
        )
        .unwrap()
        .id
}

fn thread(e: &Env) -> String {
    thread_with(e, Approval::Confirm, None)
}

async fn next(rx: &mut Receiver<AgentEvent>) -> Option<AgentEvent> {
    tokio::time::timeout(Duration::from_secs(15), rx.recv())
        .await
        .expect("event within 15 s")
}

/// Events up to the next approval request: (before, (id, tool, summary)).
async fn until_approval(rx: &mut Receiver<AgentEvent>) -> (Vec<AgentEvent>, String, String) {
    let mut before = vec![];
    while let Some(e) = next(rx).await {
        if let AgentEvent::Approval {
            id, tool, summary, ..
        } = &e
        {
            assert_eq!(tool, "run_command");
            return (before, id.clone(), summary.clone());
        }
        assert!(
            !matches!(e, AgentEvent::Done | AgentEvent::Error { .. }),
            "{e:?} before any approval"
        );
        before.push(e);
    }
    panic!("stream ended before any approval: {before:?}");
}

async fn rest(rx: &mut Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut v = vec![];
    while let Some(e) = next(rx).await {
        v.push(e);
    }
    v
}

fn text_of(events: &[AgentEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn last(e: &Env, id: &str) -> (Role, String) {
    let m = e.hub.list_messages(id).unwrap().pop().unwrap();
    (m.role, m.content)
}

async fn run_ended(e: &Env, id: &str) {
    for _ in 0..100 {
        if !e.hub.is_running(id) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("run did not end");
}

fn fake_args(e: &Env) -> Vec<String> {
    std::fs::read_to_string(e.cwd.path().join(".fake_acp_args"))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect()
}

/// What agy does with `--cli_dir_name`: a lexical join under its app data dir.
fn lexical_join(base: &Path, rel: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(rel).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

#[tokio::test]
async fn confirm_allow_round_trip_with_a_new_session() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "please ASK", &[]).await.unwrap();
    let (before, aid, summary) = until_approval(&mut rx).await;
    assert!(
        before.iter().any(|x| *x
            == AgentEvent::Session {
                id: "fake-acp-session".into()
            }),
        "{before:?}"
    );
    assert!(
        !text_of(&before).contains("please"),
        "the echo of the prompt is not reply text: {before:?}"
    );
    assert_eq!(summary, "run_command: ls -la");
    let pending = e.hub.pending_approvals(&id);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].id, aid);
    assert!(pending[0].detail.contains("CommandLine"), "{pending:?}");

    e.hub.resolve_approval(&id, &aid, true).unwrap();
    let events = rest(&mut rx).await;
    let text = text_of(&events);
    assert!(text.contains("> Allowed: run_command: ls -la"), "{text}");
    assert!(text.contains("RESULT:ALLOWED"), "{text}");
    assert!(
        events
            .iter()
            .any(|x| matches!(x, AgentEvent::ApprovalDone { id } if *id == aid)),
        "{events:?}"
    );
    assert_eq!(events.last(), Some(&AgentEvent::Done), "{events:?}");
    let (role, saved) = last(&e, &id);
    assert_eq!(role, Role::Assistant);
    assert!(saved.contains("> Allowed: run_command: ls -la"), "{saved}");
    assert!(saved.contains("RESULT:ALLOWED"), "{saved}");
    let t = e.hub.list_threads().unwrap();
    assert_eq!(
        t[0].external_session_id.as_deref(),
        Some("fake-acp-session")
    );
    assert!(e.hub.pending_approvals(&id).is_empty());
    run_ended(&e, &id).await;
}

#[tokio::test]
async fn confirm_runs_acp_with_a_strict_octo_settings_dir() {
    let e = env();
    // the user's own agy settings: read for the model, never written
    let agy_dir = e.agy.path().join("antigravity-cli");
    std::fs::create_dir_all(&agy_dir).unwrap();
    let user = r#"{"model":"Model X","toolPermission":"always-proceed"}"#;
    std::fs::write(agy_dir.join("settings.json"), user).unwrap();

    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "hi", &[]).await.unwrap();
    let events = rest(&mut rx).await;
    assert_eq!(events.last(), Some(&AgentEvent::Done), "{events:?}");

    let args = fake_args(&e);
    assert_eq!(args[0], "acp", "{args:?}");
    assert!(!args.iter().any(|a| a.contains("dangerously")), "{args:?}");
    let i = args.iter().position(|a| a == "--cli_dir_name").unwrap();
    let rel = &args[i + 1];
    assert!(Path::new(rel).is_relative(), "{rel}");
    let dir = lexical_join(&agy_dir, rel);
    assert_eq!(dir, e.data.path().join("agy-acp"));
    let s: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap()).unwrap();
    assert_eq!(s["toolPermission"], "strict");
    assert_eq!(s["model"], "Model X");
    assert_eq!(
        std::fs::read_to_string(agy_dir.join("settings.json")).unwrap(),
        user
    );
}

#[tokio::test]
async fn confirm_deny_round_trip() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "ASK", &[]).await.unwrap();
    let (_, aid, _) = until_approval(&mut rx).await;
    e.hub.resolve_approval(&id, &aid, false).unwrap();
    let events = rest(&mut rx).await;
    let text = text_of(&events);
    assert!(text.contains("> Denied: run_command: ls -la"), "{text}");
    assert!(text.contains("RESULT:DENIED"), "{text}");
    assert!(!text.contains("RESULT:ALLOWED"), "{text}");
    assert_eq!(events.last(), Some(&AgentEvent::Done), "{events:?}");
}

#[tokio::test]
async fn each_request_is_decided_on_its_own() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "TWICE", &[]).await.unwrap();
    let (_, first, _) = until_approval(&mut rx).await;
    e.hub.resolve_approval(&id, &first, true).unwrap();
    let (between, second, _) = until_approval(&mut rx).await;
    assert_ne!(first, second);
    assert!(text_of(&between).contains("RESULT:ALLOWED"), "{between:?}");
    e.hub.resolve_approval(&id, &second, false).unwrap();
    let events = rest(&mut rx).await;
    assert!(text_of(&events).contains("RESULT:DENIED"), "{events:?}");
    assert_eq!(events.last(), Some(&AgentEvent::Done));
}

#[tokio::test]
async fn cancel_while_waiting_denies_and_ends_without_done() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "ASK", &[]).await.unwrap();
    until_approval(&mut rx).await;
    e.hub.cancel(&id);
    let events = rest(&mut rx).await;
    assert!(
        !events.iter().any(|x| matches!(x, AgentEvent::Done)),
        "{events:?}"
    );
    assert!(!text_of(&events).contains("RESULT:ALLOWED"), "{events:?}");
    assert!(e.hub.pending_approvals(&id).is_empty());
    run_ended(&e, &id).await;
}

#[tokio::test]
async fn timeout_denies_an_unanswered_request() {
    let e = env_with(Duration::from_millis(300), None);
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "ASK", &[]).await.unwrap();
    let (_, aid, _) = until_approval(&mut rx).await;
    let events = rest(&mut rx).await;
    let text = text_of(&events);
    assert!(text.contains("RESULT:DENIED"), "{text}");
    assert!(text.contains("> Denied:"), "{text}");
    assert!(
        events
            .iter()
            .any(|x| matches!(x, AgentEvent::ApprovalDone { id } if *id == aid)),
        "{events:?}"
    );
    assert!(e.hub.pending_approvals(&id).is_empty());
}

#[tokio::test]
async fn resume_loads_the_session_without_replaying_history() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "first", &[]).await.unwrap();
    rest(&mut rx).await;
    let mut rx = e.hub.send_message(&id, "second", &[]).await.unwrap();
    let events = rest(&mut rx).await;
    let text = text_of(&events);
    assert!(text.contains("on:fake-acp-session"), "{text}");
    assert!(!text.contains("REPLAYED"), "{text}");
    assert!(!text.contains("old prompt"), "{text}");
    assert_eq!(events.last(), Some(&AgentEvent::Done));
    let (_, saved) = last(&e, &id);
    assert!(!saved.contains("REPLAYED"), "{saved}");
}

#[tokio::test]
async fn a_thread_model_is_set_through_the_protocol() {
    let e = env();
    let id = thread_with(&e, Approval::Confirm, Some("m1"));
    let mut rx = e.hub.send_message(&id, "hi", &[]).await.unwrap();
    let events = rest(&mut rx).await;
    assert_eq!(events.last(), Some(&AgentEvent::Done), "{events:?}");
    let model = std::fs::read_to_string(e.cwd.path().join(".fake_acp_model")).unwrap();
    assert_eq!(model.trim(), "m1");
    assert!(!fake_args(&e).iter().any(|a| a == "--model"));
}

#[tokio::test]
async fn auto_mode_stays_on_print_mode_and_never_asks() {
    let e = env();
    let id = thread_with(&e, Approval::Auto, None);
    let mut rx = e.hub.send_message(&id, "ASK", &[]).await.unwrap();
    let events = rest(&mut rx).await;
    assert!(
        !events
            .iter()
            .any(|x| matches!(x, AgentEvent::Approval { .. })),
        "{events:?}"
    );
    assert_eq!(events.last(), Some(&AgentEvent::Done), "{events:?}");
    assert!(!e.cwd.path().join(".fake_acp_args").exists());
}

#[tokio::test]
async fn a_prompt_error_is_reported_and_saved() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "PROMPTERR", &[]).await.unwrap();
    let events = rest(&mut rx).await;
    assert!(
        matches!(events.last(), Some(AgentEvent::Error { message }) if message.contains("fake prompt failure")),
        "{events:?}"
    );
    let (role, saved) = last(&e, &id);
    assert_eq!(role, Role::Error);
    assert!(saved.contains("fake prompt failure"), "{saved}");
    run_ended(&e, &id).await;
}

#[tokio::test]
async fn a_crash_mid_turn_is_an_error_with_stderr() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "CRASH", &[]).await.unwrap();
    let events = rest(&mut rx).await;
    assert!(
        matches!(events.last(), Some(AgentEvent::Error { message }) if message.contains("fake acp crash")),
        "{events:?}"
    );
    run_ended(&e, &id).await;
}

#[tokio::test]
async fn unsupported_client_requests_get_an_error_reply() {
    let e = env();
    let id = thread(&e);
    let mut rx = e.hub.send_message(&id, "UNKNOWN", &[]).await.unwrap();
    let events = rest(&mut rx).await;
    assert!(text_of(&events).contains("UNKNOWN:ERROR"), "{events:?}");
    assert_eq!(events.last(), Some(&AgentEvent::Done));
}

#[tokio::test]
async fn fails_closed_when_the_settings_dir_cannot_be_named() {
    // agy's app data dir is the very dir Octo would use: it would edit the user's settings
    let e = env_with(Duration::from_secs(60), Some("agy-acp"));
    let id = thread(&e);
    let r = e.hub.send_message(&id, "ASK", &[]).await;
    assert!(
        matches!(&r, Err(CoreError::Invalid(m)) if m.contains("Antigravity")),
        "{:?}",
        r.err()
    );
    assert!(e.hub.list_messages(&id).unwrap().is_empty());
    assert!(!e.cwd.path().join(".fake_acp_args").exists());
    assert!(!e.hub.is_running(&id));
}
