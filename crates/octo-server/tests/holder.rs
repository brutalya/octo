#![cfg(unix)] // shell-script agents
//! Agents go on while Octo is replaced: the real holder (this server's `hold`), real agents
//! (scripts), and a second Octo on the same data folder.
use octo_core::held::Program;
use octo_core::providers::{AgentEvent, ProviderKind};
use octo_core::storage::{Approval, Role, Space};
use octo_core::{Config, Hub};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc::Receiver;

const SERVER: &str = env!("CARGO_BIN_EXE_octo-server");

/// Says `one `, waits for the file `go` in its working folder, says `two` and ends.
const AGENT: &str = r#"#!/bin/sh
case "$*" in *--version*) echo 9.9.9; exit 0 ;; esac
cat >/dev/null
text() { printf '{"type":"stream_event","parent_tool_use_id":null,"event":{"delta":{"type":"text_delta","text":"%s"}}}\n' "$1"; }
echo $$ >pid
echo run >>runs
echo '{"type":"system","subtype":"init","session_id":"s-1"}'
text "one "
while [ ! -e go ]; do sleep 0.05; done
text "two"
echo '{"type":"result","is_error":false}'
"#;

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(format!(
        "{}/../../tests/fixtures/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
}

/// What stays while Octo is replaced.
struct Place {
    dir: tempfile::TempDir,
    claude: PathBuf,
}

/// One Octo on it, with its API.
struct Octo {
    hub: Arc<Hub>,
    api: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Place {
    fn new() -> Self {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let claude = dir.path().join("agent.sh");
        std::fs::write(&claude, AGENT).unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        for d in ["work", "agy"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        Self { dir, claude }
    }

    fn with_claude(name: &str) -> Self {
        Self {
            claude: fixture(name),
            ..Self::new()
        }
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn runs(&self) -> Vec<PathBuf> {
        std::fs::read_dir(self.dir.path().join("data/runs"))
            .map(|d| d.flatten().map(|e| e.path()).collect())
            .unwrap_or_default()
    }

    async fn octo(&self) -> Octo {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cfg = Config {
            claude_bin: self.claude.clone(),
            agy_bin: fixture("fake_cli.sh"),
            agy_dir: self.dir.path().join("agy"),
            openrouter_base: String::new(),
            local_api: Some(listener.local_addr().unwrap()),
            holder: Some(Program {
                program: SERVER.into(),
                args: vec!["hold".into()],
            }),
            ..Config::new(Some(self.dir.path().join("data")))
        };
        let hub = Arc::new(Hub::new(cfg, "test-node").unwrap());
        hub.take_over().await;
        let app = octo_server::app(hub.clone(), Default::default());
        let api = tokio::spawn(octo_server::serve(listener, app, std::future::pending()));
        Octo { hub, api }
    }
}

impl Octo {
    fn thread(&self, p: &Place, kind: ProviderKind, approval: Approval) -> String {
        let cwd = p.work();
        self.hub
            .create_thread_in(kind, Space::Public, approval, None, cwd.to_str())
            .unwrap()
            .id
    }

    async fn send(&self, id: &str, text: &str) -> Receiver<AgentEvent> {
        self.hub.send_message(id, text, &[]).await.unwrap()
    }

    async fn leaves(self) {
        assert!(self.hub.hand_over().await);
        self.api.abort();
    }

    fn said(&self, id: &str) -> Vec<(Role, String)> {
        let all = self.hub.list_messages(id).unwrap();
        all.into_iter().map(|m| (m.role, m.content)).collect()
    }

    async fn idle(&self, id: &str) {
        until("the run ends", || !self.hub.is_running(id)).await;
    }
}

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..300 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("not in 15 s: {what}");
}

async fn next(rx: &mut Receiver<AgentEvent>) -> Option<AgentEvent> {
    tokio::time::timeout(Duration::from_secs(15), rx.recv())
        .await
        .expect("event within 15 s")
}

async fn until_text(rx: &mut Receiver<AgentEvent>, want: &str) {
    while let Some(e) = next(rx).await {
        if matches!(&e, AgentEvent::TextDelta { text } if text.contains(want)) {
            return;
        }
    }
    panic!("no {want}");
}

fn alive(pid: &str) -> bool {
    let o = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", pid])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&o.stdout).trim().to_string();
    !stat.is_empty() && !stat.starts_with('Z')
}

fn agent_pid(p: &Place) -> String {
    let s = std::fs::read_to_string(p.work().join("pid")).unwrap();
    s.trim().to_string()
}

fn go(p: &Place) {
    std::fs::write(p.work().join("go"), "").unwrap();
}

fn user(t: &str) -> (Role, String) {
    (Role::User, t.into())
}

fn agent(t: &str) -> (Role, String) {
    (Role::Assistant, t.into())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_works_as_without_a_holder_and_leaves_nothing_behind() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let mut rx = o.send(&id, "hi").await;
    until_text(&mut rx, "one ").await;
    assert_eq!(p.runs().len(), 1);
    go(&p);
    until_text(&mut rx, "two").await;
    assert_eq!(next(&mut rx).await, Some(AgentEvent::Done));
    assert_eq!(next(&mut rx).await, None);
    assert_eq!(o.said(&id), [user("hi"), agent("one two")]);
    assert!(p.runs().is_empty(), "{:?}", p.runs());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_goes_on_while_octo_is_replaced() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let mut rx = o.send(&id, "hi").await;
    until_text(&mut rx, "one ").await;
    let pid = agent_pid(&p);
    o.leaves().await;
    assert!(alive(&pid));

    let o = p.octo().await;
    assert!(o.hub.is_running(&id));
    until("the reply so far", || {
        o.hub.reply_so_far(&id).as_deref() == Some("one ")
    })
    .await;
    assert_eq!(o.said(&id), [user("hi")], "nothing stored half way");
    go(&p);
    o.idle(&id).await;
    assert_eq!(o.said(&id), [user("hi"), agent("one two")]);
    let runs = std::fs::read_to_string(p.work().join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 1, "the agent was started once");
    assert!(p.runs().is_empty());
    let all = o.hub.list_threads().unwrap();
    let session = all
        .into_iter()
        .find(|t| t.id == id)
        .unwrap()
        .external_session_id;
    assert_eq!(session.as_deref(), Some("s-1"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_that_ended_without_octo_is_stored_by_the_next_one() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let mut rx = o.send(&id, "hi").await;
    until_text(&mut rx, "one ").await;
    let pid = agent_pid(&p);
    o.leaves().await;
    go(&p);
    until("the agent ends", || !alive(&pid)).await;
    let o = p.octo().await;
    o.idle(&id).await;
    assert_eq!(o.said(&id), [user("hi"), agent("one two")]);
    let o2 = p.octo().await;
    assert_eq!(o2.said(&id).len(), 2, "stored once");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_ends_the_agent_also_after_octo_was_replaced() {
    for replaced in [false, true] {
        let p = Place::new();
        let mut o = p.octo().await;
        let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
        let mut rx = o.send(&id, "hi").await;
        until_text(&mut rx, "one ").await;
        let pid = agent_pid(&p);
        if replaced {
            o.leaves().await;
            o = p.octo().await;
        }
        o.hub.stop(&id).await;
        assert!(!alive(&pid), "replaced: {replaced}");
        assert_eq!(o.said(&id), [user("hi"), agent("one")]);
        assert!(p.runs().is_empty());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_octo_ends_its_agents() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let mut rx = o.send(&id, "hi").await;
    until_text(&mut rx, "one ").await;
    o.hub.end().await;
    assert!(!alive(&agent_pid(&p)));
    assert_eq!(o.said(&id), [user("hi"), agent("one")]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_whose_holder_died_is_reported_as_stopped() {
    for replaced in [false, true] {
        let p = Place::new();
        let mut o = p.octo().await;
        let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
        let mut rx = o.send(&id, "hi").await;
        until_text(&mut rx, "one ").await;
        let holder = std::process::Command::new("ps")
            .args(["-o", "ppid=", "-p", &agent_pid(&p)])
            .output()
            .unwrap();
        let holder = String::from_utf8(holder.stdout).unwrap().trim().to_string();
        let kill = || {
            let s = std::process::Command::new("kill")
                .args(["-9", &holder])
                .status();
            assert!(s.unwrap().success());
        };
        if replaced {
            o.leaves().await;
            kill();
            o = p.octo().await;
        } else {
            kill();
        }
        o.idle(&id).await;
        let stopped = (Role::Error, octo_core::run::STOPPED.to_string());
        assert_eq!(o.said(&id), [user("hi"), agent("one"), stopped]);
        assert!(p.runs().is_empty());
        let pid = agent_pid(&p);
        if replaced {
            let _ = std::process::Command::new("kill")
                .args(["-9", &pid])
                .status();
        }
        until("the agent is gone", || !alive(&pid)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_cannot_start_is_an_error_and_stores_nothing() {
    let p = Place {
        claude: "/nonexistent/claude".into(),
        ..Place::new()
    };
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let e = o.hub.send_message(&id, "hi", &[]).await.unwrap_err();
    assert!(
        matches!(e, octo_core::CoreError::Io(ref e)
        if e.kind() == std::io::ErrorKind::NotFound),
        "{e}"
    );
    assert!(o.said(&id).is_empty());
    assert!(p.runs().is_empty());
    assert!(!o.hub.is_running(&id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_ends_at_once_is_heard() {
    let p = Place::new();
    go(&p);
    let o = p.octo().await;
    for _ in 0..10 {
        let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
        let mut rx = o.send(&id, "hi").await;
        until_text(&mut rx, "two").await;
        o.idle(&id).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_run_starts_while_octo_leaves_and_it_can_come_back() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let other = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let mut rx = o.send(&id, "hi").await;
    until_text(&mut rx, "one ").await;
    assert!(o.hub.hand_over().await);
    assert!(o.hub.send_message(&other, "hi", &[]).await.is_err());
    // the update did not happen after all
    o.hub.take_back().await;
    assert!(o.hub.is_running(&id));
    go(&p);
    o.idle(&id).await;
    assert_eq!(o.said(&id), [user("hi"), agent("one two")]);
    let mut rx = o.send(&other, "hi").await;
    until_text(&mut rx, "two").await;
}

/// The question that is open now.
async fn question(o: &Octo, id: &str) -> String {
    until("a question", || !o.hub.pending_approvals(id).is_empty()).await;
    let all = o.hub.pending_approvals(id);
    assert_eq!(all.len(), 1);
    all[0].id.clone()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_question_of_claude_stays_open_while_octo_is_replaced() {
    for (allow, want) in [(true, "RESULT:ALLOWED"), (false, "RESULT:DENIED")] {
        let p = Place::with_claude("fake_claude_mcp.sh");
        let o = p.octo().await;
        let id = o.thread(&p, ProviderKind::Claude, Approval::Confirm);
        let _rx = o.send(&id, "hi").await;
        question(&o, &id).await;
        o.leaves().await;
        let o = p.octo().await;
        let q = question(&o, &id).await;
        o.hub.resolve_approval(&id, &q, allow).unwrap();
        o.idle(&id).await;
        let said = o.said(&id);
        assert_eq!(said.len(), 2, "{said:?}");
        assert!(said[1].1.contains(want), "{said:?}");
        let word = if allow {
            "> Allowed: Bash: ls"
        } else {
            "> Denied: Bash: ls"
        };
        assert_eq!(said[1].1.matches(word).count(), 1, "{said:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_is_not_asked_again_what_was_answered() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Antigravity, Approval::Confirm);
    let mut rx = o.send(&id, "TWICE").await;
    let first = question(&o, &id).await;
    o.hub.resolve_approval(&id, &first, true).unwrap();
    until_text(&mut rx, "RESULT:ALLOWED").await;
    question(&o, &id).await;
    o.leaves().await;

    let o = p.octo().await;
    let second = question(&o, &id).await;
    o.hub.resolve_approval(&id, &second, false).unwrap();
    o.idle(&id).await;
    let said = o.said(&id);
    assert_eq!(said.len(), 2, "{said:?}");
    let reply = &said[1].1;
    for once in [
        "> Allowed: ",
        "> Denied: ",
        "RESULT:ALLOWED",
        "RESULT:DENIED",
        "on:",
    ] {
        assert_eq!(reply.matches(once).count(), 1, "{once} in {reply}");
    }
    assert!(reply.ends_with("done"), "{reply}");
}

/// The holder's files hold what the chat says: for this user only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_this_user_can_read_a_run_and_strangers_are_not_let_in() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let mut rx = o.send(&id, "hi").await;
    until_text(&mut rx, "one ").await;
    let dir = p.runs().remove(0);
    let mode = |f: &Path| f.metadata().unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    for f in ["run.json", "holder.json", "log.jsonl"] {
        assert_eq!(mode(&dir.join(f)), 0o600, "{f}");
    }
    let a: octo_core::held::Address =
        serde_json::from_slice(&std::fs::read(dir.join("holder.json")).unwrap()).unwrap();
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", a.port))
        .await
        .unwrap();
    s.write_all(b"{\"nonce\":\"00\"}\n{\"proof\":\"00\",\"api\":null}\n\"cancel\"\n")
        .await
        .unwrap();
    let mut got = String::new();
    let _ = s.read_to_string(&mut got).await;
    assert_eq!(got.lines().count(), 1, "only its own proof: {got}");
    assert!(!got.contains(&a.key));
    go(&p);
    until_text(&mut rx, "two").await;
}

/// The real server, killed without a word, and started again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_survives_a_killed_server() {
    let p = Place::new();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let start = || {
        std::process::Command::new(SERVER)
            .args(["--addr", &format!("127.0.0.1:{port}"), "--data-dir"])
            .arg(p.dir.path().join("data"))
            .arg("--claude-bin")
            .arg(&p.claude)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap()
    };
    let up = || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = |s: &str| format!("http://127.0.0.1:{port}/api/threads{s}");
    let get = async |s: String| -> serde_json::Value {
        let r = http.get(url(&s)).send().await.unwrap();
        serde_json::from_slice(&r.bytes().await.unwrap()).unwrap()
    };
    let mut server = start();
    until("the server starts", up).await;
    let body = serde_json::json!({"provider": "claude", "space": "public",
        "approval": "auto", "cwd": p.work()});
    let post = |s: &str, b: &serde_json::Value| {
        http.post(url(s))
            .header("content-type", "application/json")
            .body(b.to_string())
            .send()
    };
    let r = post("", &body).await.unwrap();
    let t: serde_json::Value = serde_json::from_slice(&r.bytes().await.unwrap()).unwrap();
    let id = t["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{t}"))
        .to_string();
    let hi = serde_json::json!({"content": "hi"});
    let _stream = post(&format!("/{id}/messages"), &hi).await.unwrap();
    until("the agent works", || p.work().join("pid").exists()).await;
    let pid = agent_pid(&p);
    server.kill().unwrap();
    server.wait().unwrap();
    assert!(alive(&pid));

    let mut server = start();
    until("the server starts again", up).await;
    let run = get(format!("/{id}/run")).await;
    assert_eq!(run["running"], true, "{run}");
    go(&p);
    for _ in 0..200 {
        if get(format!("/{id}/run")).await["running"] == false {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let said = get(format!("/{id}/messages")).await;
    assert_eq!(said[1]["content"], "one two", "{said}");
    server.kill().unwrap();
    server.wait().unwrap();
}

/// Starts a holder by hand, as Octo does, and returns it with the agent's folder.
fn hold(p: &Place, away: Duration) -> std::process::Child {
    use std::io::{BufRead, Write};
    let dir = p.dir.path().join("run");
    std::fs::create_dir(&dir).unwrap();
    let mut c = std::process::Command::new(SERVER)
        .arg("hold")
        .arg(&dir)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let spec = octo_core::held::Spec {
        program: p.claude.to_str().unwrap().into(),
        args: vec![],
        cwd: Some(p.work()),
        input: Some("hi".into()),
        max_line: 1 << 20,
        write_timeout_ms: 1000,
        callback: false,
        away_ms: away.as_millis() as u64,
    };
    let mut stdin = c.stdin.take().unwrap();
    writeln!(stdin, "{}", serde_json::to_string(&spec).unwrap()).unwrap();
    let mut line = String::new();
    std::io::BufReader::new(c.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert!(line.contains("Ok"), "{line}");
    c
}

#[tokio::test]
async fn an_agent_does_not_wait_for_octo_for_ever() {
    let p = Place::new();
    let mut holder = hold(&p, Duration::from_millis(700));
    until("the agent works", || p.work().join("runs").exists()).await;
    let pid = agent_pid(&p);
    assert!(alive(&pid));
    until("the agent is ended", || !alive(&pid)).await;
    assert!(holder.wait().unwrap().success());
    let log = std::fs::read_to_string(p.dir.path().join("run/log.jsonl")).unwrap();
    assert!(!log.contains("cancelled"), "it was cut off: {log}");
}

#[tokio::test]
async fn a_holder_that_is_told_to_end_takes_its_agent_with_it() {
    let p = Place::new();
    let mut holder = hold(&p, Duration::from_secs(60));
    until("the agent works", || p.work().join("runs").exists()).await;
    let pid = agent_pid(&p);
    let kill = std::process::Command::new("kill")
        .arg(holder.id().to_string())
        .status();
    assert!(kill.unwrap().success());
    holder.wait().unwrap();
    assert!(!alive(&pid));
    let log = std::fs::read_to_string(p.dir.path().join("run/log.jsonl")).unwrap();
    assert!(!log.contains("cancelled"), "it was cut off: {log}");
}

/// What the browser does when the page is reloaded right after a message was sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_that_goes_away_at_once_leaves_a_run_that_ends() {
    use tokio::io::AsyncWriteExt;
    let p = Place::new();
    go(&p);
    let o = p.octo().await;
    for wait in [0, 1, 2, 4, 6, 8, 12, 20] {
        let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
        let addr = o.hub.config().local_api.unwrap();
        let mut s = tokio::net::TcpStream::connect(addr).await.unwrap();
        let body = r#"{"content":"hi"}"#;
        let head = format!(
            "POST /api/threads/{id}/messages HTTP/1.1\r\nHost: {addr}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        s.write_all(head.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(wait)).await;
        drop(s);
        tokio::time::sleep(Duration::from_millis(100)).await;
        o.idle(&id).await;
        let said = o.said(&id);
        assert!(
            said.is_empty() || said.len() == 2,
            "after {wait} ms: {said:?}"
        );
    }
    assert!(p.runs().is_empty());
}

/// Octo dies after the reply was stored and before the run was cleaned up.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_is_stored_once_even_if_octo_dies_right_after() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let mut rx = o.send(&id, "hi").await;
    until_text(&mut rx, "one ").await;
    let dir = p.runs().remove(0);
    let copy = p.dir.path().join("copy");
    std::fs::create_dir(&copy).unwrap();
    std::fs::copy(dir.join("run.json"), copy.join("run.json")).unwrap();
    go(&p);
    until_text(&mut rx, "two").await;
    std::fs::copy(dir.join("log.jsonl"), copy.join("log.jsonl")).unwrap();
    o.idle(&id).await;
    std::fs::rename(&copy, &dir).unwrap();
    let o = p.octo().await;
    o.idle(&id).await;
    let said = o.said(&id);
    assert_eq!(
        said.iter().filter(|m| m.0 == Role::Assistant).count(),
        1,
        "{said:?}"
    );
}

/// The real server is told to end while a page streams a reply.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_told_to_end_does_not_wait_for_its_agents() {
    let p = Place::new();
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let mut server = std::process::Command::new(SERVER)
        .args(["--addr", &addr.to_string(), "--data-dir"])
        .arg(p.dir.path().join("data"))
        .arg("--claude-bin")
        .arg(&p.claude)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    until("the server starts", || {
        std::net::TcpStream::connect(addr).is_ok()
    })
    .await;
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let post = |s: String, b: serde_json::Value| {
        http.post(format!("http://{addr}/api/threads{s}"))
            .header("content-type", "application/json")
            .body(b.to_string())
            .send()
    };
    let body = serde_json::json!({"provider": "claude", "space": "public",
        "approval": "auto", "cwd": p.work()});
    let r = post(String::new(), body)
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    let t: serde_json::Value = serde_json::from_slice(&r).unwrap();
    let id = t["id"].as_str().unwrap();
    let hi = serde_json::json!({"content": "hi"});
    let _stream = post(format!("/{id}/messages"), hi).await.unwrap();
    until("the agent works", || p.work().join("runs").exists()).await;
    let pid = agent_pid(&p);
    let kill = std::process::Command::new("kill")
        .arg(server.id().to_string())
        .status();
    assert!(kill.unwrap().success());
    let mut ended = false;
    for _ in 0..120 {
        ended = server.try_wait().unwrap().is_some();
        if ended {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !ended {
        server.kill().unwrap();
        server.wait().unwrap();
        go(&p);
    }
    assert!(ended, "still there after 6 s");
    assert!(!alive(&pid));
}

/// An updater whose install step waits for `go` and then fails.
fn updater(go: Arc<tokio::sync::Semaphore>) -> octo_server::updates::Updater {
    use octo_server::updates::{Release, Updater};
    Updater {
        check: Arc::new(|| {
            Box::pin(async {
                Ok(Some(Release {
                    version: "9.9.9".into(),
                    page: String::new(),
                }))
            })
        }),
        download: Arc::new(|_| Box::pin(async { Ok(()) })),
        install: Arc::new(move || {
            let go = go.clone();
            Box::pin(async move {
                go.acquire().await.unwrap().forget();
                Err("no permission".into())
            })
        }),
        restart: Arc::new(|| {}),
        can_install: true,
    }
}

async fn comes_to(u: &octo_server::updates::Updates, what: &str) -> serde_json::Value {
    for _ in 0..300 {
        let v = serde_json::to_value(u.view()).unwrap();
        if v["update"]["state"] == what {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("never came to {what}");
}

#[tokio::test]
async fn an_agent_works_on_while_an_update_is_tried() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let _events = o.send(&id, "hi").await;
    until("the agent speaks", || {
        o.hub.reply_so_far(&id).as_deref() == Some("one ")
    })
    .await;
    let go = Arc::new(tokio::sync::Semaphore::new(0));
    let u = octo_server::updates::Updates::new(o.hub.clone(), updater(go.clone()));
    u.check().await;
    assert_eq!(comes_to(&u, "available").await["agents"], 1);
    assert!(u.start());
    comes_to(&u, "installing").await;
    // left to the next Octo, which would find it here
    assert_eq!(p.runs().len(), 1);
    // for the pages it still runs, with what it said
    assert!(o.hub.is_running(&id));
    assert_eq!(o.hub.reply_so_far(&id).as_deref(), Some("one "));
    go.add_permits(1);
    assert_eq!(comes_to(&u, "failed").await["agents"], 1);
    std::fs::write(p.work().join("go"), "").unwrap();
    for _ in 0..300 {
        if !o.hub.is_running(&id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let said = o.hub.list_messages(&id).unwrap();
    assert_eq!(said.last().unwrap().content, "one two");
    assert_eq!(said.len(), 2);
    assert_eq!(
        std::fs::read_to_string(p.work().join("runs")).unwrap(),
        "run\n"
    );
}

#[tokio::test]
async fn an_update_waits_for_a_reply_that_only_this_octo_can_receive() {
    let p = Place::new();
    let hub = {
        let cfg = Config {
            claude_bin: p.claude.clone(),
            agy_bin: fixture("fake_cli.sh"),
            agy_dir: p.dir.path().join("agy"),
            openrouter_base: String::new(),
            ..Config::new(Some(p.dir.path().join("data")))
        };
        Arc::new(Hub::new(cfg, "test-node").unwrap())
    };
    let id = hub
        .create_thread_in(
            ProviderKind::Claude,
            Space::Public,
            Approval::Auto,
            None,
            p.work().to_str(),
        )
        .unwrap()
        .id;
    let _events = hub.send_message(&id, "hi", &[]).await.unwrap();
    let go = Arc::new(tokio::sync::Semaphore::new(1));
    let u = octo_server::updates::Updates::new(hub.clone(), updater(go));
    u.check().await;
    assert!(u.start());
    let v = comes_to(&u, "waiting").await;
    assert_eq!(v["update"]["provider"], "claude");
    // cancelled while it waits: the reply goes on
    u.cancel();
    comes_to(&u, "available").await;
    assert!(hub.is_running(&id));
    assert!(u.start());
    comes_to(&u, "waiting").await;
    std::fs::write(p.work().join("go"), "").unwrap();
    comes_to(&u, "failed").await;
    let said = hub.list_messages(&id).unwrap();
    assert_eq!(said.last().unwrap().content, "one two");
}

#[tokio::test]
async fn an_agent_ends_when_octo_is_closed_while_it_installs() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let _events = o.send(&id, "hi").await;
    until("the agent speaks", || {
        o.hub.reply_so_far(&id).as_deref() == Some("one ")
    })
    .await;
    // the password is asked for, and never given
    let u = octo_server::updates::Updates::new(
        o.hub.clone(),
        updater(Arc::new(tokio::sync::Semaphore::new(0))),
    );
    u.check().await;
    assert!(u.start());
    comes_to(&u, "installing").await;
    u.close().await;
    o.hub.end().await;
    let pid = std::fs::read_to_string(p.work().join("pid")).unwrap();
    until("the agent is gone", || {
        !Path::new(&format!("/proc/{}", pid.trim())).exists() || cfg!(not(target_os = "linux"))
    })
    .await;
    assert_eq!(p.runs().len(), 0);
    assert_eq!(o.hub.list_messages(&id).unwrap()[1].content, "one");
}

#[tokio::test]
async fn an_agent_stopped_while_an_update_installs_ends_when_that_fails() {
    let p = Place::new();
    let o = p.octo().await;
    let id = o.thread(&p, ProviderKind::Claude, Approval::Auto);
    let _events = o.send(&id, "hi").await;
    let go = Arc::new(tokio::sync::Semaphore::new(0));
    let u = octo_server::updates::Updates::new(o.hub.clone(), updater(go.clone()));
    u.check().await;
    assert!(u.start());
    comes_to(&u, "installing").await;
    o.hub.stop(&id).await;
    assert!(o.hub.is_running(&id));
    go.add_permits(1);
    comes_to(&u, "failed").await;
    until("the agent is stopped", || !o.hub.is_running(&id)).await;
    assert_eq!(p.runs().len(), 0);
}
