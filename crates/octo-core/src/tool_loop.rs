//! A turn of a direct API with actions: the model answers or calls, until it only answers.
use crate::actions::Actions;
use crate::apis::Endpoint;
use crate::providers::openrouter::{Calls, body, stream};
use crate::providers::{AgentEvent, ChatMessage, ImageData};
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// Requests of one turn at most: a model that keeps calling is stopped.
const MAX_STEPS: usize = 25;

/// Streams the turn. Always ends with `Done` or `Error` unless the receiver is gone.
pub(crate) async fn run(
    http: &reqwest::Client,
    at: &Endpoint,
    model: &str,
    history: &[ChatMessage],
    images: &[ImageData],
    actions: &Actions,
    tx: &mpsc::Sender<AgentEvent>,
) {
    let mut body = body(model, history, images);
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
        let calls = calls.finish();
        if calls.is_empty() {
            let _ = tx.send(AgentEvent::Done).await;
            return;
        }
        said |= !text.is_empty();
        let mut add = vec![json!({
            "role": "assistant",
            "content": text,
            "tool_calls": calls.iter().map(|c| json!({
                "id": c.id, "type": "function",
                "function": {"name": c.name, "arguments": sent_back(&c.arguments)},
            })).collect::<Vec<_>>(),
        })];
        for c in &calls {
            let result = actions.call(&c.name, &c.arguments, tx).await;
            add.push(json!({
                "role": "tool", "tool_call_id": c.id, "content": result.to_string(),
            }));
        }
        if let Some(m) = body["messages"].as_array_mut() {
            m.extend(add);
        }
    }
    let message = format!("stopped after {MAX_STEPS} steps without an answer");
    let _ = tx.send(AgentEvent::Error { message }).await;
}

/// Servers read the arguments of earlier calls again, and fail on broken ones.
fn sent_back(arguments: &str) -> &str {
    if serde_json::from_str::<Value>(arguments).is_ok() {
        arguments
    } else {
        "{}"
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
