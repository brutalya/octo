//! An agent that outlives Octo. Each run of a CLI agent gets a small process of its own, the
//! holder (crate `octo-holder`), which owns the agent the way `ProcessRegistry` does and writes
//! what it says to a log in the run's folder. Octo follows that log over loopback TCP. When Octo
//! is replaced by a newer version, or dies, the agent goes on; the next Octo reads the log from
//! the start and goes on from there.
//!
//! The holder ends with its agent. It ends the agent when Octo says so, or when no Octo came
//! back for `Spec::away_ms`.
//!
//! A holder may be older than the Octo that connects to it: fields and variants are only added.
use crate::error::CoreError;
use crate::registry::{Limits, ProcEvent};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::ffi::OsString;
use std::io::ErrorKind;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

/// Where the holder listens and its key; in the run's folder.
pub const ADDRESS_FILE: &str = "holder.json";
/// One `Entry` per line; in the run's folder.
pub const LOG_FILE: &str = "log.jsonl";
/// Stands in the agent's arguments for the holder's own address (`Spec::callback`): Claude asks
/// for permissions there, and the holder passes that on to the Octo of the moment.
pub const CALLBACK_HOST: &str = "octo-holder.invalid";

/// How long a holder may take to start its agent, or to answer.
const ANSWER: Duration = Duration::from_secs(10);
/// How long a holder may take to end a cancelled agent (it kills it after two seconds).
const ENDS: Duration = Duration::from_secs(6);
/// How long the agent goes on without any Octo.
const AWAY: Duration = Duration::from_secs(3600);

/// The program that holds an agent; the run's folder is added as the last argument.
#[derive(Debug, Clone)]
pub struct Program {
    pub program: PathBuf,
    pub args: Vec<OsString>,
}

/// What to run; the first line on the holder's stdin.
#[derive(Debug, Serialize, Deserialize)]
pub struct Spec {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Written once, then stdin closes. `None`: stdin stays open for `Order::In`.
    pub input: Option<String>,
    pub max_line: usize,
    pub write_timeout_ms: u64,
    /// The arguments have `CALLBACK_HOST`.
    pub callback: bool,
    pub away_ms: u64,
}

/// The holder's only line on stdout.
#[derive(Debug, Serialize, Deserialize)]
pub enum Started {
    Ok { pid: Option<u32> },
    Failed { os: Option<i32>, message: String },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Address {
    pub port: u16,
    /// 32 random bytes, hex. Never sent: both sides prove that they know it.
    pub key: String,
}

/// One line of the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    /// A line the agent wrote.
    Out(String),
    /// What was written to the agent.
    In(String),
    /// Text Octo put into the reply.
    Note(String),
    // The last line is one of these.
    Exit {
        success: bool,
        stderr: String,
    },
    Fault(String),
    Cancelled,
}

impl Entry {
    pub fn is_last(&self) -> bool {
        matches!(
            self,
            Entry::Exit { .. } | Entry::Fault(_) | Entry::Cancelled
        )
    }
}

/// What Octo tells the holder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    In(String),
    /// No more input: the agent's stdin closes.
    CloseIn,
    Note(String),
    Cancel,
    /// This Octo goes away: the holder closes the connection and waits for the next one.
    Leave,
}

/// The first line of each side, then the proofs. The holder proves itself first: another user
/// of this computer may have taken the port of a holder that is gone.
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    pub nonce: String,
    #[serde(default)]
    pub proof: String,
}

/// Octo's second line.
#[derive(Debug, Serialize, Deserialize)]
pub struct Enter {
    pub proof: String,
    /// Where this Octo answers permission questions.
    pub api: Option<SocketAddr>,
}

/// The holder's second line: how many entries of the log are from before this connection.
#[derive(Debug, Serialize, Deserialize)]
pub struct Welcome {
    pub past: u64,
}

pub fn random_hex() -> String {
    let mut raw = [0u8; 32];
    rand::fill(&mut raw[..]);
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// Shows that `who` knows `key`, for these two nonces only.
pub fn proof(key: &str, who: &str, octo: &str, holder: &str) -> String {
    use blake2::{Blake2s256, Digest};
    let mut h = Blake2s256::new();
    for part in [key, who, octo, holder] {
        h.update((part.len() as u64).to_le_bytes());
        h.update(part.as_bytes());
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub async fn send<T: Serialize>(w: &mut (impl AsyncWrite + Unpin), v: &T) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(v)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    w.flush().await
}

/// `None` at the end of the stream; a line without its newline (cut off) counts as the end.
pub async fn receive<T: DeserializeOwned>(
    r: &mut (impl AsyncRead + Unpin + AsyncBufReadExt),
) -> std::io::Result<Option<T>> {
    let mut line = Vec::new();
    r.read_until(b'\n', &mut line).await?;
    if line.last() != Some(&b'\n') {
        return Ok(None);
    }
    Ok(Some(serde_json::from_slice(&line)?))
}

/// How a run is held: the program, the run's folder, and this Octo's address for questions.
pub struct Hold<'a> {
    pub program: &'a Program,
    pub dir: &'a Path,
    pub api: Option<SocketAddr>,
}

fn text(s: &std::ffi::OsStr) -> Result<String, CoreError> {
    s.to_str()
        .map(String::from)
        .ok_or(CoreError::Invalid("a path is not valid Unicode"))
}

/// Starts a holder with its agent. An agent that cannot be started is this function's error.
pub(crate) async fn start(
    hold: &Hold<'_>,
    cmd: &Command,
    input: Option<String>,
    limits: Limits,
) -> Result<(Option<u32>, Link), CoreError> {
    let cmd = cmd.as_std();
    let args = cmd.get_args().map(text).collect::<Result<Vec<_>, _>>()?;
    let spec = Spec {
        program: text(cmd.get_program())?,
        callback: args.iter().any(|a| a.contains(CALLBACK_HOST)),
        args,
        cwd: cmd.get_current_dir().map(Path::to_path_buf),
        input,
        max_line: limits.max_line,
        write_timeout_ms: limits.write_timeout.as_millis() as u64,
        away_ms: AWAY.as_millis() as u64,
    };
    let mut c = Command::new(&hold.program.program);
    c.args(&hold.program.args)
        .arg(hold.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    detached(&mut c);
    // Not `kill_on_drop`: that the holder stays is what it is for.
    let mut child = c.spawn()?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let talk = async {
        let (Some(mut stdin), Some(stdout)) = (stdin, stdout) else {
            return Err(std::io::Error::from(ErrorKind::BrokenPipe));
        };
        send(&mut stdin, &spec).await?;
        drop(stdin);
        receive::<Started>(&mut BufReader::new(stdout)).await
    };
    let started = tokio::time::timeout(ANSWER, talk).await;
    let started = match started {
        Ok(Ok(Some(s))) => s,
        _ => {
            let _ = child.kill().await;
            return Err(CoreError::Internal("the agent's holder did not start"));
        }
    };
    // reaped whenever it ends
    tokio::spawn(async move { child.wait().await });
    match started {
        Started::Ok { pid } => match Link::open(hold.dir, hold.api).await {
            Ok(link) => Ok((pid, link)),
            Err(e) => {
                kill_agent(pid);
                Err(e.into())
            }
        },
        Started::Failed { os: Some(e), .. } => Err(std::io::Error::from_raw_os_error(e).into()),
        Started::Failed { message, .. } => Err(std::io::Error::other(message).into()),
    }
}

/// Ends an agent that nobody listens to any more; its holder ends with it.
fn kill_agent(pid: Option<u32>) {
    if let Some(g) = pid.and_then(crate::procgroup::Group::from_pid) {
        g.kill();
    }
}

/// Out of reach of what ends this process: the holder makes its own session on Unix.
#[cfg(unix)]
fn detached(_: &mut Command) {}

#[cfg(windows)]
fn detached(c: &mut Command) {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    c.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
}

/// A connection to a holder.
pub(crate) struct Link {
    read: BufReader<OwnedReadHalf>,
    write: OwnedWriteHalf,
    past: u64,
}

impl Link {
    pub(crate) async fn open(dir: &Path, api: Option<SocketAddr>) -> std::io::Result<Self> {
        let a: Address = serde_json::from_slice(&std::fs::read(dir.join(ADDRESS_FILE))?)?;
        let meet = async {
            let s = TcpStream::connect((Ipv4Addr::LOCALHOST, a.port)).await?;
            s.set_nodelay(true)?;
            let (read, mut write) = s.into_split();
            let mut read = BufReader::new(read);
            let gone = || std::io::Error::from(ErrorKind::ConnectionRefused);
            let nonce = random_hex();
            let hello = Hello {
                nonce: nonce.clone(),
                proof: String::new(),
            };
            send(&mut write, &hello).await?;
            let h: Hello = receive(&mut read).await?.ok_or_else(gone)?;
            if !same(&h.proof, &proof(&a.key, "holder", &nonce, &h.nonce)) {
                return Err(gone());
            }
            let proof = proof(&a.key, "octo", &nonce, &h.nonce);
            send(&mut write, &Enter { proof, api }).await?;
            let w: Welcome = receive(&mut read).await?.ok_or_else(gone)?;
            Ok(Self {
                read,
                write,
                past: w.past,
            })
        };
        tokio::time::timeout(ANSWER, meet)
            .await
            .map_err(|_| std::io::Error::from(ErrorKind::TimedOut))?
    }

    /// `None` when the holder is gone for sure. No answer in time is an error, not that.
    pub(crate) async fn find(dir: &Path, api: Option<SocketAddr>) -> std::io::Result<Option<Self>> {
        const TRIES: u32 = 3;
        let mut n = 0;
        loop {
            n += 1;
            match Self::open(dir, api).await {
                Ok(link) => return Ok(Some(link)),
                Err(e) if e.kind() == ErrorKind::TimedOut && n < TRIES => {}
                Err(e) if e.kind() == ErrorKind::TimedOut => return Err(e),
                Err(_) => return Ok(None),
            }
        }
    }

    /// The entries from before this connection.
    pub(crate) async fn past(&mut self) -> std::io::Result<Vec<Entry>> {
        let mut all = Vec::new();
        for _ in 0..std::mem::take(&mut self.past) {
            match receive(&mut self.read).await? {
                Some(e) => all.push(e),
                None => break,
            }
        }
        Ok(all)
    }
}

/// The log of a holder that is gone. A last line that was cut off is left out.
pub(crate) async fn read_log(dir: &Path) -> Vec<Entry> {
    let mut all = Vec::new();
    if let Ok(f) = tokio::fs::File::open(dir.join(LOG_FILE)).await {
        let mut r = BufReader::new(f);
        while let Ok(Some(e)) = receive(&mut r).await {
            all.push(e);
        }
    }
    all
}

/// The ends of the channels a followed run is driven with.
pub(crate) struct Wires {
    pub events: mpsc::Sender<ProcEvent>,
    pub input: mpsc::Receiver<String>,
    pub notes: mpsc::UnboundedReceiver<String>,
    pub cancel: oneshot::Receiver<()>,
    pub leave: oneshot::Receiver<()>,
}

fn event(e: Entry) -> Option<ProcEvent> {
    match e {
        Entry::Out(l) => Some(ProcEvent::Line(l)),
        Entry::Exit { success, stderr } => Some(ProcEvent::Exit { success, stderr }),
        Entry::Fault(m) => Some(ProcEvent::Fault(m)),
        Entry::In(_) | Entry::Note(_) | Entry::Cancelled => None,
    }
}

/// Passes on what the agent says and what it is told until it ends, is cancelled, or this Octo
/// leaves. A holder that vanished is `ProcEvent::Lost`; its agent is killed when this Octo
/// started it (`pid`): an older number may belong to another process by now.
pub(crate) async fn follow(link: Link, pid: Option<u32>, mut w: Wires) {
    let Link {
        mut read,
        mut write,
        ..
    } = link;
    // Reading a line must not be given up half way: a task of its own does it.
    let (tx, mut entries) = mpsc::channel::<Entry>(64);
    let reader = tokio::spawn(async move {
        while let Ok(Some(e)) = receive::<Entry>(&mut read).await {
            let last = e.is_last();
            if tx.send(e).await.is_err() || last {
                return;
            }
        }
    });
    let (mut takes_input, mut takes_notes) = (true, true);
    let (mut can_cancel, mut can_leave) = (true, true);
    // Read but not passed on yet: a reader that is behind must not hold up what the agent is told.
    let mut waits: Option<ProcEvent> = None;
    let mut last = false;
    let end = loop {
        if last && waits.is_none() {
            break None;
        }
        let order = tokio::select! {
            biased;
            r = &mut w.leave, if can_leave => match r {
                Ok(()) => break Some(Order::Leave),
                Err(_) => { can_leave = false; continue; }
            },
            r = &mut w.cancel, if can_cancel => match r {
                Ok(()) => break Some(Order::Cancel),
                Err(_) => { can_cancel = false; continue; }
            },
            () = w.events.closed() => break Some(Order::Cancel),
            n = w.notes.recv(), if takes_notes => match n {
                Some(n) => Order::Note(n),
                None => { takes_notes = false; continue; }
            },
            i = w.input.recv(), if takes_input => match i {
                Some(i) => Order::In(i),
                None => { takes_input = false; Order::CloseIn }
            },
            p = w.events.reserve(), if waits.is_some() => {
                if let (Ok(p), Some(e)) = (p, waits.take()) {
                    p.send(e);
                }
                continue;
            }
            e = entries.recv(), if waits.is_none() => {
                match e {
                    Some(e) => {
                        last = e.is_last();
                        waits = event(e);
                    }
                    None => {
                        kill_agent(pid);
                        last = true;
                        waits = Some(ProcEvent::Lost);
                    }
                }
                continue;
            }
        };
        // a holder that is gone shows up as the end of `entries`
        let _ = send(&mut write, &order).await;
    };
    if let Some(order) = end {
        let _ = send(&mut write, &order).await;
        // until the agent is gone, or the holder let this Octo go
        let done = async { while entries.recv().await.is_some() {} };
        let _ = tokio::time::timeout(ENDS, done).await;
    }
    reader.abort();
}
