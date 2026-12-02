#![cfg(unix)] // shell-script based (sh, sleep); unix only
use octo_core::CoreError;
use octo_core::registry::{Limits, ProcEvent, ProcessRegistry};
use std::time::Duration;
use tokio::process::Command;

fn sh(script: &str) -> Command {
    let mut c = Command::new("sh");
    c.arg("-c").arg(script);
    c
}

async fn gone(pid: u32) -> bool {
    all_gone(&[pid]).await
}

#[tokio::test]
async fn streams_lines_and_exit() {
    let r = ProcessRegistry::default();
    let mut h = r
        .spawn("a", sh("cat; echo done"), "hello\n".into())
        .unwrap();
    let mut got = vec![];
    while let Some(e) = h.events.recv().await {
        got.push(e);
    }
    assert_eq!(got[0], ProcEvent::Line("hello".into()));
    assert_eq!(got[1], ProcEvent::Line("done".into()));
    assert_eq!(
        got[2],
        ProcEvent::Exit {
            success: true,
            stderr: String::new()
        }
    );
    assert!(!r.is_running("a"));
}

#[tokio::test]
async fn busy_per_key() {
    let r = ProcessRegistry::default();
    let _h = r.spawn("a", sh("exec sleep 30"), String::new()).unwrap();
    assert!(matches!(
        r.spawn("a", sh("true"), String::new()),
        Err(CoreError::Busy)
    ));
    assert!(r.spawn("b", sh("true"), String::new()).is_ok());
    assert!(r.cancel("a"));
}

#[tokio::test]
async fn cancel_kills_and_reaps() {
    let r = ProcessRegistry::default();
    let mut h = r
        .spawn("a", sh("echo x; exec sleep 30"), String::new())
        .unwrap();
    let pid = h.pid.unwrap();
    assert_eq!(h.events.recv().await, Some(ProcEvent::Line("x".into())));
    assert!(r.cancel("a"));
    assert_eq!(h.events.recv().await, None, "no Exit after cancel");
    assert!(gone(pid).await, "process must be reaped, not zombie");
    assert!(!r.cancel("a"));
}

#[tokio::test]
async fn failure_reports_stderr() {
    let r = ProcessRegistry::default();
    let mut h = r
        .spawn("a", sh("echo oops >&2; exit 3"), String::new())
        .unwrap();
    let mut last = None;
    while let Some(e) = h.events.recv().await {
        last = Some(e);
    }
    assert_eq!(
        last,
        Some(ProcEvent::Exit {
            success: false,
            stderr: "oops\n".into()
        })
    );
}

// `ps` instead of /proc so this also works on macOS; a zombie counts as gone
fn alive(pid: u32) -> bool {
    match std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
    {
        Ok(o) => {
            let stat = String::from_utf8_lossy(&o.stdout);
            let stat = stat.trim();
            !stat.is_empty() && !stat.starts_with('Z')
        }
        Err(_) => false,
    }
}

async fn all_gone(pids: &[u32]) -> bool {
    for _ in 0..100 {
        if pids.iter().all(|p| !alive(*p)) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

async fn spawn_with_grandchild(
    r: &ProcessRegistry,
    script: &str,
) -> (u32, u32, octo_core::registry::RunHandle) {
    let mut h = r.spawn("g", sh(script), String::new()).unwrap();
    let pid = h.pid.unwrap();
    let Some(ProcEvent::Line(l)) = h.events.recv().await else {
        panic!("expected grandchild pid line");
    };
    (pid, l.trim().parse().unwrap(), h)
}

#[tokio::test]
async fn cancel_kills_whole_process_group() {
    let r = ProcessRegistry::default();
    let (pid, gc, mut h) = spawn_with_grandchild(&r, "sleep 300 & echo $!; wait").await;
    assert!(alive(gc));
    assert!(r.cancel("g"));
    assert_eq!(h.events.recv().await, None);
    assert!(all_gone(&[pid, gc]).await, "child and grandchild must die");
}

#[tokio::test]
async fn cancel_escalates_to_sigkill() {
    let r = ProcessRegistry::default();
    let (pid, gc, mut h) = spawn_with_grandchild(
        &r,
        "trap '' TERM; (trap '' TERM; exec sleep 300) & echo $!; while :; do sleep 1; done",
    )
    .await;
    let start = std::time::Instant::now();
    assert!(r.cancel("g"));
    assert_eq!(h.events.recv().await, None);
    assert!(all_gone(&[pid, gc]).await);
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn dropping_handle_kills_group() {
    let r = ProcessRegistry::default();
    let (pid, gc, h) = spawn_with_grandchild(&r, "sleep 300 & echo $!; wait").await;
    drop(h);
    assert!(all_gone(&[pid, gc]).await);
}

#[tokio::test]
async fn cancel_works_after_stdout_closed() {
    let r = ProcessRegistry::default();
    let mut h = r
        .spawn("c", sh("exec 1>&-; exec sleep 300"), String::new())
        .unwrap();
    let pid = h.pid.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(alive(pid), "child keeps running after closing stdout");
    assert!(r.cancel("c"));
    assert_eq!(h.events.recv().await, None);
    assert!(all_gone(&[pid]).await, "cancel must kill after stdout EOF");
    assert!(!r.is_running("c"));
}

#[tokio::test]
async fn dropping_receiver_kills_after_stdout_closed() {
    let r = ProcessRegistry::default();
    let h = r
        .spawn("d", sh("exec 1>&-; exec sleep 300"), String::new())
        .unwrap();
    let pid = h.pid.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    drop(h);
    assert!(all_gone(&[pid]).await);
}

#[tokio::test]
async fn stderr_is_capped() {
    let r = ProcessRegistry::default();
    let mut h = r
        .spawn(
            "e",
            sh("head -c 300000 /dev/zero | tr '\\0' x >&2; exit 1"),
            String::new(),
        )
        .unwrap();
    let mut last = None;
    while let Some(e) = h.events.recv().await {
        last = Some(e);
    }
    let Some(ProcEvent::Exit { success, stderr }) = last else {
        panic!("expected exit");
    };
    assert!(!success);
    assert!(stderr.len() <= 64 * 1024, "stderr was {}", stderr.len());
    assert!(stderr.len() > 1000);
}

#[tokio::test]
async fn interactive_stdin_is_written_line_by_line_and_closed_on_drop() {
    let r = ProcessRegistry::default();
    let (mut h, stdin) = r
        .spawn_interactive("i", sh("while read l; do echo got:$l; done; echo eof"))
        .unwrap();
    stdin.send("a\n".into()).await.unwrap();
    assert_eq!(h.events.recv().await, Some(ProcEvent::Line("got:a".into())));
    stdin.send("b\n".into()).await.unwrap();
    assert_eq!(h.events.recv().await, Some(ProcEvent::Line("got:b".into())));
    drop(stdin);
    assert_eq!(h.events.recv().await, Some(ProcEvent::Line("eof".into())));
    assert_eq!(
        h.events.recv().await,
        Some(ProcEvent::Exit {
            success: true,
            stderr: String::new()
        })
    );
    assert!(!r.is_running("i"));
}

#[tokio::test]
async fn interactive_is_busy_per_key_and_cancellable() {
    let r = ProcessRegistry::default();
    let (mut h, _stdin) = r.spawn_interactive("j", sh("exec sleep 30")).unwrap();
    assert!(matches!(
        r.spawn("j", sh("true"), String::new()),
        Err(CoreError::Busy)
    ));
    let pid = h.pid.unwrap();
    assert!(r.cancel("j"));
    assert_eq!(h.events.recv().await, None);
    assert!(gone(pid).await);
    assert!(!r.is_running("j"));
}

fn limits(max_line: usize, write_timeout: Duration) -> Limits {
    Limits {
        max_line,
        write_timeout,
    }
}

async fn within<T>(f: impl std::future::Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), f)
        .await
        .expect("within 5 s")
}

#[tokio::test]
async fn interactive_line_over_the_cap_is_a_fault_and_kills_the_process() {
    let r = ProcessRegistry::default();
    // exactly at the cap is fine; more (even without ever ending the line) is not
    let script = "head -c 1000 /dev/zero | tr '\\0' a; echo; \
                  head -c 5000 /dev/zero | tr '\\0' b; exec sleep 30";
    let (mut h, _stdin) = r
        .spawn_interactive_with("k", sh(script), limits(1000, Duration::from_secs(5)))
        .unwrap();
    let pid = h.pid.unwrap();
    assert_eq!(
        within(h.events.recv()).await,
        Some(ProcEvent::Line("a".repeat(1000)))
    );
    match within(h.events.recv()).await {
        Some(ProcEvent::Fault(m)) => assert!(m.contains("1000 bytes"), "{m}"),
        e => panic!("expected a fault, got {e:?}"),
    }
    assert_eq!(within(h.events.recv()).await, None);
    assert!(gone(pid).await);
    assert!(!r.is_running("k"));
}

#[tokio::test]
async fn interactive_stuck_stdin_write_times_out_and_kills_the_process() {
    let r = ProcessRegistry::default();
    // the child never reads stdin: a write far bigger than a pipe buffer blocks
    let (mut h, stdin) = r
        .spawn_interactive_with(
            "w",
            sh("exec sleep 30"),
            limits(1 << 20, Duration::from_millis(300)),
        )
        .unwrap();
    let pid = h.pid.unwrap();
    stdin.send("x".repeat(4 << 20)).await.unwrap();
    match within(h.events.recv()).await {
        Some(ProcEvent::Fault(m)) => assert!(m.contains("stdin"), "{m}"),
        e => panic!("expected a fault, got {e:?}"),
    }
    assert_eq!(within(h.events.recv()).await, None);
    assert!(gone(pid).await);
    assert!(!r.is_running("w"));
    // later writes fail at once instead of blocking
    assert!(within(stdin.send("y\n".into())).await.is_err());
}
