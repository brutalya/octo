use octo_core::providers::{AgentEvent, ProviderKind, parse_line};
use std::fs;

fn events(kind: ProviderKind, name: &str) -> Vec<AgentEvent> {
    let path = format!("{}/../../tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .flat_map(|l| parse_line(kind, l))
        .collect()
}

fn text(evs: &[AgentEvent]) -> String {
    evs.iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn claude_new() {
    let evs = events(ProviderKind::Claude, "claude_new.jsonl");
    assert!(matches!(&evs[0], AgentEvent::Session { id } if id.len() == 36));
    assert_eq!(text(&evs).trim(), "ok");
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
    assert_eq!(evs.iter().filter(|e| **e == AgentEvent::Done).count(), 1);
}

#[test]
fn claude_resume_keeps_session() {
    let a = events(ProviderKind::Claude, "claude_new.jsonl");
    let b = events(ProviderKind::Claude, "claude_resume.jsonl");
    assert_eq!(a[0], b[0]);
    assert_eq!(b.last(), Some(&AgentEvent::Done));
}

#[test]
fn claude_tool_use_and_error() {
    let l = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Bash","input":{"command":"ls -la"}}]}}"#;
    assert_eq!(
        parse_line(ProviderKind::Claude, l),
        vec![AgentEvent::Tool {
            name: "Bash".into(),
            summary: "ls -la".into()
        }]
    );
    let e = r#"{"type":"result","is_error":true,"result":"boom"}"#;
    assert_eq!(
        parse_line(ProviderKind::Claude, e),
        vec![AgentEvent::Error {
            message: "boom".into()
        }]
    );
}

#[test]
fn garbage_is_ignored() {
    assert!(parse_line(ProviderKind::Claude, "not json").is_empty());
    assert!(parse_line(ProviderKind::Antigravity, "").is_empty());
}

#[test]
fn antigravity_new() {
    let evs = events(ProviderKind::Antigravity, "antigravity_new.jsonl");
    assert!(matches!(&evs[0], AgentEvent::Session { id } if id.len() == 36));
    assert_eq!(text(&evs).trim(), "ok");
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
}

#[test]
fn antigravity_resume() {
    let evs = events(ProviderKind::Antigravity, "antigravity_resume.jsonl");
    assert!(matches!(&evs[0], AgentEvent::Session { .. }));
    assert!(!text(&evs).trim().is_empty());
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
}

#[test]
fn antigravity_error_result() {
    let l = r#"{"event":"result","result":{"status":"ERROR","error":"bad"}}"#;
    assert_eq!(
        parse_line(ProviderKind::Antigravity, l),
        vec![AgentEvent::Error {
            message: "bad".into()
        }]
    );
}

#[test]
fn claude_subagent_text_deltas_are_ignored() {
    let main = r#"{"type":"stream_event","parent_tool_use_id":null,"event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"main"}}}"#;
    let absent = r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":" ok"}}}"#;
    let sub = r#"{"type":"stream_event","parent_tool_use_id":"toolu_synthetic","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"SUBAGENT"}}}"#;
    let evs: Vec<AgentEvent> = [main, sub, absent]
        .iter()
        .flat_map(|l| parse_line(ProviderKind::Claude, l))
        .collect();
    assert_eq!(text(&evs), "main ok");
}

fn usage(evs: &[AgentEvent]) -> Vec<(u64, Option<u64>)> {
    evs.iter()
        .filter_map(|e| match e {
            AgentEvent::Usage { used, limit } => Some((*used, *limit)),
            _ => None,
        })
        .collect()
}

#[test]
fn claude_result_reports_context_use_before_done() {
    // used = input + cache creation + cache read of the last API call; limit = contextWindow
    let evs = events(ProviderKind::Claude, "claude_new.jsonl");
    assert_eq!(usage(&evs), vec![(2 + 8844 + 9279, Some(1_000_000))]);
    let n = evs.len();
    assert!(matches!(evs[n - 2], AgentEvent::Usage { .. }));
    assert_eq!(evs[n - 1], AgentEvent::Done);
}

#[test]
fn claude_usage_counts_only_the_last_iteration() {
    let l = r#"{"type":"result","is_error":false,"usage":{"input_tokens":30,"cache_creation_input_tokens":300,"cache_read_input_tokens":3000,"iterations":[{"input_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":1000},{"input_tokens":20,"cache_creation_input_tokens":200,"cache_read_input_tokens":2000}]},"modelUsage":{"claude-haiku":{"contextWindow":200000},"claude-opus":{"contextWindow":1000000}}}"#;
    let evs = parse_line(ProviderKind::Claude, l);
    assert_eq!(usage(&evs), vec![(2220, Some(1_000_000))]);
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
}

#[test]
fn claude_usage_without_iterations_or_window() {
    let l = r#"{"type":"result","is_error":false,"usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3}}"#;
    assert_eq!(usage(&parse_line(ProviderKind::Claude, l)), vec![(6, None)]);
    let bare = r#"{"type":"result","is_error":false}"#;
    assert_eq!(
        parse_line(ProviderKind::Claude, bare),
        vec![AgentEvent::Done]
    );
}

#[test]
fn antigravity_reports_the_last_step_not_the_summed_result() {
    // the result's usage is summed over all steps of the turn; the context is the last step
    let evs = events(ProviderKind::Antigravity, "antigravity_resume.jsonl");
    assert_eq!(usage(&evs).last(), Some(&(2320 + 15010, None)));
    assert_eq!(evs.last(), Some(&AgentEvent::Done));
    let result = r#"{"event":"result","result":{"status":"SUCCESS","usage":{"input_tokens":9,"cache_read_tokens":9}}}"#;
    assert_eq!(
        parse_line(ProviderKind::Antigravity, result),
        vec![AgentEvent::Done]
    );
}
