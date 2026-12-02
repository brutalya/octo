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
        Some("result") => vec![AgentEvent::Done],
        _ => vec![],
    }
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
