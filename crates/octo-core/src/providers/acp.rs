//! Agent Client Protocol (ACP v1, newline JSON-RPC over stdio), client side: the messages
//! Octo sends to `agy acp` and the parsing of what comes back. The session driver is in
//! `crate::acp_run`.
use super::{AgentEvent, str_of};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

pub const PROTOCOL_VERSION: u64 = 1;

fn request(id: u64, method: &str, params: Value) -> String {
    let v = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    format!("{v}\n")
}

/// No file system or terminal capabilities: the agent uses its own tools.
pub fn initialize(id: u64) -> String {
    request(
        id,
        "initialize",
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {"readTextFile": false, "writeTextFile": false},
                "terminal": false
            }
        }),
    )
}

pub fn session_new(id: u64, cwd: &Path) -> String {
    request(
        id,
        "session/new",
        json!({"cwd": cwd.to_string_lossy(), "mcpServers": []}),
    )
}

/// The agent replays the history as `session/update` before it answers.
pub fn session_load(id: u64, session: &str, cwd: &Path) -> String {
    request(
        id,
        "session/load",
        json!({"sessionId": session, "cwd": cwd.to_string_lossy(), "mcpServers": []}),
    )
}

pub fn set_model(id: u64, session: &str, model: &str) -> String {
    request(
        id,
        "session/set_model",
        json!({"sessionId": session, "modelId": model}),
    )
}

pub fn prompt(id: u64, session: &str, text: &str) -> String {
    request(
        id,
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
    )
}

/// Answer to `session/request_permission`: the chosen option, or `cancelled` (= not allowed).
pub fn permission_reply(id: &Value, option: Option<&str>) -> String {
    let outcome = match option {
        Some(o) => json!({"outcome": "selected", "optionId": o}),
        None => json!({"outcome": "cancelled"}),
    };
    let v = json!({"jsonrpc": "2.0", "id": id, "result": {"outcome": outcome}});
    format!("{v}\n")
}

pub fn method_not_found(id: &Value) -> String {
    let v = json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {"code": -32601, "message": "method not supported by this client"}
    });
    format!("{v}\n")
}

/// One line from the agent.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
    /// Answer to one of Octo's requests (Octo only uses numeric ids).
    Response {
        id: u64,
        result: Result<Value, String>,
    },
    /// `session/update` notification: the `update` object.
    Update(Value),
    /// `session/request_permission`: the tool call and the options to choose from.
    Permission {
        id: Value,
        tool: String,
        title: Option<String>,
        input: Value,
        options: Value,
    },
    /// Any other request; it must be answered (with an error).
    Request {
        id: Value,
    },
    Ignored,
}

pub fn classify(line: &str) -> Incoming {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Incoming::Ignored;
    };
    let id = v.get("id").filter(|i| !i.is_null()).cloned();
    match (v["method"].as_str(), id) {
        (Some("session/request_permission"), Some(id)) => {
            let call = &v["params"]["toolCall"];
            let tool = ["name", "kind"]
                .iter()
                .find_map(|k| call[*k].as_str().filter(|s| !s.is_empty()))
                .unwrap_or("tool")
                .to_string();
            Incoming::Permission {
                id,
                tool,
                title: str_of(&call["title"]),
                input: call["rawInput"].clone(),
                options: v["params"]["options"].clone(),
            }
        }
        (Some(_), Some(id)) => Incoming::Request { id },
        (Some("session/update"), None) => Incoming::Update(v["params"]["update"].clone()),
        (Some(_), None) => Incoming::Ignored,
        (None, Some(id)) => {
            let Some(id) = id.as_u64() else {
                return Incoming::Ignored;
            };
            let result = match v.get("error") {
                Some(e) => Err(str_of(&e["message"]).unwrap_or_else(|| e.to_string())),
                None => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
            };
            Incoming::Response { id, result }
        }
        (None, None) => Incoming::Ignored,
    }
}

/// The option id for a decision. Only one-time grants: an "always" option is never chosen
/// for an allow; `None` for an allow means: answer `cancelled` (deny).
pub fn pick_option(options: &Value, allow: bool) -> Option<String> {
    let wanted: &[&str] = if allow {
        &["allow_once"]
    } else {
        &["reject_once", "reject_always"]
    };
    let list = options.as_array()?;
    wanted.iter().find_map(|kind| {
        list.iter()
            .find(|o| o["kind"] == *kind)
            .and_then(|o| str_of(&o["optionId"]))
    })
}

/// Events for one `session/update`. Thoughts, the echo of the user's prompt, plans and
/// tool progress are not shown; a new tool call is.
pub fn update_events(update: &Value) -> Vec<AgentEvent> {
    match update["sessionUpdate"].as_str() {
        Some("agent_message_chunk") if update["content"]["type"] == "text" => {
            str_of(&update["content"]["text"])
                .filter(|t| !t.is_empty())
                .map(|text| vec![AgentEvent::TextDelta { text }])
                .unwrap_or_default()
        }
        Some("tool_call") => vec![AgentEvent::Tool {
            name: str_of(&update["kind"]).unwrap_or_else(|| "tool".into()),
            summary: str_of(&update["title"]).unwrap_or_default(),
        }],
        // agy reports `used` 0 when a session starts: nothing is known yet
        Some("usage_update") => match update["used"].as_u64().filter(|u| *u > 0) {
            Some(used) => vec![AgentEvent::Usage {
                used,
                limit: update["size"].as_u64(),
            }],
            None => vec![],
        },
        _ => vec![],
    }
}

/// Lexically normalized absolute path (`.` dropped, `..` applied); `None` if relative.
fn normalize(p: &Path) -> Option<Vec<Component<'_>>> {
    if !p.is_absolute() {
        return None;
    }
    let mut out: Vec<Component<'_>> = vec![];
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.last(), Some(Component::Normal(_))) {
                    out.pop();
                }
            }
            c => out.push(c),
        }
    }
    Some(out)
}

/// The dir agy uses for `--cli_dir_name=<rel>` under `app_data_dir`: a lexical join, `..`
/// is not resolved through symlinks (agy 1.5.22). `None` for a relative base.
pub fn join_like_agy(app_data_dir: &Path, rel: &Path) -> Option<PathBuf> {
    let joined = app_data_dir.join(rel);
    Some(normalize(&joined)?.iter().map(|c| c.as_os_str()).collect())
}

/// `--cli_dir_name` value that makes agy (which joins it under its app data dir) use
/// `target`. `None` if no such relative path exists (relative input, other drive) or
/// `target` is the app data dir itself (that would be the user's own settings).
pub fn cli_dir_name(app_data_dir: &Path, target: &Path) -> Option<PathBuf> {
    let from = normalize(app_data_dir)?;
    let to = normalize(target)?;
    let common = from.iter().zip(&to).take_while(|(a, b)| a == b).count();
    // different root or drive: nothing in common to climb back to
    if common == 0 || (common == from.len() && common == to.len()) {
        return None;
    }
    let mut rel = PathBuf::new();
    for _ in common..from.len() {
        rel.push("..");
    }
    for c in &to[common..] {
        rel.push(c.as_os_str());
    }
    Some(rel)
}
