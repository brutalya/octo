use octo_core::providers::AgentEvent;
use octo_core::providers::acp::{self, Incoming};
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};

fn line(l: &str) -> Value {
    assert!(l.ends_with('\n'), "one line per message: {l:?}");
    assert!(!l.trim_end().contains('\n'), "no raw newline inside: {l:?}");
    serde_json::from_str(l).unwrap()
}

/// What agy does with `--cli_dir_name`: a lexical join under its app data dir.
fn lexical_join(base: &Path, rel: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in base.join(rel).components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(unix)]
#[test]
fn cli_dir_name_is_relative_to_the_app_data_dir() {
    let base = Path::new("/home/u/.gemini/antigravity-cli");
    let target = Path::new("/home/u/.local/share/octo/agy-acp");
    let rel = acp::cli_dir_name(base, target).unwrap();
    assert_eq!(rel, PathBuf::from("../../.local/share/octo/agy-acp"));
    assert_eq!(lexical_join(base, &rel), target);

    let inside = acp::cli_dir_name(Path::new("/a/b"), Path::new("/a/b/c")).unwrap();
    assert_eq!(inside, PathBuf::from("c"));
    let far = acp::cli_dir_name(Path::new("/a/b/c"), Path::new("/x")).unwrap();
    assert_eq!(far, PathBuf::from("../../../x"));
    // `..` in the inputs is resolved first
    let dotted = acp::cli_dir_name(Path::new("/a/x/../b"), Path::new("/a/c/./d")).unwrap();
    assert_eq!(dotted, PathBuf::from("../c/d"));
}

#[cfg(unix)]
#[test]
fn join_like_agy_is_lexical() {
    let j = |b: &str, r: &str| acp::join_like_agy(Path::new(b), Path::new(r));
    assert_eq!(j("/a/b", "../../x/./y"), Some(PathBuf::from("/x/y")));
    assert_eq!(j("/a/lnk/c", "../d"), Some(PathBuf::from("/a/lnk/d")));
    assert_eq!(j("/a", "../../x"), Some(PathBuf::from("/x")));
    assert_eq!(j("a", "x"), None);
}

#[cfg(unix)]
#[test]
fn cli_dir_name_refuses_what_agy_cannot_join() {
    // the app data dir itself would be the user's own settings
    assert_eq!(
        acp::cli_dir_name(Path::new("/a/b"), Path::new("/a/b")),
        None
    );
    assert_eq!(
        acp::cli_dir_name(Path::new("/a/b"), Path::new("/a/b/.")),
        None
    );
    // relative inputs cannot be anchored
    assert_eq!(acp::cli_dir_name(Path::new("a/b"), Path::new("/x")), None);
    assert_eq!(acp::cli_dir_name(Path::new("/a/b"), Path::new("x")), None);
}

#[test]
fn client_requests_are_single_json_lines() {
    let v = line(&acp::initialize(1));
    assert_eq!(v["jsonrpc"], "2.0");
    assert_eq!(v["id"], 1);
    assert_eq!(v["method"], "initialize");
    assert_eq!(v["params"]["protocolVersion"], 1);
    assert_eq!(v["params"]["clientCapabilities"]["terminal"], false);
    assert_eq!(
        v["params"]["clientCapabilities"]["fs"],
        json!({"readTextFile": false, "writeTextFile": false})
    );

    let v = line(&acp::session_new(2, Path::new("/w")));
    assert_eq!(v["method"], "session/new");
    assert_eq!(v["params"], json!({"cwd": "/w", "mcpServers": []}));

    let v = line(&acp::session_load(2, "s1", Path::new("/w")));
    assert_eq!(v["method"], "session/load");
    assert_eq!(
        v["params"],
        json!({"sessionId": "s1", "cwd": "/w", "mcpServers": []})
    );

    let v = line(&acp::set_model(3, "s1", "m1"));
    assert_eq!(v["method"], "session/set_model");
    assert_eq!(v["params"], json!({"sessionId": "s1", "modelId": "m1"}));

    let v = line(&acp::prompt(4, "s1", "hi\nthere \"x\""));
    assert_eq!(v["method"], "session/prompt");
    assert_eq!(v["params"]["sessionId"], "s1");
    assert_eq!(
        v["params"]["prompt"],
        json!([{"type": "text", "text": "hi\nthere \"x\""}])
    );
}

const OPTIONS: &str = r#"[{"optionId":"allow","name":"Allow","kind":"allow_once"},{"optionId":"deny","name":"Deny","kind":"reject_once"}]"#;

#[test]
fn classify_responses_updates_and_requests() {
    assert_eq!(
        acp::classify(r#"{"jsonrpc":"2.0","id":2,"result":{"sessionId":"s"}}"#),
        Incoming::Response {
            id: 2,
            result: Ok(json!({"sessionId": "s"}))
        }
    );
    assert_eq!(
        acp::classify(r#"{"jsonrpc":"2.0","id":2,"result":null}"#),
        Incoming::Response {
            id: 2,
            result: Ok(Value::Null)
        }
    );
    assert_eq!(
        acp::classify(r#"{"jsonrpc":"2.0","id":4,"error":{"code":-32603,"message":"boom"}}"#),
        Incoming::Response {
            id: 4,
            result: Err("boom".into())
        }
    );
    assert_eq!(
        acp::classify(
            r#"{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"s","update":{"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}}}}"#
        ),
        Incoming::Update(
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}})
        )
    );
    let perm = format!(
        r#"{{"jsonrpc":"2.0","id":"perm-1","method":"session/request_permission","params":{{"sessionId":"s","toolCall":{{"toolCallId":"c1","name":"run_command","kind":"execute","title":"ls -la","rawInput":{{"CommandLine":"ls -la"}}}},"options":{OPTIONS}}}}}"#
    );
    assert_eq!(
        acp::classify(&perm),
        Incoming::Permission {
            id: json!("perm-1"),
            tool: "run_command".into(),
            title: Some("ls -la".into()),
            input: json!({"CommandLine": "ls -la"}),
            options: serde_json::from_str(OPTIONS).unwrap(),
        }
    );
    // no name: the kind, then a generic label
    let bare = r#"{"jsonrpc":"2.0","id":7,"method":"session/request_permission","params":{"toolCall":{"kind":"edit"},"options":[]}}"#;
    assert!(matches!(
        acp::classify(bare),
        Incoming::Permission { tool, title: None, input: Value::Null, .. } if tool == "edit"
    ));
    assert_eq!(
        acp::classify(r#"{"jsonrpc":"2.0","id":"x1","method":"fs/read_text_file","params":{}}"#),
        Incoming::Request { id: json!("x1") }
    );
    assert_eq!(
        acp::classify(r#"{"jsonrpc":"2.0","method":"other/notice","params":{}}"#),
        Incoming::Ignored
    );
    assert_eq!(acp::classify("not json"), Incoming::Ignored);
    assert_eq!(acp::classify(""), Incoming::Ignored);
}

#[test]
fn pick_option_never_grants_more_than_once() {
    let opts: Value = serde_json::from_str(OPTIONS).unwrap();
    assert_eq!(acp::pick_option(&opts, true).as_deref(), Some("allow"));
    assert_eq!(acp::pick_option(&opts, false).as_deref(), Some("deny"));
    let always = json!([
        {"optionId": "a", "kind": "allow_always"},
        {"optionId": "r", "kind": "reject_always"}
    ]);
    assert_eq!(acp::pick_option(&always, true), None);
    assert_eq!(acp::pick_option(&always, false).as_deref(), Some("r"));
    assert_eq!(acp::pick_option(&json!([]), true), None);
    assert_eq!(acp::pick_option(&Value::Null, false), None);
}

#[test]
fn permission_replies() {
    let v = line(&acp::permission_reply(&json!("perm-1"), Some("allow")));
    assert_eq!(v["id"], "perm-1");
    assert_eq!(
        v["result"],
        json!({"outcome": {"outcome": "selected", "optionId": "allow"}})
    );
    let v = line(&acp::permission_reply(&json!(7), None));
    assert_eq!(v["id"], 7);
    assert_eq!(v["result"], json!({"outcome": {"outcome": "cancelled"}}));
    let v = line(&acp::method_not_found(&json!("x1")));
    assert_eq!(v["id"], "x1");
    assert_eq!(v["error"]["code"], -32601);
}

#[test]
fn updates_map_to_agent_events() {
    let ev = |u: Value| acp::update_events(&u);
    assert_eq!(
        ev(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"hi"}})),
        vec![AgentEvent::TextDelta { text: "hi".into() }]
    );
    assert!(
        ev(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":""}}))
            .is_empty()
    );
    assert!(
        ev(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"image","data":"x"}}))
            .is_empty()
    );
    for kind in [
        "agent_thought_chunk",
        "user_message_chunk",
        "tool_call_update",
        "session_info_update",
        "plan",
        "something_new",
    ] {
        assert!(
            ev(json!({"sessionUpdate": kind, "content": {"type":"text","text":"x"}})).is_empty(),
            "{kind}"
        );
    }
    assert_eq!(
        ev(
            json!({"sessionUpdate":"tool_call","toolCallId":"c1","title":"ls -la","kind":"execute","status":"pending"})
        ),
        vec![AgentEvent::Tool {
            name: "execute".into(),
            summary: "ls -la".into()
        }]
    );
    assert_eq!(
        ev(json!({"sessionUpdate":"tool_call","toolCallId":"c1"})),
        vec![AgentEvent::Tool {
            name: "tool".into(),
            summary: String::new()
        }]
    );
}

#[test]
fn usage_update_reports_context_use_and_size() {
    let ev = |u: Value| acp::update_events(&u);
    assert_eq!(
        ev(json!({"sessionUpdate":"usage_update","used":10849,"size":1048576})),
        vec![AgentEvent::Usage {
            used: 10849,
            limit: Some(1_048_576)
        }]
    );
    // agy sends used 0 when a session starts: nothing is known yet
    assert!(ev(json!({"sessionUpdate":"usage_update","used":0,"size":1048576})).is_empty());
    assert_eq!(
        ev(json!({"sessionUpdate":"usage_update","used":5})),
        vec![AgentEvent::Usage {
            used: 5,
            limit: None
        }]
    );
}
