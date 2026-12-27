//! `octo-server --version`, `status` and `join`: what an installer runs on a server over SSH.
//! Real processes: a relay, a device in a network and a new one.
#![cfg(unix)]
use octo_server::local::Local;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::Duration;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_octo-server"))
}

/// A running server, killed when the test ends.
struct Proc {
    child: Child,
    /// What it printed after the wanted text on its first line.
    said: String,
    _out: BufReader<ChildStdout>,
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(cmd: &mut Command, says: &str) -> Proc {
    let mut child = cmd.stdout(Stdio::piped()).spawn().unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    out.read_line(&mut line).unwrap();
    let said = line
        .trim()
        .strip_prefix(says)
        .unwrap_or_else(|| panic!("{line}"));
    Proc {
        said: said.to_owned(),
        child,
        _out: out,
    }
}

struct Node {
    _proc: Proc,
    addr: String,
    token: PathBuf,
}

fn node(dir: &Path) -> Node {
    let token = dir.join("token");
    let p = start(
        bin()
            .args(["--addr", "127.0.0.1:0", "--data-dir"])
            .arg(dir.join("data"))
            .arg("--token-file")
            .arg(&token),
        "Octo: http://",
    );
    Node {
        addr: p.said.clone(),
        _proc: p,
        token,
    }
}

impl Node {
    fn api(&self) -> Local {
        Local::new(&self.addr, Some(&self.token)).unwrap()
    }

    fn command(&self, name: &str) -> Command {
        let mut c = bin();
        c.args([name, "--addr", &self.addr, "--token-file"])
            .arg(&self.token);
        c
    }

    fn members(&self) -> usize {
        let v = self.api().get("/api/nodes").unwrap();
        v.as_array().unwrap().len() - 1
    }

    fn status(&self) -> Value {
        let out = self.command("status").output().unwrap();
        assert!(out.status.success(), "{out:?}");
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

/// A relay, a device whose network is on it, and a new device.
fn devices(dir: &Path) -> (Proc, Node, Node) {
    let relay = start(
        bin().args(["--relay-only", "--relay-addr", "127.0.0.1:0"]),
        "Octo relay: ",
    );
    let host = node(&dir.join("host"));
    let body = json!({"relay_url": relay.said, "name": "home"});
    host.api().post("/api/network/create", &body).unwrap();
    let new = node(&dir.join("new"));
    (relay, host, new)
}

struct Join {
    child: Child,
    input: Option<ChildStdin>,
    out: BufReader<ChildStdout>,
}

impl Join {
    fn start(n: &Node, code: &str) -> Self {
        let mut child = n
            .command("join")
            .args(["--name", "vps-2"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut j = Self {
            input: child.stdin.take(),
            out: BufReader::new(child.stdout.take().unwrap()),
            child,
        };
        j.say(code);
        j
    }

    fn say(&mut self, line: &str) {
        writeln!(self.input.as_mut().unwrap(), "{line}").unwrap();
    }

    fn line(&mut self) -> String {
        let mut l = String::new();
        self.out.read_line(&mut l).unwrap();
        l.trim().to_owned()
    }

    /// Whether it worked, and what it said on stderr.
    fn end(mut self) -> (bool, String) {
        self.input = None;
        let out = self.child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), err)
    }
}

fn invite(host: &Node) -> String {
    let v = host.api().post("/api/pairing/invite", &json!({})).unwrap();
    v["code"].as_str().unwrap().to_owned()
}

/// The number the device in the network shows.
fn number(host: &Node) -> String {
    for _ in 0..200 {
        if let Ok(v) = host.api().get("/api/pairing/pending") {
            return v["sas"].as_str().unwrap().to_owned();
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("no numbers to compare");
}

fn idle(n: &Node) {
    for _ in 0..200 {
        if n.api().get("/api/pairing").unwrap()["stage"] == "idle" {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the pairing did not end");
}

#[test]
fn the_version_is_the_one_of_the_release() {
    let conf: Value =
        serde_json::from_str(include_str!("../../octo-desktop/tauri.conf.json")).unwrap();
    let out = bin().arg("--version").output().unwrap();
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("octo-server {}", conf["version"].as_str().unwrap())
    );
}

#[test]
fn a_device_joins_when_it_is_told_the_number_of_the_other_one() {
    let d = tempfile::tempdir().unwrap();
    let (_relay, host, new) = devices(d.path());
    let s = new.status();
    assert_eq!(s["network"]["joined"], false, "{s}");
    assert_eq!(s["version"], octo_server::version());

    let mut j = Join::start(&new, &invite(&host));
    let theirs = number(&host);
    assert_eq!(j.line(), format!("number {theirs}"));
    host.api()
        .post("/api/pairing/confirm", &json!({"trust_private": false}))
        .unwrap();
    j.say(&theirs);
    assert_eq!(j.line(), "joined");
    let (ok, err) = j.end();
    assert!(ok, "{err}");

    idle(&host);
    assert_eq!((host.members(), new.members()), (1, 1));
    assert_eq!(new.status()["network"]["joined"], true);
    // Its own setting too: a device tells the others that name whenever it connects.
    let settings = new.api().get("/api/settings").unwrap();
    assert_eq!(settings["node_name"], "vps-2");
    let nodes = host.api().get("/api/nodes").unwrap();
    let named = |n: &Value| n["name"] == "vps-2";
    assert!(nodes.as_array().unwrap().iter().any(named), "{nodes}");

    // It is in a network now: another code changes nothing.
    let (ok, err) = Join::start(&new, &invite(&host)).end();
    assert!(!ok && err.contains("already in a network"), "{err}");
}

#[test]
fn another_number_or_none_is_a_refusal() {
    let d = tempfile::tempdir().unwrap();
    let (_relay, host, new) = devices(d.path());
    for answer in [Some("wrong"), None] {
        let mut j = Join::start(&new, &invite(&host));
        let theirs = number(&host);
        assert_eq!(j.line(), format!("number {theirs}"));
        // Even when the other device already agreed.
        host.api().post("/api/pairing/confirm", &json!({})).unwrap();
        if let Some(a) = answer {
            j.say(a);
        }
        let (ok, err) = j.end();
        assert!(!ok && err.contains("number"), "{err}");
        idle(&host);
        idle(&new);
        assert_eq!((host.members(), new.members()), (0, 0));
    }
}

#[test]
fn what_cannot_work_is_said_and_the_token_stays_here() {
    let d = tempfile::tempdir().unwrap();
    let n = node(&d.path().join("n"));
    let (ok, err) = Join::start(&n, "not a code").end();
    assert!(!ok && err.contains("invalid pairing code"), "{err}");

    // Only the device itself is asked: the token goes to no other machine.
    let out = bin()
        .args(["status", "--addr", "192.0.2.1:7878"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("loopback"));

    // A missing token file is an error, not a new token.
    let gone = d.path().join("gone");
    let out = bin()
        .args(["status", "--addr", &n.addr, "--token-file"])
        .arg(&gone)
        .output()
        .unwrap();
    assert!(!out.status.success() && !gone.exists());
}
