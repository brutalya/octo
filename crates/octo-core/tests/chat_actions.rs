//! A chat on a direct API calls the actions of its modules.
use axum::{Json, Router, extract::State, routing::post};
use octo_core::actions::{Decision, Mode, Tools};
use octo_core::apis::ApiInput;
use octo_core::providers::{AgentEvent, ProviderKind};
use octo_core::storage::{Approval, Space};
use octo_core::{Config, CoreError, Hub};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc::Receiver;

#[derive(Clone, Default)]
struct Model {
    /// SSE bodies, one per request.
    answers: Arc<Mutex<VecDeque<String>>>,
    seen: Arc<Mutex<Vec<Value>>>,
}

fn sse(chunks: &[Value]) -> String {
    let lines: String = chunks.iter().map(|c| format!("data: {c}\n\n")).collect();
    lines + "data: [DONE]\n\n"
}

fn text(t: &str) -> String {
    sse(&[json!({"choices": [{"delta": {"content": t}, "finish_reason": "stop"}]})])
}

/// A call whose arguments come in two pieces, as servers send them.
fn call(id: &str, name: &str, args: &str) -> String {
    let cut = args.len() / 2;
    let piece = |c: Value| json!({"choices": [{"delta": {"tool_calls": [c]}}]});
    sse(&[
        piece(json!({"index": 0, "id": id, "type": "function",
            "function": {"name": name, "arguments": &args[..cut]}})),
        piece(json!({"index": 0, "function": {"arguments": &args[cut..]}})),
        json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
    ])
}

async fn answer(State(m): State<Model>, Json(b): Json<Value>) -> String {
    m.seen.lock().unwrap().push(b);
    let next = m.answers.lock().unwrap().pop_front();
    next.unwrap_or_else(|| call("again", "products_find", "{}"))
}

struct Env {
    hub: Hub,
    model: Model,
    id: String,
    _dir: tempfile::TempDir,
}

async fn env(answers: &[String], tools: Value) -> Env {
    let model = Model::default();
    model
        .answers
        .lock()
        .unwrap()
        .extend(answers.iter().cloned());
    let app = Router::new()
        .route("/v1/chat/completions", post(answer))
        .with_state(model.clone());
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", l.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(l, app).await.unwrap() });
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::new(Config::new(Some(dir.path().to_path_buf())), "node").unwrap();
    let s = hub
        .save_api(ApiInput {
            id: None,
            name: "Home".into(),
            url,
            key: None,
            model: "qwen3".into(),
        })
        .unwrap();
    let t = hub
        .create_api_thread(Space::Private, Approval::Confirm, &s.apis[0].id, None)
        .unwrap();
    let tools: Tools = serde_json::from_value(tools).unwrap();
    hub.set_tools(&t.id, &tools).unwrap();
    Env {
        hub,
        model,
        id: t.id,
        _dir: dir,
    }
}

impl Env {
    async fn send(&self) -> Receiver<AgentEvent> {
        self.hub
            .send_message(&self.id, "we need milk", &[])
            .await
            .unwrap()
    }
    fn seen(&self, i: usize) -> Value {
        self.model.seen.lock().unwrap()[i].clone()
    }
    fn last_result(&self, i: usize) -> String {
        let m = self.seen(i)["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone();
        assert_eq!(m["role"], "tool");
        m["content"].as_str().unwrap().to_string()
    }
}

async fn rest(rx: &mut Receiver<AgentEvent>) -> Vec<AgentEvent> {
    let mut out = vec![];
    while let Some(e) = rx.recv().await {
        out.push(e);
    }
    out
}

async fn asked(rx: &mut Receiver<AgentEvent>) -> String {
    while let Some(e) = rx.recv().await {
        if let AgentEvent::Approval { id, .. } = e {
            return id;
        }
    }
    panic!("nothing was asked");
}

fn usual() -> Value {
    json!({"products": {"find": "auto", "add": "ask", "change": "ask"}})
}

fn tools(v: Value) -> Tools {
    serde_json::from_value(v).unwrap()
}

const ADD: &str = r#"{"name": "Milk", "state": "to buy"}"#;

#[tokio::test]
async fn an_auto_action_runs_and_its_result_goes_back() {
    let e = env(
        &[call("c1", "products_add", ADD), text("Added.")],
        json!({"products": {"find": "auto", "add": "auto", "change": "auto"}}),
    )
    .await;
    let evs = rest(&mut e.send().await).await;
    assert!(
        evs.iter()
            .any(|x| matches!(x, AgentEvent::Tool { name, .. } if name == "products_add"))
    );
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
    assert_eq!(evs.iter().filter(|x| **x == AgentEvent::Done).count(), 1);

    let first = e.seen(0);
    assert_eq!(first["messages"][0]["role"], "system");
    assert_eq!(first["tools"].as_array().unwrap().len(), 3);
    assert_eq!(first["tools"][1]["function"]["name"], "products_add");
    let m = e.seen(1)["messages"].clone();
    let n = m.as_array().unwrap().len();
    assert_eq!(m[n - 2]["tool_calls"][0]["id"], "c1");
    assert_eq!(m[n - 2]["tool_calls"][0]["function"]["arguments"], ADD);
    assert_eq!(m[n - 1]["tool_call_id"], "c1");
    assert!(e.last_result(1).contains("Milk"));

    let calls = e.hub.calls(&e.id).unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].action, "products_add");
    assert_eq!(calls[0].decision, Decision::Auto);
    assert_eq!(calls[0].input["name"], "Milk");
    assert_eq!(calls[0].result.as_ref().unwrap()["name"], "Milk");
    let files = e.hub.files().list(Space::Private).unwrap();
    assert!(
        files
            .iter()
            .any(|f| f.path.starts_with("Products/records/"))
    );
    assert!(e.hub.files().list(Space::Public).unwrap().is_empty());
    assert_eq!(e.hub.list_messages(&e.id).unwrap()[1].content, "Added.");
}

#[tokio::test]
async fn adding_asks_first_and_a_refusal_changes_nothing() {
    for allow in [true, false] {
        let e = env(&[call("c1", "products_add", ADD), text("ok")], usual()).await;
        let mut rx = e.send().await;
        let ask = asked(&mut rx).await;
        assert_eq!(e.hub.pending_approvals(&e.id).len(), 1);
        e.hub.resolve_approval(&e.id, &ask, allow).unwrap();
        let evs = rest(&mut rx).await;
        assert!(evs.contains(&AgentEvent::ApprovalDone { id: ask }));
        assert_eq!(evs.last(), Some(&AgentEvent::Done));
        let c = e.hub.calls(&e.id).unwrap().remove(0);
        let want = if allow {
            Decision::Allowed
        } else {
            Decision::Denied
        };
        assert_eq!(c.decision, want);
        let files = e.hub.files().list(Space::Private).unwrap();
        let added = files
            .iter()
            .any(|f| f.path.starts_with("Products/records/"));
        assert_eq!(added, allow);
        assert_eq!(e.last_result(1).contains("refused"), !allow);
    }
}

#[tokio::test]
async fn an_action_that_is_off_is_not_offered_and_not_done() {
    let e = env(
        &[call("c1", "products_add", ADD), text("ok")],
        json!({"products": {"find": "auto", "add": "off"}}),
    )
    .await;
    rest(&mut e.send().await).await;
    let tools = e.seen(0)["tools"].to_string();
    assert!(!tools.contains("products_add") && tools.contains("products_find"));
    assert!(e.last_result(1).contains("not available"));
    assert_eq!(e.hub.calls(&e.id).unwrap()[0].decision, Decision::Refused);
}

#[tokio::test]
async fn turned_off_while_it_waits_it_is_not_done() {
    let e = env(&[call("c1", "products_add", ADD), text("ok")], usual()).await;
    let mut rx = e.send().await;
    let ask = asked(&mut rx).await;
    e.hub
        .set_tools(&e.id, &tools(json!({"products": {"add": "off"}})))
        .unwrap();
    e.hub.resolve_approval(&e.id, &ask, true).unwrap();
    rest(&mut rx).await;
    assert_eq!(e.hub.calls(&e.id).unwrap()[0].decision, Decision::Refused);
}

#[tokio::test]
async fn bad_input_goes_back_to_the_model_without_asking() {
    let e = env(
        &[
            call("c1", "products_add", "{oops"),
            call("c2", "products_add", r#"{"name": 5}"#),
            text("sorry"),
        ],
        usual(),
    )
    .await;
    let evs = rest(&mut e.send().await).await;
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
    assert!(e.last_result(1).contains("JSON"));
    assert!(e.last_result(2).contains("`name`"));
}

#[tokio::test]
async fn a_model_that_never_stops_calling_is_stopped() {
    let e = env(&[], usual()).await;
    let evs = rest(&mut e.send().await).await;
    assert!(matches!(evs.last(), Some(AgentEvent::Error { message }) if message.contains("steps")));
    assert!(e.model.seen.lock().unwrap().len() <= 30);
}

#[tokio::test]
async fn stop_while_it_asks_leaves_nothing_open_and_nothing_done() {
    let e = env(&[call("c1", "products_add", ADD)], usual()).await;
    let mut rx = e.send().await;
    asked(&mut rx).await;
    e.hub.cancel(&e.id);
    rest(&mut rx).await;
    assert!(e.hub.pending_approvals(&e.id).is_empty());
    let files = e.hub.files().list(Space::Private).unwrap();
    assert!(
        !files
            .iter()
            .any(|f| f.path.starts_with("Products/records/"))
    );
}

#[tokio::test]
async fn without_tools_the_model_gets_the_chat_alone() {
    let e = env(&[text("hi")], json!({})).await;
    rest(&mut e.send().await).await;
    let b = e.seen(0);
    assert!(b.get("tools").is_none());
    assert_eq!(
        b["messages"],
        json!([{"role": "user", "content": "we need milk"}])
    );
    assert!(e.hub.files().list(Space::Private).unwrap().is_empty());
}

#[tokio::test]
async fn tools_are_kept_with_the_chat_and_checked() {
    let e = env(&[], json!({"products": {"add": "auto"}})).await;
    let t = e.hub.list_threads().unwrap().remove(0);
    assert_eq!(
        serde_json::to_value(&t.tools).unwrap(),
        json!({"products": {"add": "auto"}})
    );
    for bad in [
        json!({"weather": {}}),
        json!({"products": {"burn": "auto"}}),
    ] {
        let bad: Tools = serde_json::from_value(bad).unwrap();
        assert!(matches!(
            e.hub.set_tools(&e.id, &bad),
            Err(CoreError::Invalid(_))
        ));
    }
    // CLI agents do not get actions yet
    let c = e
        .hub
        .create_thread_in(
            ProviderKind::Claude,
            Space::Public,
            Approval::Confirm,
            None,
            None,
        )
        .unwrap();
    let on: Tools = serde_json::from_value(json!({"products": {"find": Mode::Ask}})).unwrap();
    assert!(matches!(
        e.hub.set_tools(&c.id, &on),
        Err(CoreError::Invalid(_))
    ));
}

#[tokio::test]
async fn a_change_of_one_mode_leaves_the_others() {
    let e = env(&[], usual()).await;
    let change = |v: Value| {
        let t = e.hub.set_tools(&e.id, &tools(v)).unwrap();
        serde_json::to_value(&t.tools).unwrap()
    };
    assert_eq!(
        change(json!({"products": {"add": "off"}})),
        json!({"products": {"find": "auto", "change": "ask"}})
    );
    assert_eq!(
        change(json!({"products": {"find": "off", "change": "off"}})),
        json!({})
    );
}

/// Some servers give every call the index 0.
#[tokio::test]
async fn calls_are_told_apart_by_their_ids_and_thoughts_go_back_with_them() {
    let piece = |id: &str, name: &str| {
        let args = json!({"name": name}).to_string();
        json!({"choices": [{"delta": {"reasoning_content": "hm ", "tool_calls": [{
            "index": 0, "id": id, "extra_content": {"sign": id},
            "function": {"name": "products_add", "arguments": args}}]}}]})
    };
    let two = sse(&[
        piece("a", "Milk"),
        piece("b", "Bread"),
        json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
    ]);
    let e = env(&[two, text("ok")], json!({"products": {"add": "auto"}})).await;
    rest(&mut e.send().await).await;
    let names: Vec<_> = e
        .hub
        .calls(&e.id)
        .unwrap()
        .iter()
        .map(|c| c.input["name"].clone())
        .collect();
    assert_eq!(names, ["Milk", "Bread"]);
    let m = e.seen(1)["messages"].clone();
    let asked = &m[m.as_array().unwrap().len() - 3];
    assert_eq!(asked["reasoning_content"], "hm hm ");
    assert_eq!(asked["tool_calls"][1]["extra_content"]["sign"], "b");
}

#[tokio::test]
async fn the_next_turn_knows_what_was_done_even_if_the_last_one_broke_off() {
    let broken = "data: {\"error\": {\"message\": \"overloaded\"}}\n\n".to_string();
    let e = env(
        &[call("c1", "products_add", ADD), broken, text("ok")],
        json!({"products": {"add": "auto"}}),
    )
    .await;
    let evs = rest(&mut e.send().await).await;
    assert!(matches!(evs.last(), Some(AgentEvent::Error { .. })));
    while e.hub.is_running(&e.id) {
        tokio::task::yield_now().await;
    }
    rest(&mut e.send().await).await;
    let system = |i: usize| {
        e.seen(i)["messages"][0]["content"]
            .as_str()
            .unwrap()
            .to_string()
    };
    assert!(!system(0).contains("Already done"));
    assert!(system(2).contains("Already done") && system(2).contains("Milk"));
}

#[tokio::test]
async fn the_user_is_asked_about_a_record_by_its_name() {
    let e = env(&[], usual()).await;
    e.hub
        .files()
        .write(
            Space::Private,
            "Products/records/one.json",
            br#"{"name": "Milk"}"#,
        )
        .unwrap();
    let change = r#"{"id": "one", "state": "at home"}"#;
    let gone = r#"{"id": "two", "state": "at home"}"#;
    e.model.answers.lock().unwrap().extend([
        call("c1", "products_change", gone),
        call("c2", "products_change", change),
        text("ok"),
    ]);
    let mut rx = e.send().await;
    let ask = asked(&mut rx).await;
    assert!(
        e.last_result(1).contains("no record"),
        "asked about nothing"
    );
    let p = e.hub.pending_approvals(&e.id).remove(0);
    assert!(p.summary.contains("Milk") && p.summary.contains("at home"));
    e.hub.resolve_approval(&e.id, &ask, true).unwrap();
    rest(&mut rx).await;
    let data = e
        .hub
        .files()
        .read(Space::Private, "Products/records/one.json")
        .unwrap();
    assert!(String::from_utf8(data).unwrap().contains("at home"));
}
