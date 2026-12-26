//! The common Private between real devices: with access, storage devices without it, and guests.
#![cfg(unix)] // uses tests/fixtures/fake_cli.sh
use axum::http::StatusCode;
use net::*;
use octo_core::files::sealed::{Kept, SealKeys, SealedStore};
use octo_core::storage::Space::Private;
use octo_server::node::NodeOpts;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

mod net;

const LIST: &str = "/api/spaces/private";

/// Rounds come only after a change, a connection or a failure: the timer never helps a test.
fn opts() -> NodeOpts {
    NodeOpts {
        connect_timeout: Duration::from_millis(1500),
        storage_every: Duration::from_secs(3600),
        storage_retry: Duration::from_millis(300),
        ..Default::default()
    }
}

impl N {
    fn write(&self, p: &str, text: &str) {
        let f = self.hub.files();
        f.write(Private, p, text.as_bytes()).unwrap();
    }

    fn text(&self, p: &str) -> Option<String> {
        let b = self.hub.files().read(Private, p).ok()?;
        Some(String::from_utf8(b).unwrap())
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let (s, v) = self.json(method, uri, body).await;
        assert!(s.is_success(), "{method} {uri}: {s} {v}");
        v
    }

    async fn entry(&self, p: &str) -> Value {
        let v = self.ok("GET", LIST, None).await;
        let l = v["entries"].as_array().unwrap();
        l.iter()
            .find(|e| e["path"] == p)
            .cloned()
            .unwrap_or(Value::Null)
    }

    async fn until(&self, p: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..600 {
            let e = self.entry(p).await;
            if f(&e) {
                return e;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("{p} is not {what}: {}", self.ok("GET", LIST, None).await);
    }

    /// Get, as the list offers it.
    async fn get(&self, p: &str) -> Value {
        let e = self.until(p, "listed", |e| e["version"].is_string()).await;
        let get = json!({"space": "private", "path": p, "version": e["version"], "from": e["on"]});
        let t = self.ok("POST", "/api/files/fetch", Some(get)).await;
        let end = self.settle(t["id"].as_str().unwrap()).await;
        end.last().unwrap().clone()
    }

    async fn phrase(&self) -> SealKeys {
        let v = self.ok("POST", "/api/recovery/phrase/draft", None).await;
        let words = words(&v);
        self.ok(
            "POST",
            "/api/recovery/phrase",
            Some(json!({"words": words})),
        )
        .await;
        keys(&words)
    }

    /// Holds the same key as `other`: without it nothing in storage opens here.
    async fn has_key_of(&self, other: &N) {
        let want = other.ok("GET", "/api/recovery", None).await["key"].clone();
        assert!(want.is_object(), "{want}");
        for _ in 0..200 {
            if self.ok("GET", "/api/recovery", None).await["key"] == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the key never came");
    }

    async fn stores(&self, id: &str, on: bool) {
        let uri = format!("/api/nodes/{id}/storage");
        self.ok("PATCH", &uri, Some(json!({"private": on}))).await;
    }

    async fn access(&self, id: &str, level: &str) {
        let uri = format!("/api/nodes/{id}/trust");
        self.ok("PATCH", &uri, Some(json!({"trust": level}))).await;
    }

    async fn storage(&self, id: &str, what: &str, f: impl Fn(&Value) -> bool) -> Value {
        let mut last = Value::Null;
        for _ in 0..600 {
            last = self.ok("GET", &format!("/api/storage/{id}"), None).await;
            if f(&last) {
                return last;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("storage is not {what}: {last}");
    }

    /// Everything a storage device should have is on it, `total` bytes.
    async fn full(&self, id: &str, total: u64) -> Value {
        let done = json!(total);
        self.storage(id, "full", |v| v["done"] == done && v["total"] == done)
            .await
    }

    fn sealed(&self) -> PathBuf {
        self.dir.path().join("private-store")
    }

    /// Only read: a second store on the files of a running one takes what is just being
    /// written for left over, and removes it.
    fn kept(&self) -> Kept {
        match std::fs::read(self.sealed().join("state.json")) {
            Ok(b) => serde_json::from_slice(&b).unwrap(),
            Err(_) => SealedStore::new(&self.dir.path().join("none"), "x")
                .kept()
                .unwrap(),
        }
    }

    /// The sealed records of `node` as they are on the disk now.
    fn records_of(&self, node: &str) -> Option<(u64, Vec<u8>)> {
        let rev = self.kept().state.records().get(node)?.rev;
        let f = self.sealed().join("records").join(format!("{node}.{rev}"));
        Some((rev, std::fs::read(f).ok()?))
    }

    async fn is_guest(&self, want: bool) {
        for _ in 0..200 {
            if self.ok("GET", "/api/network", None).await["guest"] == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("guest is never {want}");
    }
}

fn words(v: &Value) -> String {
    let w = v["words"].as_array().unwrap().iter();
    w.map(|w| w.as_str().unwrap()).collect::<Vec<_>>().join(" ")
}

fn keys(words: &str) -> SealKeys {
    let p = octo_core::recovery::Phrase::parse(words).unwrap();
    SealKeys::from_master(&p.master_key())
}

fn id_of(k: &SealKeys, text: &str) -> String {
    k.id_of(&octo_core::files::private::content_hash(text.as_bytes()))
}

fn stop(n: N) -> tempfile::TempDir {
    let N {
        app,
        hub,
        _node,
        dir,
    } = n;
    drop((app, _node, hub));
    dir
}

fn contains(dir: &Path, what: &str) -> bool {
    std::fs::read_dir(dir).unwrap().flatten().any(|e| {
        let p = e.path();
        if p.to_string_lossy().contains(what) {
            return true;
        }
        if p.is_dir() {
            return contains(&p, what);
        }
        let b = std::fs::read(&p).unwrap_or_default();
        b.windows(what.len()).any(|w| w == what.as_bytes())
    })
}

async fn online(a: &N, id: &str, want: bool) {
    for _ in 0..400 {
        let v = a.ok("GET", "/api/nodes", None).await;
        let mut l = v.as_array().unwrap().iter();
        if l.any(|n| n["node_id"] == id && n["online"] == want) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{id} never online: {want}");
}

/// `a` and `b` with access, `c` a guest that knows both.
async fn three() -> (String, N, N, N) {
    let url = relay().await;
    let a = start_with(&url, "alpha", opts()).await;
    let b = start_with(&url, "beta", opts()).await;
    let c = start_with(&url, "gamma", opts()).await;
    pair(&a, &b, true).await;
    pair(&a, &c, false).await;
    online(&b, &c.id().await, true).await;
    (url, a, b, c)
}

#[tokio::test]
async fn all_devices_with_access_see_one_list_and_a_guest_sees_nothing() {
    let (_, a, b, c) = three().await;
    let (id_a, id_b) = (a.id().await, b.id().await);
    a.write("notes/secret-plan.txt", "one");
    b.write("from-b.txt", "b");
    println!("[Step 1/5] names come by themselves, content on request");
    let e = b
        .until("notes/secret-plan.txt", "listed", |e| {
            e["on"] == json!([id_a])
        })
        .await;
    assert_eq!((&e["here"], &e["size"]), (&json!(false), &json!(3)));
    a.until("from-b.txt", "listed", |e| e["on"] == json!([id_b]))
        .await;
    assert_eq!(b.text("notes/secret-plan.txt"), None);
    assert_eq!(b.get("notes/secret-plan.txt").await["state"], "done");
    assert_eq!(b.text("notes/secret-plan.txt").as_deref(), Some("one"));

    println!("[Step 2/5] an edit, and the version before");
    b.write("notes/secret-plan.txt", "two!");
    a.until("notes/secret-plan.txt", "changed", |e| e["size"] == 4)
        .await;
    let uri = format!("{LIST}/versions?path=notes/secret-plan.txt");
    let v = a.ok("GET", &uri, None).await;
    assert_eq!(
        (&v[0]["device"], &v[1]["device"]),
        (&json!("beta"), &json!("alpha"))
    );
    let back = json!({"versions": [v[1]["version"]], "onto": {"path": "notes/secret-plan.txt", "version": v[0]["version"]}});
    a.ok("POST", &format!("{LIST}/restore"), Some(back.clone()))
        .await;
    b.until("notes/secret-plan.txt", "back", |e| e["size"] == 3)
        .await;
    let (s, _) = a.json("POST", &format!("{LIST}/restore"), Some(back)).await;
    assert_eq!(s, StatusCode::CONFLICT);

    println!("[Step 3/5] moved with its folder, and deleted everywhere");
    let to = json!({"path": "notes", "to": "papers"});
    b.ok("POST", &format!("{LIST}/rename"), Some(to)).await;
    a.until("papers/secret-plan.txt", "moved", |e| !e.is_null())
        .await;
    a.ok("DELETE", &format!("{LIST}?path=papers"), None).await;
    b.until("papers/secret-plan.txt", "gone", Value::is_null)
        .await;
    let l = b.ok("GET", &format!("{LIST}/deleted"), None).await;
    assert_eq!(
        (&l[0]["path"], &l[0]["device"]),
        (&json!("papers/secret-plan.txt"), &json!("alpha"))
    );
    let all = json!({"versions": l[0]["versions"]});
    b.ok("POST", &format!("{LIST}/restore"), Some(all)).await;
    a.until("papers/secret-plan.txt", "restored", |e| !e.is_null())
        .await;

    println!("[Step 4/5] the guest c knows nothing of all that");
    assert_eq!(c.ok("GET", LIST, None).await["entries"], json!([]));
    assert!(!contains(c.dir.path(), "secret-plan"));

    println!("[Step 5/5] and c's own Private files are its own");
    c.write("mine-only.txt", "c");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    for n in [&a, &b] {
        assert_eq!(n.entry("mine-only.txt").await, Value::Null);
    }
}

/// Asks `at` through the tunnel exactly as a device does, past this device's own checks.
async fn forward(n: &N, at: &str, method: &str, rest: &str, body: Value) -> StatusCode {
    let body = (method == "POST").then_some(body);
    let uri = format!("/api/nodes/{at}/{rest}");
    n.json(method, &uri, body).await.0
}

#[tokio::test]
async fn a_guest_is_refused_at_every_route_with_storage_or_without() {
    let (_, a, _b, c) = three().await;
    let (id_a, id_c) = (a.id().await, c.id().await);
    let k = a.phrase().await;
    a.write("secret-name.txt", "secret-text");
    let hash = octo_core::files::private::content_hash(b"secret-text");
    let id = k.id_of(&hash);
    let since = json!({"since": octo_core::files::space::Since::default()});
    let ask = json!({"id": id, "rev": 0});
    let routes = [
        ("POST", "private-sync/changes".to_string(), since),
        (
            "POST",
            "private-sync/confirm".into(),
            json!({"node": id_c, "hash": hash, "seq": 1, "refs": [], "rev": 1, "storage_only": false}),
        ),
        ("GET", "private-sync/room".into(), Value::Null),
        ("GET", format!("private-sync/blob/{hash}"), Value::Null),
        ("GET", "sync/private-store/state".into(), Value::Null),
        ("GET", "sync/private-store/space".into(), Value::Null),
        (
            "GET",
            format!("sync/private-store/records/{id_a}"),
            Value::Null,
        ),
        ("GET", format!("sync/private-store/blob/{id}"), Value::Null),
        ("POST", "sync/private-store/confirm".into(), ask),
        (
            "POST",
            "sync/private-store/purge".into(),
            json!({"what": [], "seen": 0}),
        ),
        (
            "POST",
            "sync/private-store/forget".into(),
            json!({"node": "x", "seen": 0}),
        ),
        ("DELETE", "sync/private-store/stored".into(), Value::Null),
        ("GET", "files/private".into(), Value::Null),
        (
            "GET",
            "files/private/content?path=secret-name.txt".into(),
            Value::Null,
        ),
        (
            "POST",
            "files/private/fetch".into(),
            json!({"path": "secret-name.txt"}),
        ),
        ("GET", "spaces/private".into(), Value::Null),
        ("GET", "spaces/private/deleted".into(), Value::Null),
        ("GET", format!("storage/{id_c}"), Value::Null),
    ];
    for stores in [false, true] {
        println!("[Step] c stores: {stores}");
        if stores {
            a.stores(&id_c, true).await;
            a.full(&id_c, 11).await;
        }
        for (method, rest, body) in &routes {
            let s = forward(&c, &id_a, method, rest, body.clone()).await;
            let refused = [StatusCode::FORBIDDEN, StatusCode::CONFLICT];
            assert!(refused.contains(&s), "{method} {rest}: {s}");
        }
        let get = json!({"space": "private", "path": "secret-name.txt", "from": [id_a]});
        let (s, _) = c.json("POST", "/api/files/fetch", Some(get)).await;
        assert_eq!(s, StatusCode::FORBIDDEN);
        let (s, v) = c.json("GET", &format!("/api/storage/{id_a}"), None).await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{v}");
        // no names, no content, no key; the hash would tell which file it is
        for secret in ["secret-name", "secret-text", hash.as_str()] {
            assert!(!contains(c.dir.path(), secret), "{secret}");
        }
        assert_eq!(c.ok("GET", "/api/recovery", None).await["key"], Value::Null);
        assert_eq!(c.ok("GET", LIST, None).await["entries"], json!([]));
    }
}

#[tokio::test]
async fn a_file_reaches_a_device_through_storage_when_its_maker_is_off() {
    let (_, a, b, c) = three().await;
    let (id_a, id_c) = (a.id().await, c.id().await);
    let k = a.phrase().await;
    a.stores(&id_c, true).await;
    b.storage(&id_c, "on", |v| v["on"] == true).await;
    b.has_key_of(&a).await;
    let dir_b = stop(b);
    a.write("photo.txt", "taken on the phone");
    a.full(&id_c, 18).await;
    a.until("photo.txt", "stored", |e| {
        e["on"].as_array().is_some_and(|l| l.len() == 2)
    })
    .await;
    let id = id_of(&k, "taken on the phone");
    assert!(c.kept().state.contents().contains(&id));
    println!("[Step 1/2] a off, b back: only c has it");
    drop(stop(a));
    let url = c.ok("GET", "/api/settings", None).await["relay_url"].clone();
    let b = start_in(url.as_str().unwrap(), "beta", opts(), dir_b).await;
    b.until("photo.txt", "listed", |e| {
        e["on"] == json!([id_a, id_c]) || e["on"] == json!([id_c, id_a])
    })
    .await;
    assert_eq!(b.get("photo.txt").await["state"], "done");
    assert_eq!(b.text("photo.txt").as_deref(), Some("taken on the phone"));
    println!("[Step 2/2] b removes its copy: c confirms that it has it");
    let r = b
        .ok(
            "POST",
            &format!("{LIST}/remove"),
            Some(json!({"path": "photo.txt"})),
        )
        .await;
    assert_eq!(r["kept"], 0, "{r}");
    assert_eq!(b.text("photo.txt"), None);
    assert_eq!(b.get("photo.txt").await["state"], "done");
}

#[tokio::test]
async fn the_last_copy_stays() {
    let (_, a, b, _c) = three().await;
    a.write("only.txt", "only");
    b.until("only.txt", "listed", |e| !e.is_null()).await;
    let r = a
        .ok(
            "POST",
            &format!("{LIST}/remove"),
            Some(json!({"path": "only.txt"})),
        )
        .await;
    assert_eq!(r["kept"], 1, "{r}");
    assert_eq!(a.text("only.txt").as_deref(), Some("only"));
}

#[tokio::test]
async fn what_only_one_storage_device_has_is_passed_on_to_the_other() {
    let (url, a, b, c) = three().await;
    let d = start_with(&url, "delta", opts()).await;
    pair(&a, &d, false).await;
    let (id_a, id_c, id_d) = (a.id().await, c.id().await, d.id().await);
    a.phrase().await;
    a.stores(&id_c, true).await;
    a.stores(&id_d, true).await;
    b.storage(&id_d, "on", |v| v["on"] == true).await;
    b.has_key_of(&a).await;
    a.write("first.txt", "first");
    a.full(&id_c, 5).await;
    a.full(&id_d, 5).await;
    println!("[Step 1/3] d is off while a adds a file, then a goes");
    let dir_d = stop(d);
    a.write("second.txt", "second");
    a.full(&id_c, 11).await;
    b.until("second.txt", "stored", |e| {
        e["on"].to_string().contains(&id_c)
    })
    .await;
    let dir_a = stop(a);
    println!("[Step 2/3] d is back: b, without the file, passes it on");
    online(&b, &id_a, false).await;
    let d = start_in(&url, "delta", opts(), dir_d).await;
    b.full(&id_d, 11).await;
    assert_eq!(b.text("second.txt"), None);
    println!("[Step 3/3] c goes: d is enough");
    let _c = stop(c);
    online(&b, &id_c, false).await;
    assert_eq!(b.get("second.txt").await["state"], "done");
    assert_eq!(b.text("second.txt").as_deref(), Some("second"));
    drop((d, dir_a));
}

/// Others stop counting on a device that lost access and stores nothing, with a phrase or not.
#[tokio::test]
async fn a_device_that_lost_access_has_nothing_for_the_others() {
    for phrase in [true, false] {
        let (_, a, b, c) = three().await;
        let id_c = c.id().await;
        if phrase {
            a.phrase().await;
        }
        a.access(&id_c, "full").await;
        c.is_guest(false).await;
        c.write("by-c.txt", "by c");
        for n in [&a, &b] {
            n.until("by-c.txt", "on c", |e| e["on"].to_string().contains(&id_c))
                .await;
        }
        a.access(&id_c, "public").await;
        c.is_guest(true).await;
        for n in [&a, &b] {
            n.until("by-c.txt", "on nobody", |e| {
                !e["on"].to_string().contains(&id_c)
            })
            .await;
        }
        assert_eq!(c.text("by-c.txt").as_deref(), Some("by c"));
        assert!(!c.sealed().exists());
    }
}

/// Get goes on to the next holder, and the storage device gets the content again.
#[tokio::test]
async fn a_damaged_copy_is_replaced() {
    let (url, a, b, c) = three().await;
    let (id_a, id_c) = (a.id().await, c.id().await);
    let k = a.phrase().await;
    a.stores(&id_c, true).await;
    b.has_key_of(&a).await;
    a.write("f.txt", "fine");
    a.write("g.txt", "good");
    a.full(&id_c, 8).await;
    let mut damaged = vec![];
    for (p, text) in [("f.txt", "fine"), ("g.txt", "good")] {
        b.until(p, "on both", |e| {
            e["on"].as_array().is_some_and(|l| l.len() == 2)
        })
        .await;
        let at = c.sealed().join("blobs").join(id_of(&k, text));
        let mut bytes = std::fs::read(&at).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&at, &bytes).unwrap();
        damaged.push((at, bytes));
    }
    println!("[Step 1/2] whichever is asked first, the good copy arrives");
    assert_eq!(b.get("f.txt").await["state"], "done");
    assert_eq!(b.text("f.txt").as_deref(), Some("fine"));
    println!("[Step 2/2] only the damaged one can be asked: it is sent there again");
    let dir = stop(a);
    online(&b, &id_a, false).await;
    assert_eq!(b.get("g.txt").await["state"], "failed");
    assert!(!c.kept().state.contents().contains(&id_of(&k, "good")));
    let _a = start_in(&url, "alpha", opts(), dir).await;
    let (at, bytes) = &damaged[1];
    for _ in 0..400 {
        // sealed anew: never the same bytes
        let new = std::fs::read(at).is_ok_and(|b| b != *bytes);
        if new && c.kept().state.contents().contains(&id_of(&k, "good")) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the damaged content was never replaced");
}

/// Its records there are above its own: it goes on above them.
#[tokio::test]
async fn a_device_restored_from_a_copy_is_heard_again() {
    let (url, a, b, c) = three().await;
    let (id_a, id_c) = (a.id().await, c.id().await);
    let k = a.phrase().await;
    a.stores(&id_c, true).await;
    b.has_key_of(&a).await;
    a.write("one.txt", "one");
    a.full(&id_c, 3).await;
    let (rev, r) = a.hub.files().private().unwrap().records();
    let dir_a = stop(a);
    let dir_c = stop(c);
    let s = SealedStore::new(&dir_c.path().join("private-store"), &id_c);
    let f = dir_a.path().join("keys/node.key");
    let key = octo_net::identity::NodeKey::load_or_create(&f).unwrap();
    let rev = rev + 100_000_000;
    let sealed = k.seal_records(&id_a, rev, &r, &|m| key.sign(m)).unwrap();
    s.put_records(&id_a, rev, &mut &sealed[..], sealed.len() as u64)
        .unwrap()
        .unwrap();
    let c = start_in(&url, "gamma", opts(), dir_c).await;
    let a = start_in(&url, "alpha", opts(), dir_a).await;
    a.write("two.txt", "two");
    a.full(&id_c, 6).await;
    for _ in 0..400 {
        if c.kept().state.records()[&id_a].rev > rev {
            drop(b);
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no newer records of a");
}

/// It hears of the others only through a storage device, and takes their edits and deletions.
#[tokio::test]
async fn a_device_back_by_the_phrase_reads_everything_from_storage() {
    let (url, a, b, c) = three().await;
    let id_c = c.id().await;
    let v = a.ok("POST", "/api/recovery/phrase/draft", None).await;
    let words = words(&v);
    a.ok(
        "POST",
        "/api/recovery/phrase",
        Some(json!({"words": words})),
    )
    .await;
    a.stores(&id_c, true).await;
    b.has_key_of(&a).await;
    a.write("edited.txt", "old");
    a.write("back.txt", "back");
    a.write("gone.txt", "gone");
    b.until("edited.txt", "listed", |e| !e.is_null()).await;
    b.write("edited.txt", "newer");
    let uri = format!("{LIST}?path=gone.txt");
    a.ok("DELETE", &uri, None).await;
    a.ok("DELETE", &format!("{LIST}?path=back.txt"), None).await;
    let del = a.ok("GET", &format!("{LIST}/deleted"), None).await;
    let l = del.as_array().unwrap().iter();
    let back = l.clone().find(|d| d["path"] == "back.txt").unwrap();
    let r = json!({"versions": back["versions"]});
    a.ok("POST", &format!("{LIST}/restore"), Some(r)).await;
    // both wrote their last records there
    for n in [&a, &b] {
        n.until("edited.txt", "the new one", |e| e["size"] == 5)
            .await;
        n.until("gone.txt", "deleted", Value::is_null).await;
        n.until("back.txt", "back", |e| !e.is_null()).await;
    }
    for n in [&a, &b] {
        let id = n.id().await;
        for i in 0.. {
            let rev = n.hub.files().private().unwrap().records().0;
            let kept = c.kept().state;
            if kept.records().get(&id).is_some_and(|r| r.rev == rev) {
                break;
            }
            assert!(i < 400, "records of {id} never came");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    println!("[Step 1/2] a and b are off; d gets in through c");
    let _dirs = (stop(a), stop(b));
    let d = start_with(&url, "delta", opts()).await;
    let join = json!({"relay_url": url, "words": words, "name": "delta"});
    d.ok("POST", "/api/recovery/join", Some(join)).await;
    println!("[Step 2/2] its list is theirs");
    d.until("edited.txt", "the new one", |e| e["size"] == 5)
        .await;
    d.until("back.txt", "listed", |e| !e.is_null()).await;
    assert_eq!(d.entry("gone.txt").await, Value::Null);
    assert_eq!(d.get("edited.txt").await["state"], "done");
    assert_eq!(d.text("edited.txt").as_deref(), Some("newer"));
}

/// Two storage devices; one that is spoiled must not spoil the other.
#[tokio::test]
async fn spoiled_content_is_not_passed_on() {
    let (url, a, b, c) = three().await;
    let d = start_with(&url, "delta", opts()).await;
    pair(&a, &d, false).await;
    let (id_a, id_c, id_d) = (a.id().await, c.id().await, d.id().await);
    let k = a.phrase().await;
    a.stores(&id_c, true).await;
    a.stores(&id_d, true).await;
    b.storage(&id_d, "on", |v| v["on"] == true).await;
    b.has_key_of(&a).await;
    let dir_d = stop(d);
    a.write("bad.txt", "spoiled");
    a.write("good.txt", "good");
    a.full(&id_c, 11).await;
    for p in ["bad.txt", "good.txt"] {
        b.until(p, "stored", |e| e["on"].to_string().contains(&id_c))
            .await;
    }
    let dir_a = stop(a);
    online(&b, &id_a, false).await;
    let bad = c.sealed().join("blobs").join(id_of(&k, "spoiled"));
    let mut bytes = std::fs::read(&bad).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&bad, bytes).unwrap();
    let d = start_in(&url, "delta", opts(), dir_d).await;
    b.storage(&id_d, "the good one there", |v| v["done"] == 4)
        .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!d.kept().state.contents().contains(&id_of(&k, "spoiled")));
    println!("[Extra] its maker is back: d gets it from there");
    let _a = start_in(&url, "alpha", opts(), dir_a).await;
    b.full(&id_d, 11).await;
}

/// `c` had access once, so it can still seal; it is a storage device without access now.
#[tokio::test]
async fn a_device_that_lost_access_deletes_nothing() {
    let (url, a, b, c) = three().await;
    let (id_a, id_c) = (a.id().await, c.id().await);
    let k = a.phrase().await;
    a.write("n.txt", "note");
    a.stores(&id_c, true).await;
    a.access(&id_c, "full").await;
    c.until("n.txt", "listed", |e| !e.is_null()).await;
    a.access(&id_c, "public").await;
    c.is_guest(true).await;
    b.has_key_of(&a).await;
    a.full(&id_c, 4).await;
    println!("[Step 1/2] its store gets records that delete everything, as if by a and by c");
    let dir = stop(c);
    let s = SealedStore::new(&dir.path().join("private-store"), &id_c);
    let mut r = a.hub.files().private().unwrap().records().1;
    for e in r.entries.values_mut() {
        let last = e.versions.last().unwrap().ver.clone();
        let at = octo_core::files::engine::Ver {
            ts: last.ts + 1,
            by: id_c.clone(),
        };
        e.deletions.push(octo_core::files::engine::Deletion {
            at,
            seen: [last].into(),
        });
    }
    let key =
        octo_net::identity::NodeKey::load_or_create(&dir.path().join("keys/node.key")).unwrap();
    for (node, up) in [(&id_a, 1_000_000), (&id_c, 1_000_000)] {
        let rev = s.revisions().unwrap().get(node).copied().unwrap_or(0) + up;
        let b = k.seal_records(node, rev, &r, &|m| key.sign(m)).unwrap();
        s.put_records(node, rev, &mut &b[..], b.len() as u64)
            .unwrap()
            .unwrap();
    }
    drop(s);
    println!("[Step 2/2] nobody takes them");
    let _c = start_in(&url, "gamma", opts(), dir).await;
    online(&b, &id_c, true).await;
    a.write("later.txt", "later");
    a.full(&id_c, 9).await;
    b.until("later.txt", "listed", |e| !e.is_null()).await;
    for n in [&a, &b] {
        assert!(!n.entry("n.txt").await.is_null());
        let gone = n.ok("GET", &format!("{LIST}/deleted"), None).await;
        assert_eq!(gone, json!([]));
    }
}

#[tokio::test]
async fn a_storage_device_with_access_keeps_everything_itself() {
    let (_, a, b, _c) = three().await;
    let id_b = b.id().await;
    a.phrase().await;
    a.write("x.txt", "x");
    a.stores(&id_b, true).await;
    a.full(&id_b, 1).await;
    b.until("x.txt", "here", |e| e["here"] == true).await;
    assert!(!b.sealed().exists());
    // removed from a, it stays in storage
    let r = a
        .ok(
            "POST",
            &format!("{LIST}/remove"),
            Some(json!({"path": "x.txt"})),
        )
        .await;
    assert_eq!(r["kept"], 0);
    b.until("x.txt", "only there", |e| e["on"] == json!([id_b]))
        .await;
}

#[tokio::test]
async fn a_storage_device_gets_access_and_loses_it_again() {
    let (_, a, b, c) = three().await;
    let id_c = c.id().await;
    a.phrase().await;
    a.stores(&id_c, true).await;
    a.write("only-there.txt", "sealed first");
    a.full(&id_c, 12).await;
    let r = a
        .ok(
            "POST",
            &format!("{LIST}/remove"),
            Some(json!({"path": "only-there.txt"})),
        )
        .await;
    assert_eq!(
        (r["kept"].clone(), a.text("only-there.txt")),
        (json!(0), None)
    );

    println!("[Step 1/3] with access the only copy becomes c's own file");
    a.access(&id_c, "full").await;
    c.until("only-there.txt", "here", |e| e["here"] == true)
        .await;
    assert_eq!(c.text("only-there.txt").as_deref(), Some("sealed first"));
    for _ in 0..200 {
        if !c.sealed().exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(!c.sealed().exists());
    c.write("made-on-c.txt", "by c");
    a.until("made-on-c.txt", "listed", |e| !e.is_null()).await;

    println!("[Step 2/3] without it the others still get everything from c, sealed");
    a.access(&id_c, "public").await;
    c.is_guest(true).await;
    a.full(&id_c, 16).await;
    assert_eq!(c.ok("GET", "/api/recovery", None).await["key"], Value::Null);
    assert_eq!(a.get("only-there.txt").await["state"], "done");
    assert_eq!(b.get("made-on-c.txt").await["state"], "done");
    assert_eq!(b.text("made-on-c.txt").as_deref(), Some("by c"));

    println!("[Step 3/3] c keeps its files, and learns nothing new");
    assert_eq!(c.text("made-on-c.txt").as_deref(), Some("by c"));
    a.write("after.txt", "after");
    a.full(&id_c, 21).await;
    assert_eq!(c.entry("after.txt").await, Value::Null);
    assert!(!contains(&c.sealed(), "after"));
}

#[tokio::test]
async fn a_device_taken_out_of_private_hears_nothing_more() {
    let (_, a, b, _c) = three().await;
    let id_b = b.id().await;
    a.write("known.txt", "k");
    a.write("got.txt", "g");
    assert_eq!(b.get("got.txt").await["state"], "done");
    b.until("known.txt", "listed", |e| !e.is_null()).await;
    a.access(&id_b, "public").await;
    b.is_guest(true).await;
    b.until("known.txt", "forgotten", Value::is_null).await;
    assert_eq!(b.text("got.txt").as_deref(), Some("g"));
    a.write("later.txt", "l");
    b.write("mine.txt", "m");
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(b.entry("later.txt").await, Value::Null);
    assert_eq!(a.entry("mine.txt").await, Value::Null);
    println!("[Extra] let in again it has the common list again, with what it made");
    a.access(&id_b, "full").await;
    b.until("later.txt", "listed", |e| !e.is_null()).await;
    a.until("mine.txt", "listed", |e| !e.is_null()).await;
}

fn times(n: &N) -> Vec<(String, std::time::SystemTime)> {
    let Ok(rd) = std::fs::read_dir(n.sealed().join("blobs")) else {
        return vec![];
    };
    let name = |e: &std::fs::DirEntry| e.file_name().to_string_lossy().into_owned();
    let all = rd.flatten().filter(|e| !name(e).ends_with(".part"));
    let mut out: Vec<_> = all
        .filter_map(|e| Some((name(&e), e.metadata().ok()?.modified().ok()?)))
        .collect();
    out.sort();
    out
}

#[tokio::test]
async fn a_cut_upload_goes_on_with_what_is_missing() {
    let (url, a, _b, c) = three().await;
    let id_c = c.id().await;
    a.phrase().await;
    for i in 0..40 {
        a.write(&format!("f{i:02}"), &format!("{i:02}").repeat(200_000));
    }
    a.stores(&id_c, true).await;
    let mut held = vec![];
    for _ in 0..4000 {
        held = times(&c);
        if held.len() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(held.len() >= 3 && held.len() < 40, "{}", held.len());
    let dir = stop(c);
    let v = a
        .storage(&id_c, "waiting", |v| v["waits"] == "offline")
        .await;
    assert_eq!((&v["reachable"], &v["on"]), (&json!(false), &json!(true)));
    assert_eq!(v["total"], json!(40 * 400_000));
    let c = start_in(&url, "gamma", opts(), dir).await;
    let v = a.full(&id_c, 40 * 400_000).await;
    assert_eq!(v["waits"], Value::Null);
    let after = times(&c);
    assert_eq!(after.len(), 40);
    // the state may have missed the one that was just written
    let again = held.iter().filter(|b| !after.contains(b)).count();
    assert!(again <= 3, "{again} sent again");
}

#[tokio::test]
async fn a_full_disk_is_told_and_the_upload_goes_on_when_there_is_room() {
    let (url, a, _b, c) = three().await;
    let id_c = c.id().await;
    a.phrase().await;
    a.write("big", "x");
    let full = NodeOpts {
        storage_reserve: u64::MAX,
        ..opts()
    };
    let c = start_in(&url, "gamma", full, stop(c)).await;
    a.stores(&id_c, true).await;
    a.storage(&id_c, "without room", |v| v["waits"] == "no_space")
        .await;
    assert_eq!(times(&c), vec![]);
    let c = start_in(&url, "gamma", opts(), stop(c)).await;
    let v = a.full(&id_c, 1).await;
    assert!(v["used"].as_u64().unwrap() > 0 && v["free"].as_u64().unwrap() > 0);
    drop(c);
}

#[tokio::test]
async fn lost_and_spoiled_content() {
    let (url, a, b, c) = three().await;
    let id_c = c.id().await;
    let k = a.phrase().await;
    a.stores(&id_c, true).await;
    a.write("one.txt", "one");
    a.write("two.txt", "two");
    a.full(&id_c, 6).await;
    println!("[Step 1/3] a file is lost there: it is sent again");
    let one = c.sealed().join("blobs").join(id_of(&k, "one"));
    let dir = stop(c);
    std::fs::remove_file(&one).unwrap();
    let c = start_in(&url, "gamma", opts(), dir).await;
    for _ in 0..400 {
        if one.is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(one.is_file());
    println!("[Step 2/3] everything is lost: the same");
    let dir = stop(c);
    std::fs::remove_dir_all(dir.path().join("private-store")).unwrap();
    let c = start_in(&url, "gamma", opts(), dir).await;
    for _ in 0..400 {
        if times(&c).len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(times(&c).len(), 2);
    println!("[Step 3/3] changed or swapped content never arrives");
    let two = c.sealed().join("blobs").join(id_of(&k, "two"));
    b.until("one.txt", "listed", |e| !e.is_null()).await;
    b.until("two.txt", "listed", |e| !e.is_null()).await;
    drop(stop(a));
    std::fs::copy(&one, &two).unwrap();
    let mut bytes = std::fs::read(&one).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(&one, bytes).unwrap();
    for p in ["one.txt", "two.txt"] {
        assert_eq!(b.get(p).await["state"], "failed");
        assert_eq!(b.text(p), None);
    }
}

#[tokio::test]
async fn under_a_new_phrase_everything_is_sealed_again() {
    let (_, a, b, c) = three().await;
    let id_c = c.id().await;
    let old = a.phrase().await;
    a.stores(&id_c, true).await;
    a.write("n.txt", "note");
    a.full(&id_c, 4).await;
    let v = a.ok("POST", "/api/recovery/phrase/draft", None).await;
    let words = words(&v);
    a.ok(
        "POST",
        "/api/recovery/phrase/replace",
        Some(json!({"words": words})),
    )
    .await;
    let new = keys(&words);
    let id = id_of(&new, "note");
    for _ in 0..400 {
        if c.kept().state.contents().contains(&id) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let blob = std::fs::File::open(c.sealed().join("blobs").join(&id)).unwrap();
    let mut plain = String::new();
    let mut r = new.open(&id, blob).unwrap();
    std::io::Read::read_to_string(&mut r, &mut plain).unwrap();
    assert_eq!(plain, "note");
    let id_a = a.id().await;
    let opens = |k: &SealKeys| {
        let r = c.records_of(&id_a);
        r.is_some_and(|(rev, r)| k.open_records(&id_a, rev, &r, &|_, _, _| true).is_ok())
    };
    for _ in 0..400 {
        if opens(&new) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(opens(&new) && !opens(&old));
    println!("[Extra] and the other device reads what comes after");
    b.write("b.txt", "b");
    a.full(&id_c, 5).await;
}

#[tokio::test]
async fn stored_files_are_deleted_only_when_asked_or_over() {
    let (_, a, b, c) = three().await;
    let (id_b, id_c) = (b.id().await, c.id().await);
    let k = a.phrase().await;
    a.stores(&id_c, true).await;
    a.write("kept.txt", "kept");
    a.write("over.txt", "over");
    a.full(&id_c, 8).await;
    println!("[Step 1/4] a deleted file stays for its period, then it goes from c, too");
    a.ok("DELETE", &format!("{LIST}?path=over.txt"), None).await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let over = id_of(&k, "over");
    assert!(c.kept().state.contents().contains(&over));
    let days = json!({"days": 0});
    a.ok("PUT", "/api/public/period", Some(days)).await;
    for _ in 0..600 {
        if !c.kept().state.contents().contains(&over) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let left: Vec<String> = c.kept().state.contents().iter().cloned().collect();
    assert_eq!(left, [id_of(&k, "kept")]);

    println!("[Step 2/4] not while c stores");
    let uri = format!("/api/storage/{id_c}");
    for n in [&a, &c] {
        assert_eq!(n.json("DELETE", &uri, None).await.0, StatusCode::CONFLICT);
    }
    println!("[Step 3/4] not by a device without access; off, everything stays");
    a.stores(&id_c, false).await;
    a.access(&id_b, "public").await;
    b.is_guest(true).await;
    assert_eq!(b.json("DELETE", &uri, None).await.0, StatusCode::FORBIDDEN);
    a.storage(&id_c, "off", |v| v["on"] == false && v["reachable"] == true)
        .await;
    a.write("not-sent.txt", "no");
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(times(&c).len(), 1);
    println!("[Step 4/4] asked by a: gone");
    a.ok("DELETE", &uri, None).await;
    assert!(!c.sealed().exists());
}

#[tokio::test]
async fn storage_turned_off_still_has_its_files_until_they_are_deleted() {
    let (_, a, b, c) = three().await;
    let (id_b, id_c) = (b.id().await, c.id().await);
    a.phrase().await;
    b.has_key_of(&a).await;
    a.stores(&id_c, true).await;
    a.write("only.txt", "only there");
    a.write("both.txt", "both");
    a.write("old.txt", "first");
    a.full(&id_c, 19).await;
    a.write("old.txt", "second");
    a.full(&id_c, 25).await;
    let remove = json!({"path": "only.txt"});
    a.ok("POST", &format!("{LIST}/remove"), Some(remove)).await;
    assert_eq!(a.text("only.txt"), None);

    println!("[Step 1/3] off: the file stays in the list of both, and can be fetched");
    a.stores(&id_c, false).await;
    b.storage(&id_c, "off", |v| v["on"] == false).await;
    for n in [&a, &b] {
        n.until("only.txt", "there", |e| e["on"] == json!([id_c]))
            .await;
    }
    let only = format!("/api/storage/{id_c}/only");
    let v = a.ok("GET", &only, None).await;
    assert_eq!(v["files"], 1, "{v}");
    assert_eq!(v["bytes"], 10, "{v}");
    assert_eq!(b.get("only.txt").await["state"], "done");
    a.until("only.txt", "on b, too", |e| {
        e["on"].to_string().contains(&id_b)
    })
    .await;
    assert_eq!(a.ok("GET", &only, None).await["files"], 0);

    println!("[Step 2/3] deleted there: no list names c any more");
    a.ok("DELETE", &format!("/api/storage/{id_c}"), None).await;
    for n in [&a, &b] {
        n.until("both.txt", "not on c", |e| {
            !e["on"].to_string().contains(&id_c)
        })
        .await;
    }

    println!("[Step 3/3] on again: everything is sent anew");
    a.stores(&id_c, true).await;
    a.storage(&id_c, "full", |v| v["done"] == v["total"] && v["done"] != 0)
        .await;
}

#[tokio::test]
async fn a_chat_device_fetches_an_attachment_itself() {
    let (_, a, b, c) = three().await;
    let (id_b, id_c) = (b.id().await, c.id().await);
    a.write("spec.txt", "spec");
    b.until("spec.txt", "listed", |e| !e.is_null()).await;
    let what = json!({"path": "spec.txt", "from": [a.id().await]});
    let at = |id: &str| format!("/api/nodes/{id}/files/private/fetch");
    // the guest may not make b fetch it, and does not fetch it itself
    let (s, _) = c.json("POST", &at(&id_b), Some(what.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _) = a.json("POST", &at(&id_c), Some(what.clone())).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    a.ok("POST", &at(&id_b), Some(what)).await;
    assert_eq!(b.text("spec.txt").as_deref(), Some("spec"));
    let (s, _) = a
        .json("POST", &at(&id_b), Some(json!({"path": "nothing.txt"})))
        .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn the_store_of_an_older_octo_is_left_alone() {
    let url = relay().await;
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("vault").join("owner").join("blobs");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("b"), b"sealed by an older version").unwrap();
    std::fs::write(dir.path().join("vault-uploads.json"), b"{}").unwrap();
    let a = start_in(&url, "alpha", opts(), dir).await;
    a.write("x", "x");
    let id = a.id().await;
    a.ok("DELETE", &format!("/api/storage/{id}"), None).await;
    let dir = stop(a);
    let left = std::fs::read(dir.path().join("vault/owner/blobs/b")).unwrap();
    assert_eq!(left, b"sealed by an older version");
}

#[tokio::test]
async fn a_large_file_goes_through_storage() {
    let (_, a, b, c) = three().await;
    let id_c = c.id().await;
    a.phrase().await;
    a.stores(&id_c, true).await;
    b.storage(&id_c, "on", |v| v["on"] == true).await;
    b.has_key_of(&a).await;
    let big = "0123456789abcdef".repeat(60 << 16); // over every limit of a request body
    a.write("big.bin", &big);
    a.full(&id_c, big.len() as u64).await;
    b.until("big.bin", "stored", |e| e["on"].to_string().contains(&id_c))
        .await;
    drop(stop(a));
    assert_eq!(b.get("big.bin").await["state"], "done");
    assert!(b.text("big.bin").as_deref() == Some(&big));
}

#[tokio::test]
async fn with_auto_sync_everything_comes_but_what_was_removed() {
    let (_, a, b, c) = three().await;
    let sync = |on: bool| Some(json!({"private_sync": on}));
    a.write("before.txt", "before");
    let v = b.ok("GET", "/api/settings", None).await;
    assert_eq!(v["private_sync"], false, "off by default");
    b.until("before.txt", "listed", |e| !e.is_null()).await;
    println!("[Step 1/4] on: what is there and what is new comes by itself");
    let v = b.ok("PATCH", "/api/settings", sync(true)).await;
    assert_eq!(
        (&v["private_sync"], &v["public_sync"]),
        (&json!(true), &json!(false))
    );
    // a guest gets nothing from the same setting
    c.ok("PATCH", "/api/settings", sync(true)).await;
    b.until("before.txt", "here", |e| e["here"] == true).await;
    a.write("after.txt", "after");
    b.until("after.txt", "here", |e| e["here"] == true).await;
    println!("[Step 2/4] what the user removes here does not come back");
    let r = json!({"path": "after.txt"});
    let r = b.ok("POST", &format!("{LIST}/remove"), Some(r)).await;
    assert_eq!(r["kept"], 0);
    a.write("third.txt", "third");
    b.until("third.txt", "here", |e| e["here"] == true).await;
    assert_eq!(b.entry("after.txt").await["here"], false);
    // nor its next version
    a.write("after.txt", "after, edited");
    a.write("fourth.txt", "fourth");
    b.until("fourth.txt", "here", |e| e["here"] == true).await;
    assert_eq!(b.entry("after.txt").await["here"], false);
    println!("[Step 3/4] off: new files stay where they are, the others stay here");
    b.ok("PATCH", "/api/settings", sync(false)).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    a.write("fifth.txt", "fifth");
    b.until("fifth.txt", "listed", |e| !e.is_null()).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(b.entry("fifth.txt").await["here"], false);
    println!("[Step 4/4] c, without access, has nothing");
    let l = c.ok("GET", LIST, None).await;
    assert_eq!(l["entries"], json!([]));
    assert_eq!(l["no_space"], false);
}

/// The files on their way stop, and nothing that came is hidden.
#[tokio::test]
async fn auto_sync_turned_off_in_the_middle_stops() {
    let (_, a, b, _c) = three().await;
    let text = "x".repeat(400_000);
    for i in 0..60 {
        a.write(&format!("f{i:02}.txt"), &format!("{i:02}{text}"));
    }
    b.until("f59.txt", "listed", |e| !e.is_null()).await;
    let sync = |on: bool| Some(json!({"private_sync": on}));
    b.ok("PATCH", "/api/settings", sync(true)).await;
    let blobs = b.dir.path().join("private/space/blobs");
    let count = || {
        let l = std::fs::read_dir(&blobs).into_iter().flatten().flatten();
        l.filter(|e| e.path().extension().is_none()).count()
    };
    for _ in 0..600 {
        if count() >= 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    b.ok("PATCH", "/api/settings", sync(false)).await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let here = async || {
        let v = b.ok("GET", LIST, None).await;
        let l = v["entries"].as_array().unwrap().clone();
        l.iter().filter(|e| e["here"] == true).count()
    };
    let n = here().await;
    assert!((1..60).contains(&n), "{n}");
    assert_eq!(count(), n, "everything on the disk is in the list");
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(here().await, n);
}
