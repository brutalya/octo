use super::{AgentEvent, CliExtra, Effort, ModelInfo, str_of};
use crate::storage::Approval;
use serde_json::Value;

pub fn args(
    approval: Approval,
    external_session_id: Option<&str>,
    new_session_id: &str,
    extra: CliExtra<'_>,
) -> Vec<String> {
    let mode = match approval {
        Approval::Auto => "auto",
        // Default mode: in -p, tool uses needing permission are denied.
        Approval::Confirm => "default",
    };
    let mut a: Vec<String> = [
        "-p",
        "--output-format",
        "stream-json",
        "--verbose",
        "--include-partial-messages",
        "--permission-mode",
        mode,
    ]
    .map(String::from)
    .to_vec();
    if let (Approval::Confirm, Some(url)) = (approval, extra.mcp_url) {
        let cfg = serde_json::json!({"mcpServers": {"octo": {"type": "http", "url": url}}});
        a.extend([
            "--permission-prompt-tool".into(),
            "mcp__octo__approve".into(),
            // variadic: must be followed by another flag
            "--mcp-config".into(),
            cfg.to_string(),
        ]);
    }
    if let Some(m) = extra.model {
        a.extend(["--model".into(), m.into()]);
    }
    if let Some(e) = extra.effort {
        a.extend(["--effort".into(), e.as_str().into()]);
    }
    if let Some(d) = extra.add_dir {
        a.extend(["--add-dir".into(), d.to_string_lossy().into_owned()]);
    }
    match external_session_id {
        Some(id) => a.extend(["--resume".into(), id.into()]),
        None => a.extend(["--session-id".into(), new_session_id.into()]),
    }
    a
}

/// The CLI cannot list its models; its aliases always point at the newest of each family.
pub fn models() -> Vec<ModelInfo> {
    [
        ("opus", "Opus"),
        ("sonnet", "Sonnet"),
        ("haiku", "Haiku"),
        ("fable", "Fable"),
    ]
    .map(|(id, name)| ModelInfo {
        id: id.into(),
        name: name.into(),
        efforts: Effort::ALL.to_vec(),
        context: None,
    })
    .to_vec()
}

pub fn parse(v: &Value) -> Vec<AgentEvent> {
    match v["type"].as_str() {
        Some("system") if v["subtype"] == "init" => str_of(&v["session_id"])
            .map(|id| vec![AgentEvent::Session { id }])
            .unwrap_or_default(),
        // Output of sub-agents (non-null parent_tool_use_id) is not part of the reply.
        Some("stream_event")
            if v["event"]["delta"]["type"] == "text_delta" && v["parent_tool_use_id"].is_null() =>
        {
            str_of(&v["event"]["delta"]["text"])
                .map(|text| vec![AgentEvent::TextDelta { text }])
                .unwrap_or_default()
        }
        Some("assistant") => v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| AgentEvent::Tool {
                name: str_of(&b["name"]).unwrap_or_default(),
                summary: tool_summary(&b["input"]),
            })
            .collect(),
        Some("result") if v["is_error"] == true => {
            vec![AgentEvent::Error {
                message: str_of(&v["result"]).unwrap_or_else(|| "error".into()),
            }]
        }
        Some("result") => usage(v).into_iter().chain([AgentEvent::Done]).collect(),
        _ => vec![],
    }
}

/// Tokens in context at the last API call of the turn (input, cache creation and cache
/// read); the window is the largest `contextWindow` of the models used.
fn usage(v: &Value) -> Option<AgentEvent> {
    let u = &v["usage"];
    let last = u["iterations"]
        .as_array()
        .and_then(|i| i.last())
        .unwrap_or(u);
    let keys = [
        "input_tokens",
        "cache_creation_input_tokens",
        "cache_read_input_tokens",
    ];
    if keys.iter().all(|k| last[*k].is_null()) {
        return None;
    }
    let used = keys.iter().filter_map(|k| last[*k].as_u64()).sum();
    let limit = v["modelUsage"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.values())
        .filter_map(|m| m["contextWindow"].as_u64())
        .max();
    Some(AgentEvent::Usage { used, limit })
}

pub(crate) fn tool_summary(input: &Value) -> String {
    ["command", "file_path", "pattern", "url", "path", "query"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect()
}
