//! An agent goes on while Octo is replaced, on every platform: this program is the agent too,
//! so nothing here needs a shell.
use octo_core::held::Program;
use octo_core::providers::ProviderKind;
use octo_core::storage::{Approval, Space};
use octo_core::{Config, Hub};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version") {
        println!("9.9.9");
    } else if args.iter().any(|a| a == "stream-json") {
        agent();
    } else if args.iter().any(|a| a == "--list") {
        println!("an_agent_goes_on_while_octo_is_replaced: test");
    } else {
        tokio::runtime::Runtime::new().unwrap().block_on(test());
        println!("test an_agent_goes_on_while_octo_is_replaced ... ok");
    }
}

/// Says `one `, waits for the file `go` in its working folder, says `two` and ends.
fn agent() {
    std::io::stdin().read_to_string(&mut String::new()).unwrap();
    let say = |line: &str| {
        let mut out = std::io::stdout();
        writeln!(out, "{line}").unwrap();
        out.flush().unwrap();
    };
    let text = |t: &str| {
        say(&format!(
            r#"{{"type":"stream_event","parent_tool_use_id":null,"event":{{"delta":{{"type":"text_delta","text":"{t}"}}}}}}"#
        ));
    };
    let mut runs = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("runs")
        .unwrap();
    writeln!(runs, "run").unwrap();
    say(r#"{"type":"system","subtype":"init","session_id":"s-1"}"#);
    text("one ");
    while !Path::new("go").exists() {
        std::thread::sleep(Duration::from_millis(50));
    }
    text("two");
    say(r#"{"type":"result","is_error":false}"#);
}

fn octo(dir: &Path) -> Hub {
    let cfg = Config {
        claude_bin: std::env::current_exe().unwrap(),
        agy_bin: dir.join("none"),
        agy_dir: dir.join("agy"),
        claude_projects_dir: dir.join("projects"),
        openrouter_base: String::new(),
        holder: Some(Program {
            program: env!("CARGO_BIN_EXE_octo-holder").into(),
            args: Vec::new(),
        }),
        ..Config::new(Some(dir.join("data")))
    };
    Hub::new(cfg, "test-node").unwrap()
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..600 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out: {what}");
}

async fn test() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path().join("work");
    std::fs::create_dir(&work).unwrap();
    let hub = octo(tmp.path());
    let id = hub
        .create_thread_in(
            ProviderKind::Claude,
            Space::Public,
            Approval::Auto,
            None,
            work.to_str(),
        )
        .unwrap()
        .id;
    let _events = hub.send_message(&id, "hi", &[]).await.unwrap();
    until("the agent starts", || work.join("runs").exists()).await;
    assert!(hub.hand_over().await);
    drop(hub);

    let hub = octo(tmp.path());
    hub.take_over().await;
    assert!(hub.is_running(&id));
    std::fs::write(work.join("go"), "").unwrap();
    until("the reply ends", || !hub.is_running(&id)).await;
    let said = hub.list_messages(&id).unwrap();
    assert_eq!(said.len(), 2);
    assert_eq!(said[1].content, "one two");
    let runs = std::fs::read_to_string(work.join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 1);
    let left = std::fs::read_dir(tmp.path().join("data/runs"))
        .unwrap()
        .count();
    assert_eq!(left, 0);

    // stopping works through the holder too
    std::fs::remove_file(work.join("go")).unwrap();
    let _events = hub.send_message(&id, "again", &[]).await.unwrap();
    hub.end().await;
    assert!(!hub.is_running(&id));
}
