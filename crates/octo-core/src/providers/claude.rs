use super::{AgentEvent, CliExtra, Effort, ModelInfo, str_of};
use crate::storage::Approval;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use ts_rs::TS;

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

/// One row of the `/context` category table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ContextCategory {
    pub name: String,
    #[ts(type = "number")]
    pub tokens: u64,
    /// Share of the model's window, as the CLI prints it (0.4 = 0.4%).
    pub percent: f64,
}

/// What Claude Code's `/context` reports for a session; empty when it is not known.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct ContextBreakdown {
    pub model: Option<String>,
    pub categories: Vec<ContextCategory>,
}

/// Args for asking an existing session for `/context` (sent on stdin). With
/// `--no-session-persistence` nothing is appended to the transcript.
pub fn context_args(session: &str, model: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = [
        "-p",
        "--resume",
        session,
        "--no-session-persistence",
        "--output-format",
        "stream-json",
        "--verbose",
    ]
    .map(String::from)
    .to_vec();
    if let Some(m) = model {
        a.extend(["--model".into(), m.into()]);
    }
    a
}

/// Token counts as the CLI prints them: `682`, `3.8k`, `1m`, `1.2M`, `~70`.
pub fn parse_tokens(s: &str) -> Option<u64> {
    let s = s.trim().trim_start_matches('~').trim();
    let (num, mult) = match s.chars().last()? {
        'k' | 'K' => (&s[..s.len() - 1], 1_000.0),
        'm' | 'M' => (&s[..s.len() - 1], 1_000_000.0),
        _ => (s, 1.0),
    };
    let v: f64 = num.trim().parse().ok()?;
    (v.is_finite() && v >= 0.0).then(|| (v * mult).round() as u64)
}

/// The category table of a `/context` reply (markdown). Deferred tools are listed by the
/// CLI but not loaded into the context, so they are left out. `None` without the table.
pub fn parse_context(md: &str) -> Option<ContextBreakdown> {
    let model = md.lines().find_map(|l| {
        let rest = l.trim().strip_prefix("**Model:**")?;
        Some(rest.trim().to_string()).filter(|m| !m.is_empty())
    });
    let mut lines = md
        .lines()
        .skip_while(|l| !l.trim().starts_with("### Estimated usage by category"));
    lines.next()?;
    let mut categories = vec![];
    let mut in_table = false;
    for l in lines {
        let l = l.trim();
        if !l.starts_with('|') {
            if in_table {
                break;
            }
            continue;
        }
        in_table = true;
        let cells: Vec<&str> = l.trim_matches('|').split('|').map(str::trim).collect();
        let [name, tokens, pct] = cells[..] else {
            continue;
        };
        let Some(tokens) = parse_tokens(tokens) else {
            // header and separator rows
            continue;
        };
        if name.contains("(deferred)") {
            continue;
        }
        let Ok(percent) = pct.trim_end_matches('%').trim().parse::<f64>() else {
            continue;
        };
        categories.push(ContextCategory {
            name: name.to_string(),
            tokens,
            percent,
        });
    }
    (!categories.is_empty()).then_some(ContextBreakdown { model, categories })
}
