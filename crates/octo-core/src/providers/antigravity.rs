use super::{AgentEvent, CliExtra, str_of};
use crate::storage::Approval;
use serde_json::Value;

pub fn args(
    approval: Approval,
    external_session_id: Option<&str>,
    extra: CliExtra<'_>,
) -> Vec<String> {
    if approval == Approval::Confirm {
        return acp_args(extra);
    }
    // `-p` requires a value; the real prompt is sent as NDJSON on stdin.
    let settings = serde_json::json!({"toolPermission": "always-proceed"});
    let mut a: Vec<String> = [
        "-p",
        "",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--settings",
    ]
    .map(String::from)
    .to_vec();
    a.push(settings.to_string());
    if let Some(m) = extra.model {
        a.extend(["--model".into(), m.into()]);
    }
    if let Some(d) = extra.add_dir {
        a.extend(["--add-dir".into(), d.to_string_lossy().into_owned()]);
    }
    if let Some(id) = external_session_id {
        a.extend(["--conversation".into(), id.into()]);
    }
    a
}

/// `confirm`: the ACP server (`crate::acp_run` drives it). Print mode cannot ask, so tool
/// permissions are only enforced here, with `toolPermission: strict` read from Octo's own
/// settings dir. Session, model and prompt go through the protocol. Every value is part of
/// its own `--flag=value` argument, so no value can be taken for a flag or shift another.
fn acp_args(extra: CliExtra<'_>) -> Vec<String> {
    let mut a = vec!["acp".to_string()];
    if let Some(d) = extra.agy_acp {
        a.push(format!("--gemini-dir={}", d.gemini_dir.to_string_lossy()));
        a.push(format!("--app-data-dir={}", d.app_data_dir));
        a.push(format!(
            "--cli_dir_name={}",
            d.cli_dir_name.to_string_lossy()
        ));
    }
    if let Some(d) = extra.add_dir {
        a.push(format!("--add-dir={}", d.to_string_lossy()));
    }
    a
}

pub fn stdin(prompt: &str) -> String {
    let msg = serde_json::json!({"event": "user", "message": {"content": prompt}});
    format!("{msg}\n")
}

pub fn parse(v: &Value) -> Vec<AgentEvent> {
    match v["event"].as_str() {
        Some("init") => str_of(&v["conversation_id"])
            .map(|id| vec![AgentEvent::Session { id }])
            .unwrap_or_default(),
        Some("step_update") => {
            let u = &v["step_update"];
            match u["step_type"].as_str() {
                Some("agent_response") => str_of(&u["text_delta"])
                    .filter(|t| !t.is_empty())
                    .map(|text| vec![AgentEvent::TextDelta { text }])
                    .unwrap_or_default(),
                Some("user_input" | "system_message") | None => vec![],
                // Tool-like steps: report once, when finished.
                Some(other) if u["state"] == "DONE" => {
                    vec![AgentEvent::Tool {
                        name: other.into(),
                        summary: String::new(),
                    }]
                }
                Some(_) => vec![],
            }
        }
        Some("result") if v["result"]["status"] == "SUCCESS" => vec![AgentEvent::Done],
        Some("result") => {
            let message = str_of(&v["result"]["error"]).unwrap_or_else(|| "error".into());
            vec![AgentEvent::Error { message }]
        }
        _ => vec![],
    }
}
