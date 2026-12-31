//! A turn of a direct API with actions: the model answers or calls, until it only answers.
use crate::actions::Actions;
use crate::apis::Endpoint;
use crate::providers::AgentEvent;
use crate::providers::openrouter::{Calls, ToolCall, stream};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Requests of one turn at most: a model that keeps calling is stopped.
const MAX_STEPS: usize = 25;

/// Streams the turn that `body` begins; results of actions may take `budget` characters. Always ends with `Done` or `Error` unless the receiver is gone.
pub(crate) async fn run(
    http: &reqwest::Client,
    at: &Endpoint,
    mut body: Value,
    actions: &Actions,
    budget: usize,
    tx: &mpsc::Sender<AgentEvent>,
) {
    let tools = actions.offered();
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    let system = json!({"role": "system", "content": actions.instructions()});
    if let Some(m) = body["messages"].as_array_mut() {
        m.insert(0, system);
    }
    let mut said = false;
    for _ in 0..MAX_STEPS {
        let mut calls = Calls::default();
        let (step_tx, step_rx) = mpsc::channel(64);
        let step = async {
            stream(http, at, &body, &mut calls, &step_tx).await;
            drop(step_tx);
        };
        let ((), text) = tokio::join!(step, relay(step_rx, said, tx));
        let Some(text) = text else {
            return;
        };
        let reasoning = std::mem::take(&mut calls.reasoning);
        let calls = calls.finish();
        if calls.is_empty() {
            let _ = tx.send(AgentEvent::Done).await;
            return;
        }
        said |= !text.is_empty();
        let made: Vec<_> = calls.iter().map(sent_back).collect();
        let mut message = json!({"role": "assistant", "content": text, "tool_calls": made});
        if !reasoning.is_empty() {
            message["reasoning_content"] = reasoning.into();
        }
        let mut add = vec![message];
        for c in &calls {
            let result = actions.call(&c.name, &c.arguments, tx).await;
            add.push(json!({
                "role": "tool", "tool_call_id": c.id, "content": result.to_string(),
            }));
        }
        if let Some(m) = body["messages"].as_array_mut() {
            m.extend(add);
            shorten(m, budget);
        }
    }
    let message = format!("stopped after {MAX_STEPS} steps without an answer");
    let _ = tx.send(AgentEvent::Error { message }).await;
}

/// A call as the server gets it back. Servers read its arguments again, and fail on broken ones.
fn sent_back(c: &ToolCall) -> Value {
    let valid = serde_json::from_str::<Value>(&c.arguments).is_ok();
    let arguments = if valid { &c.arguments } else { "{}" };
    let mut call = c.extra.clone();
    call.insert("id".into(), json!(c.id));
    call.insert("type".into(), json!("function"));
    call.insert(
        "function".into(),
        json!({"name": c.name, "arguments": arguments}),
    );
    Value::Object(call)
}

/// Drops the oldest results while all of them are longer than `budget`; the last one stays.
fn shorten(messages: &mut [Value], budget: usize) {
    const DROPPED: &str = r#"{"dropped": "too long ago, call again if needed"}"#;
    let len = |m: &Value| m["content"].as_str().map_or(0, str::len);
    let mut results: Vec<_> = messages
        .iter_mut()
        .filter(|m| m["role"] == "tool")
        .collect();
    let mut total: usize = results.iter().map(|m| len(m)).sum();
    let older = results.len().saturating_sub(1);
    for m in results.iter_mut().take(older) {
        if total <= budget {
            return;
        }
        if len(m) > DROPPED.len() {
            total -= len(m) - DROPPED.len();
            m["content"] = DROPPED.into();
        }
    }
}

/// Passes on one step but its `Done`, and returns its text; `None` if the turn is over. `gap`:
/// text came before, so this one begins a new paragraph.
async fn relay(
    mut step: mpsc::Receiver<AgentEvent>,
    mut gap: bool,
    tx: &mpsc::Sender<AgentEvent>,
) -> Option<String> {
    let mut said = String::new();
    while let Some(mut e) = step.recv().await {
        let failed = matches!(e, AgentEvent::Error { .. });
        match &mut e {
            AgentEvent::Done => return Some(said),
            AgentEvent::TextDelta { text } => {
                said.push_str(text);
                if std::mem::take(&mut gap) {
                    text.insert_str(0, "\n\n");
                }
            }
            _ => {}
        }
        if tx.send(e).await.is_err() || failed {
            return None;
        }
    }
    None
}
