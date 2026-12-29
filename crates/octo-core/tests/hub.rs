#![cfg(unix)] // uses tests/fixtures/fake_cli.sh; unix only
use octo_core::providers::{AgentEvent, ProviderKind};
use octo_core::storage::{Approval, Space};
use octo_core::{Config, Hub};
use std::path::PathBuf;

#[tokio::test]
async fn no_done_once_cancel_requested() {
    let dir = tempfile::tempdir().unwrap();
    let fake = PathBuf::from(format!(
        "{}/../../tests/fixtures/fake_cli.sh",
        env!("CARGO_MANIFEST_DIR")
    ));
    let hub = Hub::new(
        Config {
            data_dir: dir.path().to_path_buf(),
            claude_bin: fake.clone(),
            agy_bin: fake,
            openrouter_base: String::new(),
            ..Config::new(None)
        },
        "test-node",
    )
    .unwrap();
    for _ in 0..20 {
        let t = hub
            .create_thread_in(
                ProviderKind::Claude,
                Space::Public,
                Approval::Confirm,
                None,
                None,
            )
            .unwrap();
        let mut rx = hub.send_message(&t.id, "hello", &[]).await.unwrap();
        hub.cancel(&t.id);
        let mut events = vec![];
        while let Some(e) = rx.recv().await {
            events.push(e);
        }
        assert!(
            !events.iter().any(|e| matches!(e, AgentEvent::Done)),
            "{events:?}"
        );
    }
}

fn fake_hub(dir: &std::path::Path) -> Hub {
    let fake = PathBuf::from(format!(
        "{}/../../tests/fixtures/fake_cli.sh",
        env!("CARGO_MANIFEST_DIR")
    ));
    Hub::new(
        Config {
            data_dir: dir.to_path_buf(),
            claude_bin: fake.clone(),
            agy_bin: fake,
            openrouter_base: String::new(),
            ..Config::new(None)
        },
        "test-node",
    )
    .unwrap()
}

async fn turn(hub: &Hub, id: &str, prompt: &str) -> Vec<AgentEvent> {
    let mut rx = hub.send_message(id, prompt, &[]).await.unwrap();
    let mut events = vec![];
    while let Some(e) = rx.recv().await {
        events.push(e);
    }
    for _ in 0..100 {
        if !hub.is_running(id) {
            return events;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("run did not finish");
}

fn context_of(hub: &Hub, id: &str) -> Option<(u64, Option<u64>)> {
    hub.list_threads()
        .unwrap()
        .into_iter()
        .find(|t| t.id == id)
        .unwrap()
        .context
        .map(|c| (c.used, c.limit))
}

#[tokio::test]
async fn context_use_is_streamed_and_kept_on_the_thread() {
    let dir = tempfile::tempdir().unwrap();
    let hub = fake_hub(dir.path());
    let t = hub
        .create_thread_in(
            ProviderKind::Claude,
            Space::Public,
            Approval::Auto,
            None,
            None,
        )
        .unwrap();
    assert_eq!(context_of(&hub, &t.id), None);
    let evs = turn(&hub, &t.id, "hello").await;
    assert!(evs.contains(&AgentEvent::Usage {
        used: 18125,
        limit: Some(1_000_000)
    }));
    assert_eq!(context_of(&hub, &t.id), Some((18125, Some(1_000_000))));
    turn(&hub, &t.id, "again").await;
    assert_eq!(context_of(&hub, &t.id), Some((18143, Some(1_000_000))));
}

#[tokio::test]
async fn a_turn_without_a_limit_keeps_the_known_one_until_the_model_changes() {
    let dir = tempfile::tempdir().unwrap();
    let hub = fake_hub(dir.path());
    let t = hub
        .create_thread_in(
            ProviderKind::Antigravity,
            Space::Public,
            Approval::Auto,
            None,
            None,
        )
        .unwrap();
    let storage = octo_core::storage::Storage::open(&dir.path().join("octo.db")).unwrap();
    storage.set_context(&t.id, 100, Some(1_048_576)).unwrap();
    turn(&hub, &t.id, "hello").await;
    let (used, limit) = context_of(&hub, &t.id).unwrap();
    assert_ne!(used, 100);
    assert_eq!(limit, Some(1_048_576));
    hub.set_model(&t.id, Some("other"), None).unwrap();
    assert_eq!(context_of(&hub, &t.id), Some((used, None)));
}

/// A phone in the background stops reading while the run goes on (#140).
#[tokio::test]
async fn stop_does_not_wait_for_a_client_that_stopped_reading() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let cli = dir.path().join("cli.sh");
    std::fs::write(
        &cli,
        r#"#!/bin/sh
case "$*" in *--version*) echo "9.9.9 (fake)"; exit 0 ;; esac
cat >/dev/null
i=0
while [ $i -lt 2000 ]; do
  echo '{"type":"stream_event","event":{"delta":{"type":"text_delta","text":"x"}}}'
  i=$((i + 1))
done
exec sleep 30
"#,
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut cfg = Config::new(Some(dir.path().join("data")));
    cfg.claude_bin = cli;
    let hub = Hub::new(cfg, "test-node").unwrap();
    let t = hub
        .create_thread_in(
            ProviderKind::Claude,
            Space::Public,
            Approval::Auto,
            None,
            None,
        )
        .unwrap();
    let unread = hub.send_message(&t.id, "go", &[]).await.unwrap();
    // let every queue between the process and the client fill up
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let asked = std::time::Instant::now();
    hub.stop(&t.id).await;
    assert!(asked.elapsed().as_secs() < 5, "{:?}", asked.elapsed());
    assert!(!hub.is_running(&t.id));
    let m = hub.list_messages(&t.id).unwrap();
    assert_eq!(m.len(), 2);
    assert!(m[1].content.starts_with('x'));
    drop(unread);
}
