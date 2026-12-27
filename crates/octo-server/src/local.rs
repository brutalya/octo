//! `octo-server status` and `octo-server join`: commands for the node that runs on this machine,
//! through its API on loopback. An installer runs them over SSH.
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(300);
/// Most of an answer that is read.
const MAX_ANSWER: u64 = 4 << 20;

#[derive(Debug, thiserror::Error)]
pub enum LocalError {
    #[error("{0} is not a loopback address: only the node on this machine is asked")]
    NotLocal(SocketAddr),
    #[error("not an address: {0}")]
    BadAddress(String),
    #[error("cannot read the token file: {0}")]
    Token(std::io::Error),
    #[error("cannot reach the node: {0}")]
    Io(#[from] std::io::Error),
    #[error("the node gave an answer that cannot be read")]
    BadAnswer,
    #[error("{message}")]
    Refused { status: u16, message: String },
    #[error("no pairing code on standard input")]
    NoCode,
    #[error("the number does not match the one of the other device: not joined")]
    OtherNumber,
    #[error("{0}")]
    Failed(String),
}

/// The API of the node on this machine.
pub struct Local {
    addr: SocketAddr,
    token: Option<String>,
}

impl Local {
    pub fn new(addr: &str, token_file: Option<&Path>) -> Result<Self, LocalError> {
        let addr: SocketAddr = addr
            .parse()
            .map_err(|_| LocalError::BadAddress(addr.to_owned()))?;
        if !addr.ip().is_loopback() {
            return Err(LocalError::NotLocal(addr));
        }
        let token = token_file
            .map(std::fs::read_to_string)
            .transpose()
            .map_err(LocalError::Token)?
            .map(|t| t.trim().to_owned());
        Ok(Self { addr, token })
    }

    pub fn get(&self, path: &str) -> Result<Value, LocalError> {
        self.call("GET", path, None)
    }

    pub fn post(&self, path: &str, body: &Value) -> Result<Value, LocalError> {
        self.call("POST", path, Some(body))
    }

    pub fn patch(&self, path: &str, body: &Value) -> Result<Value, LocalError> {
        self.call("PATCH", path, Some(body))
    }

    /// One request on a connection of its own. An empty answer is `null`.
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, LocalError> {
        let mut s = TcpStream::connect_timeout(&self.addr, TIMEOUT)?;
        s.set_read_timeout(Some(TIMEOUT))?;
        s.set_write_timeout(Some(TIMEOUT))?;
        let body = body.map(Value::to_string).unwrap_or_default();
        // HTTP/1.0: the answer ends with the connection and is never sent in chunks.
        let mut req = format!(
            "{method} {path} HTTP/1.0\r\nHost: {}\r\nContent-Length: {}\r\n",
            self.addr,
            body.len()
        );
        if !body.is_empty() {
            req.push_str("Content-Type: application/json\r\n");
        }
        if let Some(t) = &self.token {
            req.push_str(&format!("Authorization: Bearer {t}\r\n"));
        }
        s.write_all(format!("{req}\r\n{body}").as_bytes())?;
        let mut answer = Vec::new();
        s.take(MAX_ANSWER).read_to_end(&mut answer)?;
        parse(&answer)
    }
}

fn parse(answer: &[u8]) -> Result<Value, LocalError> {
    let answer = String::from_utf8_lossy(answer);
    let (head, body) = answer.split_once("\r\n\r\n").ok_or(LocalError::BadAnswer)?;
    let status: u16 = head
        .split(' ')
        .nth(1)
        .and_then(|s| s.get(..3))
        .and_then(|s| s.parse().ok())
        .ok_or(LocalError::BadAnswer)?;
    let json = serde_json::from_str::<Value>(body);
    if !(200..300).contains(&status) {
        let message = json
            .ok()
            .and_then(|v| v["error"].as_str().map(str::to_owned))
            .unwrap_or_else(|| format!("the node answered {status}"));
        return Err(LocalError::Refused { status, message });
    }
    if body.trim().is_empty() {
        return Ok(Value::Null);
    }
    json.map_err(|_| LocalError::BadAnswer)
}

/// What runs here, as one line of JSON.
pub fn status(node: &Local) -> Result<Value, LocalError> {
    Ok(json!({
        // The one of this program; the running node was started from it or from an older one.
        "version": crate::version(),
        "network": node.get("/api/network")?,
    }))
}

/// Joins the network of the device whose code is the first line of `input`. Prints
/// `number <digits>`, then waits for the number the other device shows: only the same one lets
/// it join, and `joined` is printed. Anything else ends the pairing on both devices.
pub fn join(
    node: &Local,
    name: &str,
    allow_agents: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<(), LocalError> {
    let code = line(input)?.ok_or(LocalError::NoCode)?;
    node.post("/api/pairing/join", &json!({"code": code, "name": name}))?;
    let done = named(node, name).and_then(|()| finish(node, allow_agents, input, out));
    if done.is_err() {
        // Nothing to end when the pairing itself failed.
        let _ = node.post("/api/pairing/cancel", &json!({}));
    }
    done
}

/// Keeps the name in the settings: the device tells it to the others whenever it connects.
fn named(node: &Local, name: &str) -> Result<(), LocalError> {
    if !name.trim().is_empty() {
        node.patch("/api/settings", &json!({"node_name": name}))?;
    }
    Ok(())
}

fn finish(
    node: &Local,
    allow_agents: bool,
    input: &mut impl BufRead,
    out: &mut impl Write,
) -> Result<(), LocalError> {
    let number = loop {
        match node.get("/api/pairing/pending") {
            Ok(v) => break v["sas"].as_str().ok_or(LocalError::BadAnswer)?.to_owned(),
            Err(LocalError::Refused { status: 404, .. }) => {}
            Err(e) => return Err(e),
        }
        running(node)?;
        std::thread::sleep(POLL);
    };
    writeln!(out, "number {number}")?;
    out.flush()?;
    if line(input)?.as_deref() != Some(number.as_str()) {
        return Err(LocalError::OtherNumber);
    }
    node.post(
        "/api/pairing/confirm",
        &json!({"allow_agents": allow_agents}),
    )?;
    while running(node)? {
        std::thread::sleep(POLL);
    }
    // `joined` alone is also true for a node that only has a relay.
    if node.get("/api/network")?["devices"].as_u64() < Some(2) {
        return Err(LocalError::Failed("the pairing did not finish".into()));
    }
    writeln!(out, "joined")?;
    out.flush()?;
    Ok(())
}

/// Whether the pairing goes on; an error when it failed.
fn running(node: &Local) -> Result<bool, LocalError> {
    let v = node.get("/api/pairing")?;
    match v["error"].as_str() {
        Some(e) => Err(LocalError::Failed(e.to_owned())),
        None => Ok(v["stage"] != "idle"),
    }
}

/// The next line, `None` at the end of the input.
fn line(input: &mut impl BufRead) -> Result<Option<String>, LocalError> {
    let mut l = String::new();
    // A pairing code is far shorter.
    input.by_ref().take(4096).read_line(&mut l)?;
    let l = l.trim();
    Ok((!l.is_empty()).then(|| l.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_read_or_refused() {
        let ok = parse(b"HTTP/1.0 200 OK\r\nx: y\r\n\r\n{\"a\":1}").unwrap();
        assert_eq!(ok["a"], 1);
        assert_eq!(
            parse(b"HTTP/1.0 204 No Content\r\n\r\n").unwrap(),
            Value::Null
        );
        let e = parse(b"HTTP/1.0 409 Conflict\r\n\r\n{\"error\":\"busy\"}").unwrap_err();
        assert!(matches!(e, LocalError::Refused { status: 409, ref message } if message == "busy"));
        for bad in [&b""[..], b"SSH-2.0-x\r\n", b"HTTP/1.0 200 OK\r\n\r\n<html>"] {
            assert!(matches!(parse(bad), Err(LocalError::BadAnswer)));
        }
    }
}
