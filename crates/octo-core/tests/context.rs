#[cfg(unix)]
use octo_core::providers::ProviderKind;
use octo_core::providers::claude::{ContextCategory, parse_context, parse_tokens};
#[cfg(unix)]
use octo_core::storage::{Approval, Space};
#[cfg(unix)]
use octo_core::{Config, CoreError, Hub};
#[cfg(unix)]
use std::path::PathBuf;

fn fixture(name: &str) -> String {
    let path = format!("{}/../../tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap()
}

fn cat(name: &str, tokens: u64, percent: f64) -> ContextCategory {
    ContextCategory {
        name: name.into(),
        tokens,
        percent,
    }
}

#[test]
fn tokens_as_the_cli_prints_them() {
    assert_eq!(parse_tokens("682"), Some(682));
    assert_eq!(parse_tokens("3.8k"), Some(3800));
    assert_eq!(parse_tokens("918.5k"), Some(918_500));
    assert_eq!(parse_tokens("1m"), Some(1_000_000));
    assert_eq!(parse_tokens("1.2M"), Some(1_200_000));
    assert_eq!(parse_tokens("~70"), Some(70));
    assert_eq!(parse_tokens(""), None);
    assert_eq!(parse_tokens("lots"), None);
}

#[test]
fn breakdown_reads_only_the_category_table_without_deferred_tools() {
    let b = parse_context(&fixture("claude_context.md")).expect("breakdown");
    assert_eq!(b.model.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(
        b.categories,
        vec![
            cat("System prompt", 3800, 0.4),
            cat("System tools", 11_000, 1.1),
            cat("MCP tools", 682, 0.1),
            cat("MCP server instructions", 945, 0.1),
            cat("Custom agents", 4600, 0.5),
            cat("Memory files", 3700, 0.4),
            cat("Skills", 9900, 1.0),
            cat("Messages", 13_800, 1.4),
            cat("Free space", 918_500, 91.9),
            cat("Autocompact buffer", 33_000, 3.3),
        ]
    );
}

#[test]
fn no_category_table_is_no_breakdown() {
    assert_eq!(parse_context("Unknown command: /context"), None);
    assert_eq!(parse_context(""), None);
}

// The hub tests use tests/fixtures/fake_cli.sh (bash); unix only, like tests/hub.rs.
#[cfg(unix)]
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

#[cfg(unix)]
async fn turn(hub: &Hub, id: &str) {
    let mut rx = hub.send_message(id, "hello", &[]).await.unwrap();
    while rx.recv().await.is_some() {}
    for _ in 0..100 {
        if !hub.is_running(id) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("run did not finish");
}

#[cfg(unix)]
#[tokio::test]
async fn hub_asks_the_cli_for_the_breakdown_of_an_idle_claude_thread() {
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
    // [Step 1/3] no session yet: nothing to ask
    let b = hub.context_breakdown(&t.id).await.unwrap();
    assert!(b.categories.is_empty(), "{b:?}");
    // [Step 2/3] after a turn the CLI answers /context (fake answers only without persistence)
    turn(&hub, &t.id).await;
    let before = hub.list_messages(&t.id).unwrap().len();
    let b = hub.context_breakdown(&t.id).await.unwrap();
    assert_eq!(b.categories.len(), 10, "{b:?}");
    assert_eq!(b.categories[7], cat("Messages", 13_800, 1.4));
    // [Step 3/3] nothing is stored and the thread is free again
    assert_eq!(hub.list_messages(&t.id).unwrap().len(), before);
    assert!(!hub.is_running(&t.id));
    turn(&hub, &t.id).await;
}

#[cfg(unix)]
fn context_calls(hub: &Hub) -> usize {
    std::fs::read_to_string(hub.files().public_dir().join(".context_calls"))
        .map(|s| s.lines().count())
        .unwrap_or(0)
}

#[cfg(unix)]
#[tokio::test]
async fn reopening_while_the_cli_still_answers_gets_the_same_breakdown() {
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
    turn(&hub, &t.id).await;
    let (a, b) = tokio::join!(hub.context_breakdown(&t.id), hub.context_breakdown(&t.id));
    assert_eq!(a.unwrap().categories.len(), 10);
    assert_eq!(b.unwrap().categories.len(), 10);
    assert_eq!(context_calls(&hub), 1);
}

#[cfg(unix)]
#[tokio::test]
async fn the_breakdown_is_asked_again_only_after_a_new_turn() {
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
    turn(&hub, &t.id).await;
    hub.context_breakdown(&t.id).await.unwrap();
    let again = hub.context_breakdown(&t.id).await.unwrap();
    assert_eq!(again.categories.len(), 10);
    assert_eq!(context_calls(&hub), 1);
    turn(&hub, &t.id).await;
    hub.context_breakdown(&t.id).await.unwrap();
    assert_eq!(context_calls(&hub), 2);
}

#[cfg(unix)]
#[tokio::test]
async fn breakdown_is_only_for_claude_threads() {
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
    assert!(matches!(
        hub.context_breakdown(&t.id).await,
        Err(CoreError::Invalid(_))
    ));
    assert!(matches!(
        hub.context_breakdown("missing").await,
        Err(CoreError::NotFound)
    ));
}
