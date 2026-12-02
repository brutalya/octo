use super::{AgentEvent, CliExtra, Effort, ModelInfo, str_of};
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
    if let Some(m) = model_id(extra.model, extra.effort) {
        a.extend(["--model".into(), m]);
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

/// agy has no effort flag: the effort is part of the model id (`<model>-<effort>`). The
/// CLI's default model takes no effort.
pub fn model_id(model: Option<&str>, effort: Option<Effort>) -> Option<String> {
    let m = model?;
    Some(match effort {
        Some(e) => format!("{m}-{}", e.as_str()),
        None => m.to_string(),
    })
}

/// Parses `agy models` (`<id>\t<name>` per line). Ids ending in `-<effort>` are one model
/// with those efforts. Lines that are not a model are skipped.
pub fn parse_models(out: &str) -> Vec<ModelInfo> {
    let mut models: Vec<ModelInfo> = Vec::new();
    for line in out.lines() {
        let Some((id, name)) = line.trim().split_once('\t') else {
            continue;
        };
        let (id, name) = (id.trim(), name.trim());
        if id.is_empty() || id.starts_with('-') || id.chars().any(char::is_whitespace) {
            continue;
        }
        let split = Effort::ALL.into_iter().find_map(|e| {
            id.strip_suffix(e.as_str())
                .and_then(|b| b.strip_suffix('-'))
                .filter(|b| !b.is_empty())
                .map(|b| (b, e))
        });
        let (base, effort) = match split {
            Some((b, e)) => (b, Some(e)),
            None => (id, None),
        };
        let name = match name.rsplit_once(" (") {
            Some((n, _)) if effort.is_some() => n,
            _ => name,
        };
        let i = match models.iter().position(|m| m.id == base) {
            Some(i) => i,
            None => {
                models.push(ModelInfo {
                    id: base.into(),
                    name: name.into(),
                    efforts: vec![],
                    context: None,
                });
                models.len() - 1
            }
        };
        if let Some(e) = effort {
            let efforts = &mut models[i].efforts;
            if !efforts.contains(&e) {
                efforts.push(e);
                efforts.sort_by_key(|x| Effort::ALL.iter().position(|y| y == x));
            }
        }
    }
    models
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
            let mut out = step_events(u);
            out.extend(step_usage(&u["usage"]));
            out
        }
        Some("result") if v["result"]["status"] == "SUCCESS" => vec![AgentEvent::Done],
        Some("result") => {
            let message = str_of(&v["result"]["error"]).unwrap_or_else(|| "error".into());
            vec![AgentEvent::Error { message }]
        }
        _ => vec![],
    }
}

/// Context of one model call. The result's usage is summed over all steps, so only the
/// steps tell how full the context is.
fn step_usage(u: &Value) -> Option<AgentEvent> {
    let input = u["input_tokens"].as_u64()?;
    let used = input + u["cache_read_tokens"].as_u64().unwrap_or(0);
    Some(AgentEvent::Usage { used, limit: None })
}

fn step_events(u: &Value) -> Vec<AgentEvent> {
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
