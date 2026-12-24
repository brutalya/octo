//! Connecting to a server: host key first, then sign-in, then what runs there.
mod common;
use common::*;
use octo_ssh::client::{Timeouts, check};
use octo_ssh::{Auth, CheckResult, Detected, Secret, Target};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

fn target(s: &TestServer, auth: Auth, host_key: Option<&str>) -> Target {
    Target {
        user: USER.into(),
        host: "127.0.0.1".into(),
        port: s.addr.port(),
        auth,
        host_key: host_key.map(Into::into),
    }
}

fn password(p: &str) -> Auth {
    Auth::Password(Some(Secret::new(p)))
}

fn quick() -> Timeouts {
    Timeouts {
        connect: Duration::from_secs(2),
        total: Duration::from_secs(4),
    }
}

fn linux() -> Exec {
    Exec::Canned(vec![(
        "sh -c",
        "octo-probe\nos=Linux\narch=x86_64\ninstalled=0\nrunning=0\n",
    )])
}

async fn all_closed(s: &TestServer) {
    let t = Instant::now();
    while s.open.load(Ordering::SeqCst) > 0 {
        assert!(t.elapsed() < Duration::from_secs(3), "connection left open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn an_unknown_host_key_is_shown_before_any_password_is_sent() {
    let s = serve(new_key(), None, linux()).await;
    let r = check(target(&s, password(PASSWORD), None), None, quick()).await;
    assert_eq!(
        r,
        CheckResult::UnknownKey {
            fingerprint: s.fingerprint.clone()
        }
    );
    assert!(s.fingerprint.starts_with("SHA256:"));
    assert_eq!(s.auths.load(Ordering::SeqCst), 0);
    all_closed(&s).await;
}

#[tokio::test]
async fn a_changed_host_key_is_refused_with_both_fingerprints_and_no_sign_in() {
    let old = fingerprint(new_key().public_key());
    let s = serve(new_key(), None, linux()).await;
    let r = check(target(&s, password(PASSWORD), Some(&old)), None, quick()).await;
    assert_eq!(
        r,
        CheckResult::ChangedKey {
            trusted: old,
            fingerprint: s.fingerprint.clone()
        }
    );
    assert_eq!(s.auths.load(Ordering::SeqCst), 0);
    all_closed(&s).await;
}

#[tokio::test]
async fn password_sign_in_right_wrong_and_missing() {
    let s = serve(new_key(), None, linux()).await;
    let key = Some(s.fingerprint.as_str());
    let ok = check(target(&s, password(PASSWORD), key), None, quick()).await;
    let CheckResult::Ok(d) = ok else {
        panic!("{ok:?}")
    };
    assert_eq!((d.os.as_str(), d.arch.as_str()), ("Linux", "x86_64"));
    let wrong = check(target(&s, password("nope"), key), None, quick()).await;
    assert_eq!(wrong, CheckResult::AuthFailed);
    let before = s.auths.load(Ordering::SeqCst);
    let none = check(target(&s, Auth::Password(None), key), None, quick()).await;
    assert_eq!(none, CheckResult::NeedsPassword);
    assert_eq!(s.auths.load(Ordering::SeqCst), before);
    all_closed(&s).await;
}

#[tokio::test]
async fn a_password_given_for_one_check_wins_over_the_saved_one() {
    let s = serve(new_key(), None, linux()).await;
    let t = target(&s, password("old"), Some(&s.fingerprint));
    let r = check(t, Some(Secret::new(PASSWORD)), quick()).await;
    assert!(matches!(r, CheckResult::Ok(_)), "{r:?}");
}

#[tokio::test]
async fn key_sign_in_with_and_without_a_passphrase() {
    let dir = tempfile::tempdir().unwrap();
    let key = new_key();
    let s = serve(new_key(), Some(key.public_key().clone()), linux()).await;
    let write = |name: &str, k: &russh::keys::PrivateKey| {
        let p = dir.path().join(name);
        std::fs::write(&p, k.to_openssh(Default::default()).unwrap().as_bytes()).unwrap();
        Auth::Key(p.to_str().unwrap().into())
    };
    let trusted = Some(s.fingerprint.as_str());

    let plain = write("plain", &key);
    let r = check(target(&s, plain, trusted), None, quick()).await;
    assert!(matches!(r, CheckResult::Ok(_)), "{r:?}");

    let sealed = write(
        "sealed",
        &key.encrypt(&mut rand::rng(), "open sesame").unwrap(),
    );
    let r = check(target(&s, sealed.clone(), trusted), None, quick()).await;
    assert_eq!(r, CheckResult::NeedsPassphrase { wrong: false });
    let r = check(
        target(&s, sealed.clone(), trusted),
        Some(Secret::new("bad")),
        quick(),
    )
    .await;
    assert_eq!(r, CheckResult::NeedsPassphrase { wrong: true });
    let r = check(
        target(&s, sealed, trusted),
        Some(Secret::new("open sesame")),
        quick(),
    )
    .await;
    assert!(matches!(r, CheckResult::Ok(_)), "{r:?}");

    let other = write("other", &new_key());
    let r = check(target(&s, other, trusted), None, quick()).await;
    assert_eq!(r, CheckResult::AuthFailed);
}

#[tokio::test]
async fn an_encrypted_pkcs8_key_asks_for_its_passphrase() {
    let dir = tempfile::tempdir().unwrap();
    let key = new_key();
    let s = serve(new_key(), Some(key.public_key().clone()), linux()).await;
    let mut pem = Vec::new();
    russh::keys::encode_pkcs8_pem_encrypted(&key, b"open sesame", 100, &mut pem).unwrap();
    let p = dir.path().join("k8");
    std::fs::write(&p, pem).unwrap();
    let t = || {
        target(
            &s,
            Auth::Key(p.to_str().unwrap().into()),
            Some(&s.fingerprint),
        )
    };
    let r = check(t(), None, quick()).await;
    assert_eq!(r, CheckResult::NeedsPassphrase { wrong: false });
    let r = check(t(), Some(Secret::new("bad")), quick()).await;
    assert_eq!(r, CheckResult::NeedsPassphrase { wrong: true });
    let r = check(t(), Some(Secret::new("open sesame")), quick()).await;
    assert!(matches!(r, CheckResult::Ok(_)), "{r:?}");
}

#[tokio::test]
async fn an_rsa_key_signs_in() {
    use russh::keys::ssh_key::{Algorithm, PrivateKey};
    let dir = tempfile::tempdir().unwrap();
    let key = PrivateKey::random(&mut rand::rng(), Algorithm::Rsa { hash: None }).unwrap();
    let s = serve(new_key(), Some(key.public_key().clone()), linux()).await;
    let p = dir.path().join("rsa");
    std::fs::write(&p, key.to_openssh(Default::default()).unwrap().as_bytes()).unwrap();
    let auth = Auth::Key(p.to_str().unwrap().into());
    let r = check(target(&s, auth, Some(&s.fingerprint)), None, quick()).await;
    assert!(matches!(r, CheckResult::Ok(_)), "{r:?}");
}

#[tokio::test]
async fn an_unusable_key_file_never_says_why_beyond_that() {
    let dir = tempfile::tempdir().unwrap();
    let s = serve(new_key(), None, linux()).await;
    let text = dir.path().join("notes.txt");
    std::fs::write(&text, "private diary").unwrap();
    for p in [text, dir.path().join("missing"), dir.path().to_path_buf()] {
        let auth = Auth::Key(p.to_str().unwrap().into());
        let r = check(target(&s, auth, Some(&s.fingerprint)), None, quick()).await;
        assert_eq!(r, CheckResult::KeyUnreadable, "{p:?}");
    }
}

#[tokio::test]
async fn nothing_listening_is_unreachable() {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    drop(l);
    let t = Target {
        user: USER.into(),
        host: "127.0.0.1".into(),
        port,
        auth: password("x"),
        host_key: None,
    };
    let r = check(t, None, quick()).await;
    assert!(matches!(r, CheckResult::Unreachable { .. }), "{r:?}");
}

#[tokio::test]
async fn a_server_that_says_nothing_is_given_up_and_the_socket_closed() {
    use tokio::io::AsyncReadExt;
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    // Greets like SSH, then goes silent in the key exchange.
    let peer = tokio::spawn(async move {
        use tokio::io::AsyncWriteExt;
        let (mut s, _) = l.accept().await.unwrap();
        s.write_all(b"SSH-2.0-silent\r\n").await.unwrap();
        let mut all = Vec::new();
        s.read_to_end(&mut all).await.map(|_| ())
    });
    let t = Target {
        user: USER.into(),
        host: "127.0.0.1".into(),
        port,
        auth: password("x"),
        host_key: None,
    };
    let limits = Timeouts {
        connect: Duration::from_millis(500),
        total: Duration::from_secs(1),
    };
    let r = check(t, None, limits).await;
    assert!(matches!(r, CheckResult::Unreachable { .. }), "{r:?}");
    let closed = tokio::time::timeout(Duration::from_secs(2), peer).await;
    assert!(closed.is_ok(), "the socket outlived the check");
}

#[tokio::test]
async fn dropping_a_check_closes_its_connection() {
    let s = serve(new_key(), None, Exec::Hang).await;
    let t = target(&s, password(PASSWORD), Some(&s.fingerprint));
    let slow = Timeouts {
        connect: Duration::from_secs(30),
        total: Duration::from_secs(30),
    };
    let task = tokio::spawn(check(t, None, slow));
    while s.commands.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(s.open.load(Ordering::SeqCst), 1);
    task.abort();
    all_closed(&s).await;
}

#[tokio::test]
async fn hanging_and_endless_commands_end_with_an_unknown_system() {
    for exec in [Exec::Hang, Exec::Flood] {
        let s = serve(new_key(), None, exec).await;
        let limits = Timeouts {
            connect: Duration::from_secs(1),
            total: Duration::from_secs(2),
        };
        let t = Instant::now();
        let r = check(
            target(&s, password(PASSWORD), Some(&s.fingerprint)),
            None,
            limits,
        )
        .await;
        assert_eq!(
            r,
            CheckResult::Ok(Detected::default()),
            "signed in, unknown system"
        );
        assert!(t.elapsed() < Duration::from_secs(4));
        all_closed(&s).await;
    }
}

#[tokio::test]
async fn windows_is_detected() {
    let s = serve(
        new_key(),
        None,
        Exec::Canned(vec![(
            "cmd /c",
            "octo-probe\r\narch=AMD64\r\nC:\\Users\\ann\\octo-server.exe\r\n\r\nocto-server.exe   4242 Console   1   20,000 K\r\nocto-done\r\n",
        )]),
    )
    .await;
    let r = check(
        target(&s, password(PASSWORD), Some(&s.fingerprint)),
        None,
        quick(),
    )
    .await;
    assert_eq!(
        r,
        CheckResult::Ok(Detected {
            os: "Windows".into(),
            arch: "x86_64".into(),
            octo_installed: true,
            octo_running: Some(true),
            octo_version: None,
        })
    );
}

/// The probe runs for real in this machine's shell.
#[cfg(unix)]
#[tokio::test]
async fn the_probe_finds_octo_in_the_users_home() {
    use std::os::unix::fs::PermissionsExt;
    let home = tempfile::tempdir().unwrap();
    let s = serve(
        new_key(),
        None,
        Exec::Shell {
            home: home.path().into(),
        },
    )
    .await;
    let t = || target(&s, password(PASSWORD), Some(&s.fingerprint));
    let CheckResult::Ok(d) = check(t(), None, quick()).await else {
        panic!()
    };
    let uname = std::process::Command::new("uname")
        .arg("-s")
        .output()
        .unwrap();
    assert_eq!(d.os, String::from_utf8_lossy(&uname.stdout).trim());
    assert!(!d.arch.is_empty());
    assert!(!d.octo_installed && d.octo_version.is_none());

    let bin = home.path().join(".local/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let exe = bin.join("octo-server");
    std::fs::write(&exe, "#!/bin/sh\necho octo-server 1.2.3\n").unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
    let CheckResult::Ok(d) = check(t(), None, quick()).await else {
        panic!()
    };
    assert!(d.octo_installed);
    assert_eq!(d.octo_version.as_deref(), Some("1.2.3"));
}
