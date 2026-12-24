//! Terminals: a shell that is written to, read, resized, left, taken over and closed.
mod common;
use common::*;
use octo_ssh::client::Timeouts;
use octo_ssh::terminal::{End, Event, Info, Limits, OpenError, Reader, Size, Terminals};
use octo_ssh::{Auth, CheckResult, Secret, Target};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const SIZE: Size = Size { cols: 80, rows: 24 };

fn target(s: &TestServer) -> Target {
    Target {
        user: USER.into(),
        host: "127.0.0.1".into(),
        port: s.addr.port(),
        auth: Auth::Password(Some(Secret::new(PASSWORD))),
        host_key: Some(s.fingerprint.clone()),
    }
}

async fn server() -> TestServer {
    serve(new_key(), None, Exec::Canned(vec![])).await
}

async fn try_open(t: &Terminals, s: &TestServer, host: &str) -> Result<Info, OpenError> {
    let times = Timeouts::default();
    t.place(host)?
        .open("Terminal 1", target(s), None, SIZE, times)
        .await
}

async fn open(t: &Terminals, s: &TestServer) -> String {
    try_open(t, s, "h1").await.unwrap().id
}

async fn next(r: &mut Reader) -> Option<Event> {
    tokio::time::timeout(Duration::from_secs(5), r.next())
        .await
        .expect("nothing to read")
}

/// Reads until the output holds `want`.
async fn until(r: &mut Reader, want: &str) -> String {
    let mut all = String::new();
    while !all.contains(want) {
        match next(r).await {
            Some(Event::Output { data, .. }) => all += &String::from_utf8_lossy(&data),
            e => panic!("{e:?} before {want:?}, got {all:?}"),
        }
    }
    all
}

async fn eventually(what: &str, ok: impl Fn() -> bool) {
    let t = Instant::now();
    while !ok() {
        assert!(t.elapsed() < Duration::from_secs(5), "{what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn closed(s: &TestServer) -> impl Fn() -> bool {
    let open = s.open.clone();
    move || open.load(Ordering::SeqCst) == 0
}

#[tokio::test]
async fn a_shell_is_written_to_resized_and_exits() {
    let s = server().await;
    let t = Terminals::default();
    let id = open(&t, &s).await;
    let mut r = t.read(&id, 0, "a", false).unwrap();
    until(&mut r, "$ ").await;
    assert!(t.write(&id, b"hello\r".to_vec()).await);
    until(&mut r, "hello\r").await;
    t.write(&id, b"size".to_vec()).await;
    until(&mut r, "[xterm-256color 80x24]").await;
    t.resize(&id, Size { cols: 100, rows: 0 }).await;
    until(&mut r, "[resized 100x1]").await;
    assert_eq!(t.list()[0].ended, None);

    t.write(&id, b"exit 3".to_vec()).await;
    let end = End::Exited { code: Some(3) };
    assert_eq!(next(&mut r).await, Some(Event::Ended(end.clone())));
    assert_eq!(next(&mut r).await, None);
    eventually("connection left open", closed(&s)).await;
    assert_eq!(t.list()[0].ended, Some(end));
    assert!(!t.write(&id, b"x".to_vec()).await);
}

#[tokio::test]
async fn a_reader_that_comes_back_goes_on_where_it_was() {
    let s = server().await;
    let t = Terminals::default();
    let id = open(&t, &s).await;
    let mut r = t.read(&id, 0, "a", false).unwrap();
    until(&mut r, "$ ").await;
    drop(r);
    t.write(&id, b"while away".to_vec()).await;
    let mut r = t.read(&id, 2, "a", false).unwrap();
    let Some(Event::Output { at: 2, data }) = next(&mut r).await else {
        panic!("not from byte 2");
    };
    assert_eq!(data, b"while away");
    let mut again = t.read(&id, 0, "b", false).unwrap();
    assert_eq!(again.seen(), Some(12));
    assert_eq!(until(&mut again, "away").await, "$ while away");
    assert_eq!(next(&mut r).await, Some(Event::Taken));
    assert_eq!(next(&mut r).await, None);
    drop(r);
    t.write(&id, b"still mine".to_vec()).await;
    until(&mut again, "still mine").await;
    println!("a lost link does not take it back from another window");
    let mut r = t.read(&id, 12, "a", true).unwrap();
    assert_eq!(r.seen(), None);
    assert_eq!(next(&mut r).await, Some(Event::Taken));
    t.write(&id, b", b's".to_vec()).await;
    until(&mut again, ", b's").await;
    drop(again);
    let mut again = t.read(&id, 22, "b", true).unwrap();
    assert!(again.seen().is_some());
    until(&mut again, ", b's").await;
}

#[tokio::test]
async fn one_that_opens_while_its_host_changes_is_not_kept() {
    let s = server().await;
    let t = Terminals::default();
    let place = t.place("h1").unwrap();
    let other = t.place("h2").unwrap();
    t.close_host("h1");
    let times = Timeouts::default();
    let r = place.open("x", target(&s), None, SIZE, times).await;
    assert_eq!(r, Err(OpenError::Changed));
    assert!(t.list().is_empty());
    eventually("connection left open", closed(&s)).await;
    other
        .open("x", target(&s), None, SIZE, times)
        .await
        .unwrap();
    assert!(try_open(&t, &s, "h1").await.is_ok());
}

#[tokio::test]
async fn a_slow_reader_gets_every_byte_and_holds_the_server_back() {
    let s = server().await;
    let t = Terminals::default();
    let id = open(&t, &s).await;
    let mut r = t.read(&id, 0, "a", false).unwrap();
    until(&mut r, "$ ").await;
    let lines = 1_000_000;
    t.write(&id, format!("flood {lines}").into_bytes()).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let sent = s.flooded.load(Ordering::SeqCst);
    assert!(
        sent < lines * 8 * 3 / 4,
        "the server was not held back: {sent}"
    );
    let mut want = 2u64;
    let mut read = Vec::new();
    while want < 2 + lines as u64 * 8 {
        let Some(Event::Output { at, data }) = next(&mut r).await else {
            panic!("ended early");
        };
        assert_eq!(at, want, "a gap");
        want += data.len() as u64;
        read.extend(data);
    }
    let last = format!("{:07}\n", lines - 1);
    assert!(read.ends_with(last.as_bytes()));
}

#[tokio::test]
async fn without_a_reader_the_newest_output_is_kept() {
    let s = server().await;
    let t = Terminals::default();
    let id = open(&t, &s).await;
    t.write(&id, b"flood 100000".to_vec()).await;
    let sent = s.flooded.clone();
    eventually("the flood did not pass", || {
        sent.load(Ordering::SeqCst) == 800_000
    })
    .await;
    t.write(&id, b"the end".to_vec()).await;
    let mut r = t.read(&id, 0, "a", false).unwrap();
    let Some(Event::Output { at, .. }) = next(&mut r).await else {
        panic!("no output");
    };
    assert!(at > 0);
    until(&mut r, "the end").await;
}

#[tokio::test]
async fn closing_dropping_and_losing_leave_no_connection() {
    let s = server().await;
    let t = Terminals::default();
    println!("[Step 1/4] closed");
    let id = open(&t, &s).await;
    assert!(t.close(&id));
    assert!(!t.close(&id));
    eventually("open after close", closed(&s)).await;
    println!("[Step 2/4] its host removed; another host's stays");
    open(&t, &s).await;
    let other = try_open(&t, &s, "h2").await.unwrap().id;
    t.close_host("h1");
    assert_eq!(t.list().len(), 1);
    println!("[Step 3/4] the server goes away: the reader is told");
    let mut r = t.read(&other, 0, "a", false).unwrap();
    until(&mut r, "$ ").await;
    t.write(&other, b"drop".to_vec()).await;
    assert_eq!(next(&mut r).await, Some(Event::Ended(End::Lost)));
    println!("[Step 4/4] the node stops");
    open(&t, &s).await;
    drop(t);
    eventually("open after the node stopped", closed(&s)).await;
}

#[tokio::test]
async fn a_reader_is_told_when_its_terminal_is_closed() {
    let s = server().await;
    let t = Terminals::default();
    let id = open(&t, &s).await;
    let mut r = t.read(&id, 0, "a", false).unwrap();
    until(&mut r, "$ ").await;
    t.close_host("h1");
    assert_eq!(next(&mut r).await, Some(Event::Ended(End::Lost)));
}

#[tokio::test]
async fn one_that_nobody_reads_is_closed_and_an_ended_one_forgotten() {
    let s = server().await;
    let t = Terminals::new(Limits {
        unread: Duration::from_millis(300),
        ..Default::default()
    });
    let id = open(&t, &s).await;
    let mut r = t.read(&id, 0, "a", false).unwrap();
    until(&mut r, "$ ").await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert_eq!(t.list().len(), 1, "closed while it was read");
    drop(r);
    for _ in 0..6 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(t.keep(&id), "closed while it was used");
    }
    eventually("still there unread", || t.list().is_empty()).await;
    eventually("connection left open", closed(&s)).await;

    let id = open(&t, &s).await;
    t.write(&id, b"exit 0".to_vec()).await;
    eventually("not ended", || {
        t.list().first().is_none_or(|i| i.ended.is_some())
    })
    .await;
    eventually("an ended one is kept", || t.list().is_empty()).await;
}

#[tokio::test]
async fn there_is_a_limit_per_host_and_in_all() {
    let s = server().await;
    let t = Terminals::new(Limits {
        per_host: 2,
        total: 3,
        ..Default::default()
    });
    println!("[Step 1/2] opened at once: the limit holds");
    let (a, b, c) = tokio::join!(
        try_open(&t, &s, "h1"),
        try_open(&t, &s, "h1"),
        try_open(&t, &s, "h1")
    );
    let all = [a, b, c];
    let full = all.iter().filter(|r| matches!(r, Err(OpenError::TooMany)));
    assert_eq!(full.count(), 1);
    println!("[Step 2/2] in all; a failed one gives its place back");
    let mut bad = target(&s);
    bad.auth = Auth::Password(None);
    let times = Timeouts::default();
    let place = t.place("h2").unwrap();
    let r = place.open("", bad, None, SIZE, times).await;
    assert_eq!(r, Err(OpenError::Check(CheckResult::NeedsPassword)));
    try_open(&t, &s, "h2").await.unwrap();
    assert_eq!(try_open(&t, &s, "h3").await, Err(OpenError::TooMany));
}

#[tokio::test]
async fn a_server_without_terminals_says_so() {
    let s = serve(new_key(), None, Exec::Hang).await;
    let t = Terminals::default();
    let r = try_open(&t, &s, "h1").await;
    let error = "the server gives no terminal".to_string();
    assert_eq!(r, Err(OpenError::Check(CheckResult::Unreachable { error })));
    assert!(t.list().is_empty());
    eventually("connection left open", closed(&s)).await;
}
