//! The host store: what is kept, what is sealed, and when trust and passwords are dropped.
use octo_ssh::store::{HostStore, StoreError};
use octo_ssh::{Auth, AuthInput, AuthView, HostPatch, NewHost, Secret};
use std::path::Path;

const KEY_A: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
const KEY_B: &str = "SHA256:BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB";

fn open(dir: &Path) -> HostStore {
    HostStore::new(dir)
}

fn with_password(host: &str) -> NewHost {
    NewHost {
        name: None,
        user: "ann".into(),
        host: host.into(),
        port: 22,
        auth: AuthInput::Password {
            password: Some(Secret::new("hunter2-plain")),
        },
        host_key: None,
        device_id: None,
    }
}

#[test]
fn a_host_can_come_with_the_key_the_user_confirmed_and_its_device() {
    let d = tempfile::tempdir().unwrap();
    let s = open(d.path());
    let mut new = with_password("srv.example.com");
    new.host_key = Some(KEY_A.into());
    new.device_id = Some("a1b2".into());
    let v = s.add(new).unwrap();
    assert_eq!(v.host_key.as_deref(), Some(KEY_A));
    assert_eq!(v.device_id.as_deref(), Some("a1b2"));
    assert_eq!(open(d.path()).list().unwrap(), vec![v]);

    let mut bad = with_password("srv.example.com");
    bad.host_key = Some("SHA256:short".into());
    assert!(matches!(s.add(bad), Err(StoreError::Invalid(_))));
    let mut bad = with_password("srv.example.com");
    bad.device_id = Some("a b".into());
    assert!(matches!(s.add(bad), Err(StoreError::Invalid(_))));
    assert_eq!(s.list().unwrap().len(), 1);
}

fn saved(s: &HostStore, id: &str) -> Option<String> {
    match s.target(id).unwrap().auth {
        Auth::Password(p) => p.map(|p| p.expose().to_string()),
        Auth::Key(_) => panic!("key auth"),
    }
}

/// Every file under the data dir, for looking for leaks.
fn files(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files(&p));
        } else {
            out.push((p.clone(), std::fs::read(&p).unwrap()));
        }
    }
    out
}

#[test]
fn a_saved_password_is_sealed_on_disk_and_survives_a_restart() {
    let d = tempfile::tempdir().unwrap();
    let v = open(d.path())
        .add(with_password("srv.example.com"))
        .unwrap();
    assert_eq!(v.name, "ann@srv.example.com");
    assert_eq!(v.auth, AuthView::Password { saved: true });
    assert!(!serde_json::to_string(&v).unwrap().contains("hunter2"));
    let all = files(d.path());
    assert!(all.iter().any(|(p, _)| p.ends_with("ssh.json")));
    for (p, bytes) in &all {
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains("hunter2"), "plaintext in {p:?}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let m = std::fs::metadata(d.path().join("ssh.json")).unwrap();
        assert_eq!(m.permissions().mode() & 0o777, 0o600);
    }
    let again = open(d.path());
    assert_eq!(again.list().unwrap(), vec![v.clone()]);
    assert_eq!(saved(&again, &v.id).as_deref(), Some("hunter2-plain"));
}

#[test]
fn a_new_address_or_user_drops_the_trusted_key_and_the_saved_password() {
    let patches = [
        HostPatch {
            host: Some("evil.example.com".into()),
            ..Default::default()
        },
        HostPatch {
            port: Some(2222),
            ..Default::default()
        },
        HostPatch {
            user: Some("root".into()),
            ..Default::default()
        },
    ];
    for p in patches {
        let d = tempfile::tempdir().unwrap();
        let s = open(d.path());
        let id = s.add(with_password("srv.example.com")).unwrap().id;
        s.trust_key(&id, KEY_A, None).unwrap();
        let v = s.patch(&id, p.clone()).unwrap();
        assert_eq!(v.auth, AuthView::Password { saved: false }, "{p:?}");
        assert_eq!(saved(&s, &id), None);
        let same_server = p.user.is_some();
        assert_eq!(v.host_key.is_some(), same_server, "{p:?}");
    }
}

#[test]
fn renaming_keeps_everything_else() {
    let d = tempfile::tempdir().unwrap();
    let s = open(d.path());
    let id = s.add(with_password("srv.example.com")).unwrap().id;
    s.trust_key(&id, KEY_A, None).unwrap();
    let p = HostPatch {
        name: Some("  Build\nbox ".into()),
        host: Some("srv.example.com".into()),
        ..Default::default()
    };
    let v = s.patch(&id, p).unwrap();
    assert_eq!(v.name, "Build box");
    assert_eq!(v.host_key.as_deref(), Some(KEY_A));
    assert_eq!(saved(&s, &id).as_deref(), Some("hunter2-plain"));
}

/// Editing the file to point a sealed password at another server does not hand it over.
#[test]
fn a_sealed_password_only_opens_for_its_own_server() {
    let d = tempfile::tempdir().unwrap();
    let s = open(d.path());
    let id = s.add(with_password("srv.example.com")).unwrap().id;
    let f = d.path().join("ssh.json");
    let text = std::fs::read_to_string(&f).unwrap();
    std::fs::write(&f, text.replace("\"host\": \"srv.", "\"host\": \"evil.")).unwrap();
    let t = s.target(&id).unwrap();
    assert_eq!(t.host, "evil.example.com");
    assert_eq!(saved(&s, &id), None);
}

#[test]
fn a_changed_key_is_accepted_only_by_naming_the_one_it_replaces() {
    let d = tempfile::tempdir().unwrap();
    let s = open(d.path());
    let id = s.add(with_password("srv.example.com")).unwrap().id;
    assert_eq!(
        s.trust_key(&id, KEY_A, None).unwrap().host_key.as_deref(),
        Some(KEY_A)
    );
    s.trust_key(&id, KEY_A, None).unwrap();
    for wrong in [None, Some(KEY_B)] {
        let e = s.trust_key(&id, KEY_B, wrong).unwrap_err();
        assert!(matches!(e, StoreError::KeyHeld), "{e:?}");
    }
    let v = s.trust_key(&id, KEY_B, Some(KEY_A)).unwrap();
    assert_eq!(v.host_key.as_deref(), Some(KEY_B));
    for bad in [
        "",
        "MD5:aa",
        "SHA256:short",
        "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA A",
    ] {
        let e = s.trust_key(&id, bad, Some(KEY_B)).unwrap_err();
        assert!(matches!(e, StoreError::Invalid(_)), "{bad}");
    }
}

#[test]
fn an_ipv6_address_loses_its_brackets() {
    let d = tempfile::tempdir().unwrap();
    let s = open(d.path());
    let v = s.add(with_password("[2001:db8::1]")).unwrap();
    assert_eq!(v.host, "2001:db8::1");
    let p = HostPatch {
        host: Some("[2001:db8::1]".into()),
        ..Default::default()
    };
    let v = s.patch(&v.id, p).unwrap();
    assert_eq!(v.host, "2001:db8::1");
    assert_eq!(v.auth, AuthView::Password { saved: true }, "same address");
    assert!(s.add(with_password("[srv]")).is_err());
}

type Spoil = fn(&mut NewHost);

#[test]
fn bad_hosts_are_refused() {
    let d = tempfile::tempdir().unwrap();
    let s = open(d.path());
    let cases: [(&str, Spoil); 8] = [
        ("empty host", |h| h.host = " ".into()),
        ("option as host", |h| h.host = "-oProxyCommand=x".into()),
        ("space in host", |h| h.host = "a b".into()),
        ("newline in user", |h| h.user = "a\nb".into()),
        ("option as user", |h| h.user = "-l".into()),
        ("empty user", |h| h.user = String::new()),
        ("port 0", |h| h.port = 0),
        ("relative key", |h| {
            h.auth = AuthInput::Key {
                path: "id_ed25519".into(),
            }
        }),
    ];
    for (what, spoil) in cases {
        let mut h = with_password("srv.example.com");
        spoil(&mut h);
        assert!(matches!(s.add(h), Err(StoreError::Invalid(_))), "{what}");
    }
    assert!(s.list().unwrap().is_empty());
}

#[test]
fn switching_to_a_key_forgets_the_password_and_removing_forgets_the_host() {
    let d = tempfile::tempdir().unwrap();
    let s = open(d.path());
    let id = s.add(with_password("srv.example.com")).unwrap().id;
    let p = HostPatch {
        auth: Some(AuthInput::Key {
            path: "~/.ssh/id_ed25519".into(),
        }),
        ..Default::default()
    };
    s.patch(&id, p).unwrap();
    assert!(
        !std::fs::read_to_string(d.path().join("ssh.json"))
            .unwrap()
            .contains("sealed")
    );
    s.remove(&id).unwrap();
    assert!(matches!(s.remove(&id), Err(StoreError::NotFound)));
    assert!(matches!(s.target(&id), Err(StoreError::NotFound)));
}

#[test]
fn a_damaged_file_is_an_error_and_is_not_overwritten() {
    let d = tempfile::tempdir().unwrap();
    std::fs::write(d.path().join("ssh.json"), "{ not json").unwrap();
    let s = open(d.path());
    assert!(matches!(s.list(), Err(StoreError::Damaged)));
    assert!(s.add(with_password("srv.example.com")).is_err());
    let kept = std::fs::read_to_string(d.path().join("ssh.json")).unwrap();
    assert_eq!(kept, "{ not json");
}
