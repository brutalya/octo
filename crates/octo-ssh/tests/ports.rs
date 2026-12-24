//! Web ports of a server, against a real SSH server that forwards.
mod common;

use common::{Exec, PASSWORD, TestServer, USER};
use octo_ssh::client::Timeouts;
use octo_ssh::ports::{ListeningPort, PortError, Ports};
use octo_ssh::{Auth, CheckResult, Secret, Target};
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const SS: &str = "octo-ports\n\
LISTEN 0 511 127.0.0.1:3000 0.0.0.0:* users:((\"node\",pid=7,fd=19))\n\
LISTEN 0 128 0.0.0.0:22 0.0.0.0:*\n";

async fn server() -> TestServer {
    common::serve(common::new_key(), None, Exec::Canned(vec![("sh -c", SS)])).await
}

fn target(s: &TestServer, password: Option<&str>) -> Target {
    Target {
        user: USER.into(),
        host: "127.0.0.1".into(),
        port: s.addr.port(),
        auth: Auth::Password(password.map(Secret::new)),
        host_key: Some(s.fingerprint.clone()),
    }
}

/// Echoes until the client is done, then says bye.
async fn echo() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let (mut r, mut w) = s.split();
                tokio::io::copy(&mut r, &mut w).await.unwrap();
                w.write_all(b"bye").await.unwrap();
            });
        }
    });
    port
}

async fn closed(s: &TestServer) {
    for _ in 0..200 {
        if s.open.load(Ordering::SeqCst) == 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("the connection stayed open");
}

#[tokio::test]
async fn ports_are_found_and_reached_over_one_connection() {
    let s = server().await;
    let ports = Ports::default();
    let h = ports.host("h1");
    let times = Timeouts::default();
    assert!(matches!(h.dial(80).await, Err(PortError::Lost)));
    h.connect(target(&s, Some(PASSWORD)), None, times)
        .await
        .unwrap();
    let node = ListeningPort {
        port: 3000,
        process: Some("node".into()),
    };
    assert_eq!(h.listening().await.unwrap(), [node]);

    let port = echo().await;
    let mut a = h.dial(port).await.unwrap();
    let mut b = h.dial(port).await.unwrap();
    a.write_all(b"one").await.unwrap();
    b.write_all(b"two").await.unwrap();
    // Half-closed: the answer still comes.
    a.shutdown().await.unwrap();
    b.shutdown().await.unwrap();
    let (mut x, mut y) = (String::new(), String::new());
    a.read_to_string(&mut x).await.unwrap();
    b.read_to_string(&mut y).await.unwrap();
    assert_eq!((x.as_str(), y.as_str()), ("onebye", "twobye"));
    assert_eq!(s.auths.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_stream_nobody_reads_does_not_stop_the_others() {
    let s = server().await;
    let ports = Ports::default();
    let h = ports.host("h1");
    h.connect(target(&s, Some(PASSWORD)), None, Timeouts::default())
        .await
        .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let flood = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        let (mut c, _) = l.accept().await.unwrap();
        while c.write_all(&[7; 65536]).await.is_ok() {}
    });
    let _unread = h.dial(flood).await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut a = h.dial(echo().await).await.unwrap();
    a.write_all(b"hi").await.unwrap();
    a.shutdown().await.unwrap();
    let mut got = String::new();
    tokio::time::timeout(Duration::from_secs(5), a.read_to_string(&mut got))
        .await
        .expect("held up by the other stream")
        .unwrap();
    assert_eq!(got, "hibye");
}

#[tokio::test]
async fn a_port_that_cannot_be_reached_says_why() {
    let s = server().await;
    let ports = Ports::default();
    let h = ports.host("h1");
    h.connect(target(&s, Some(PASSWORD)), None, Timeouts::default())
        .await
        .unwrap();
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    assert!(matches!(h.dial(port).await, Err(PortError::Refused)));
    let tried = s.commands.lock().unwrap().clone();
    assert_eq!(
        tried,
        [
            format!("forward 127.0.0.1 {port}"),
            format!("forward ::1 {port}")
        ]
    );
    assert!(matches!(h.dial(1).await, Err(PortError::Forbidden)));
}

/// The network went away without a word, as after a sleep.
#[tokio::test]
async fn a_silent_connection_is_lost_and_not_a_closed_port() {
    let s = server().await;
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut t = target(&s, Some(PASSWORD));
    t.port = l.local_addr().unwrap().port();
    let (cut, mut is_cut) = tokio::sync::watch::channel(false);
    let to = s.addr;
    tokio::spawn(async move {
        let (mut a, _) = l.accept().await.unwrap();
        let mut b = tokio::net::TcpStream::connect(to).await.unwrap();
        tokio::select! {
            _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
            _ = is_cut.wait_for(|c| *c) => {}
        }
        std::future::pending::<()>().await;
        drop((a, b));
    });
    let ports = Ports::default();
    let h = ports.host("h1");
    h.connect(t, None, Timeouts::default()).await.unwrap();
    let port = echo().await;
    h.dial(port).await.unwrap();
    cut.send(true).unwrap();
    assert!(matches!(h.dial(port).await, Err(PortError::Lost)));
    // The next one signs in again.
    assert!(!h.connected());
}

#[tokio::test]
async fn a_failed_sign_in_is_not_repeated_for_every_request() {
    let s = server().await;
    let ports = Ports::default();
    let h = ports.host("h1");
    let times = Timeouts::default();
    for _ in 0..5 {
        let r = h.connect(target(&s, Some("nope")), None, times).await;
        assert_eq!(r, Err(PortError::Check(CheckResult::AuthFailed)));
    }
    assert_eq!(s.auths.load(Ordering::SeqCst), 1);
    // Changed in the settings: tried at once.
    ports.try_again("h1");
    let r = h.connect(target(&s, Some("nope")), None, times).await;
    assert_eq!(r, Err(PortError::Check(CheckResult::AuthFailed)));
    assert_eq!(s.auths.load(Ordering::SeqCst), 2);
    ports.try_again("h1");
    // A wrong one typed once: the next try asks again.
    let given = Some(Secret::new("typo"));
    let r = h.connect(target(&s, None), given, times).await;
    assert_eq!(r, Err(PortError::Check(CheckResult::AuthFailed)));
    let r = h.connect(target(&s, None), None, times).await;
    assert_eq!(r, Err(PortError::Check(CheckResult::NeedsPassword)));
    // A password the user gives is tried at once.
    let given = Some(Secret::new(PASSWORD));
    h.connect(target(&s, None), given, times).await.unwrap();
}

#[tokio::test]
async fn a_changed_host_ends_its_streams_and_a_connect_under_way() {
    let s = server().await;
    let ports = Ports::default();
    let h = ports.host("h1");
    let times = Timeouts::default();
    h.connect(target(&s, Some(PASSWORD)), None, times)
        .await
        .unwrap();
    let mut a = h.dial(echo().await).await.unwrap();
    ports.close_host("h1");
    let mut rest = Vec::new();
    let end = tokio::time::timeout(Duration::from_secs(5), a.read_to_end(&mut rest));
    let _ = end.await.expect("the stream went on");
    closed(&s).await;
    // Its data was read before the change.
    let r = h.connect(target(&s, Some(PASSWORD)), None, times).await;
    assert_eq!(r, Err(PortError::Changed));
    closed(&s).await;
}

#[tokio::test]
async fn an_unused_connection_closes_and_one_in_use_stays() {
    let s = server().await;
    let ports = Ports::new(Duration::from_millis(300));
    let h = ports.host("h1");
    h.connect(target(&s, Some(PASSWORD)), None, Timeouts::default())
        .await
        .unwrap();
    let a = h.dial(echo().await).await.unwrap();
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(h.connected());
    drop(a);
    closed(&s).await;
    assert!(!h.connected() && !h.keep());
}

#[tokio::test]
async fn dropping_all_closes_the_connections() {
    let s = server().await;
    let ports = Ports::default();
    let h = ports.host("h1");
    h.connect(target(&s, Some(PASSWORD)), None, Timeouts::default())
        .await
        .unwrap();
    let _a = h.dial(echo().await).await.unwrap();
    drop(ports);
    closed(&s).await;
}

/// The command on this machine, as a server would run it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_port_of_this_machine_is_found() {
    let home = tempfile::tempdir().unwrap();
    let exec = Exec::Shell {
        home: home.path().into(),
    };
    let s = common::serve(common::new_key(), None, exec).await;
    let ports = Ports::default();
    let h = ports.host("h1");
    let times = Timeouts::default();
    h.connect(target(&s, Some(PASSWORD)), None, times)
        .await
        .unwrap();
    let port = echo().await;
    let found = h.listening().await.unwrap();
    assert!(found.iter().any(|p| p.port == port), "{port}: {found:?}");
}
