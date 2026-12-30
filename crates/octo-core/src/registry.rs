use crate::error::CoreError;
use crate::held::{self, Entry, Hold, Link, Wires};
use crate::procgroup::{self, Group};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdout;
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot};

#[derive(Debug, PartialEq, Eq)]
pub enum ProcEvent {
    Line(String),
    /// Sent when the process ended on its own. Not sent after cancel.
    Exit {
        success: bool,
        stderr: String,
    },
    /// The registry killed the process: a stdout line over `Limits::max_line`, or a stdin
    /// write stuck past `Limits::write_timeout`. Nothing follows (no `Exit`).
    Fault(String),
    /// A held process whose holder vanished: how it ended is not known. Nothing follows.
    Lost,
}

/// Bounds of an interactive process (`spawn_interactive_with`).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Longest stdout line, in bytes without the newline.
    pub max_line: usize,
    /// Longest time one stdin write (one string sent) may take.
    pub write_timeout: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_line: 4 * 1024 * 1024,
            write_timeout: Duration::from_secs(30),
        }
    }
}

pub struct RunHandle {
    pub pid: Option<u32>,
    pub events: mpsc::Receiver<ProcEvent>,
}

/// The switches of one running process.
#[derive(Default)]
struct Slot {
    cancel: Option<oneshot::Sender<()>>,
    /// Only of a held process.
    leave: Option<oneshot::Sender<()>>,
    notes: Option<mpsc::UnboundedSender<String>>,
}

type Running = Arc<Mutex<HashMap<String, Slot>>>;

/// A held process this Octo did not start, or started before it was restarted.
pub struct Attached {
    /// What was said and written so far.
    pub past: Vec<Entry>,
    /// What comes after it.
    pub run: RunHandle,
    pub stdin: mpsc::Sender<String>,
}

const TERM_GRACE: Duration = Duration::from_secs(2);

/// Kills the whole process group when dropped (task aborted, runtime shutdown).
struct GroupGuard(Option<Group>);

impl Drop for GroupGuard {
    fn drop(&mut self) {
        if let Some(pg) = self.0 {
            pg.kill();
        }
    }
}

/// SIGTERM the group, wait up to `TERM_GRACE`, then SIGKILL; always reaps the leader.
async fn kill_group(child: &mut tokio::process::Child, pg: Option<Group>) {
    let Some(pg) = pg else {
        let _ = child.kill().await;
        return;
    };
    pg.terminate();
    let deadline = tokio::time::Instant::now() + TERM_GRACE;
    loop {
        let reaped = matches!(child.try_wait(), Ok(Some(_)) | Err(_));
        if reaped && !pg.alive() {
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    pg.kill();
    let _ = child.wait().await;
}

enum Input {
    Once(String),
    Stream(mpsc::Receiver<String>, Duration),
}

/// Writes the input, then drops (closes) the pipe. A stream write that takes longer than
/// its timeout (the child stopped reading) is reported on `fault`.
async fn write_stdin(
    mut pipe: tokio::process::ChildStdin,
    input: Input,
    fault: mpsc::Sender<String>,
) {
    match input {
        Input::Once(s) => {
            let _ = pipe.write_all(s.as_bytes()).await;
        }
        Input::Stream(mut rx, limit) => {
            while let Some(s) = rx.recv().await {
                let write = async {
                    pipe.write_all(s.as_bytes()).await?;
                    pipe.flush().await
                };
                match tokio::time::timeout(limit, write).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => break,
                    Err(_) => {
                        let m = format!("stdin write took longer than {}s", limit.as_secs_f32());
                        let _ = fault.send(m).await;
                        break;
                    }
                }
            }
        }
    }
}

enum Read {
    Line(String),
    TooLong,
    Eof,
}

/// The next line without its `\n` / `\r\n` (invalid UTF-8 replaced). A line over `max`
/// bytes is `TooLong` as soon as that many bytes arrived, newline or not.
async fn read_line(r: &mut BufReader<ChildStdout>, max: usize) -> Read {
    let mut buf = Vec::new();
    loop {
        let chunk = match r.fill_buf().await {
            Ok(c) => c,
            Err(_) => return Read::Eof,
        };
        if chunk.is_empty() {
            return match buf.is_empty() {
                true => Read::Eof,
                false => Read::Line(String::from_utf8_lossy(&buf).into_owned()),
            };
        }
        let (take, end) = match chunk.iter().position(|b| *b == b'\n') {
            Some(i) => (i + 1, true),
            None => (chunk.len(), false),
        };
        buf.extend_from_slice(&chunk[..take]);
        r.consume(take);
        if end {
            buf.pop();
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
        }
        if buf.len() > max {
            return Read::TooLong;
        }
        if end {
            return Read::Line(String::from_utf8_lossy(&buf).into_owned());
        }
    }
}

const STDERR_CAP: usize = 64 * 1024;

/// Reads stderr up to `STDERR_CAP` bytes; the rest is drained and dropped so the child
/// never blocks on a full pipe.
async fn read_capped(pipe: Option<tokio::process::ChildStderr>) -> String {
    let Some(mut pipe) = pipe else {
        return String::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match pipe.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = STDERR_CAP.saturating_sub(buf.len());
                buf.extend_from_slice(&chunk[..n.min(room)]);
            }
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

/// Owns every child process: one per key, cancellable, always reaped.
#[derive(Default, Clone)]
pub struct ProcessRegistry {
    running: Running,
}

impl ProcessRegistry {
    pub fn is_running(&self, key: &str) -> bool {
        self.map().contains_key(key)
    }

    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Slot>> {
        self.running.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Returns true if a run existed and was asked to stop.
    pub fn cancel(&self, key: &str) -> bool {
        match self.map().get_mut(key).and_then(|s| s.cancel.take()) {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }

    /// Adds text to the log of a held process, for the Octo that may take it over.
    pub fn note(&self, key: &str, text: &str) {
        if let Some(n) = self.map().get(key).and_then(|s| s.notes.as_ref()) {
            let _ = n.send(text.to_string());
        }
    }

    /// Lets go of a held process, which goes on. Its events end; nothing is killed.
    pub fn leave(&self, key: &str) -> bool {
        match self.map().get_mut(key).and_then(|s| s.leave.take()) {
            Some(tx) => tx.send(()).is_ok(),
            None => false,
        }
    }

    /// Starts a process that outlives this Octo (see `held`). `input`: written once, or `None`
    /// for a stdin that stays open as in `spawn_interactive_with`.
    pub async fn spawn_held(
        &self,
        key: &str,
        cmd: Command,
        input: Option<String>,
        limits: Limits,
        hold: &Hold<'_>,
    ) -> Result<(RunHandle, mpsc::Sender<String>), CoreError> {
        let place = self.place(key)?;
        let (pid, link) = held::start(hold, &cmd, input, limits).await?;
        Ok(place.follow(pid, link))
    }

    /// Connects to the held process of the run folder `dir`. When its holder is gone, what is
    /// in its log is all there is, and the events tell how it ended. An error when that cannot
    /// be told: the agent may still work.
    pub async fn attach(
        &self,
        key: &str,
        dir: &Path,
        api: Option<SocketAddr>,
    ) -> Result<Attached, CoreError> {
        let place = self.place(key)?;
        let live = match Link::find(dir, api).await? {
            Some(mut link) => link.past().await.ok().map(|past| (link, past)),
            None => None,
        };
        if let Some((link, mut past)) = live {
            if past.last().is_some_and(Entry::is_last) {
                let last = past.pop();
                return Ok(place.over(past, last));
            }
            let (run, stdin) = place.follow(None, link);
            return Ok(Attached { past, run, stdin });
        }
        let mut past = held::read_log(dir).await;
        let last = past.pop_if(|e| e.is_last());
        Ok(place.over(past, last))
    }

    /// Takes `key`; it is free again when the place is dropped or its process has ended.
    fn place(&self, key: &str) -> Result<Place, CoreError> {
        let mut map = self.map();
        if map.contains_key(key) {
            return Err(CoreError::Busy);
        }
        let (cancel, cancelled) = oneshot::channel();
        let (leave, left) = oneshot::channel();
        let (notes, noted) = mpsc::unbounded_channel();
        let slot = Slot {
            cancel: Some(cancel),
            leave: Some(leave),
            notes: Some(notes),
        };
        map.insert(key.to_string(), slot);
        Ok(Place {
            taken: Taken {
                registry: self.clone(),
                key: key.to_string(),
            },
            cancel: cancelled,
            leave: left,
            notes: noted,
        })
    }

    /// Writes `stdin` once, then closes it.
    pub fn spawn(&self, key: &str, cmd: Command, stdin: String) -> Result<RunHandle, CoreError> {
        self.spawn_with(key, cmd, Input::Once(stdin), usize::MAX)
    }

    /// Keeps stdin open: every string sent is written as is (the caller adds newlines).
    /// Stdin closes when every sender is dropped. Bounded by `Limits::default()`.
    pub fn spawn_interactive(
        &self,
        key: &str,
        cmd: Command,
    ) -> Result<(RunHandle, mpsc::Sender<String>), CoreError> {
        self.spawn_interactive_with(key, cmd, Limits::default())
    }

    /// As `spawn_interactive`; a line or a write past `limits` kills the process and ends
    /// the events with `ProcEvent::Fault`.
    pub fn spawn_interactive_with(
        &self,
        key: &str,
        cmd: Command,
        limits: Limits,
    ) -> Result<(RunHandle, mpsc::Sender<String>), CoreError> {
        let (tx, rx) = mpsc::channel(16);
        let input = Input::Stream(rx, limits.write_timeout);
        let handle = self.spawn_with(key, cmd, input, limits.max_line)?;
        Ok((handle, tx))
    }

    fn spawn_with(
        &self,
        key: &str,
        mut cmd: Command,
        stdin: Input,
        max_line: usize,
    ) -> Result<RunHandle, CoreError> {
        let mut map = self.map();
        if map.contains_key(key) {
            return Err(CoreError::Busy);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        procgroup::configure(&mut cmd);
        let mut child = cmd.spawn()?;
        let pid = child.id();
        let pgid = pid.and_then(Group::from_pid);
        let (cancel_tx, mut cancel_rx) = oneshot::channel();
        let slot = Slot {
            cancel: Some(cancel_tx),
            ..Slot::default()
        };
        map.insert(key.to_string(), slot);
        drop(map);

        let stdin_pipe = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        let (tx, rx) = mpsc::channel(64);
        let registry = self.clone();
        let key = key.to_string();

        tokio::spawn(async move {
            let _guard = GroupGuard(pgid);
            let (fault_tx, mut fault_rx) = mpsc::channel(1);
            let stdin_task = stdin_pipe.map(|si| tokio::spawn(write_stdin(si, stdin, fault_tx)));
            let mut stderr_task = tokio::spawn(read_capped(stderr_pipe));
            let mut cancelled = false;
            let mut fault = None;
            if let Some(stdout) = stdout {
                let mut out = BufReader::new(stdout);
                loop {
                    tokio::select! {
                        _ = &mut cancel_rx => { cancelled = true; break; }
                        _ = tx.closed() => { cancelled = true; break; }
                        Some(m) = fault_rx.recv() => { fault = Some(m); break; }
                        line = read_line(&mut out, max_line) => match line {
                            Read::Line(l) => {
                                if tx.send(ProcEvent::Line(l)).await.is_err() { cancelled = true; break; }
                            }
                            Read::TooLong => {
                                fault = Some(format!("output line longer than {max_line} bytes"));
                                break;
                            }
                            Read::Eof => break,
                        },
                    }
                }
            }
            // stdout is done (EOF or error); the process may still run: wait for it, but
            // stay cancellable.
            let mut status = None;
            if !cancelled && fault.is_none() {
                tokio::select! {
                    _ = &mut cancel_rx => cancelled = true,
                    _ = tx.closed() => cancelled = true,
                    Some(m) = fault_rx.recv() => fault = Some(m),
                    s = child.wait() => status = Some(s.map(|s| s.success()).unwrap_or(false)),
                }
            }
            if let Some(t) = &stdin_task {
                t.abort();
            }
            if let Some(m) = fault {
                let _ = tx.send(ProcEvent::Fault(m)).await;
                kill_group(&mut child, pgid).await;
                stderr_task.abort();
            } else if cancelled {
                kill_group(&mut child, pgid).await;
                stderr_task.abort();
            } else {
                // a grandchild may keep stderr open: do not wait for it forever
                let stderr = match tokio::time::timeout(TERM_GRACE, &mut stderr_task).await {
                    Ok(r) => r.unwrap_or_default(),
                    Err(_) => {
                        stderr_task.abort();
                        String::new()
                    }
                };
                let success = status.unwrap_or(false);
                let _ = tx.send(ProcEvent::Exit { success, stderr }).await;
            }
            registry.map().remove(&key);
        });
        Ok(RunHandle { pid, events: rx })
    }
}

/// Frees the key when dropped.
struct Taken {
    registry: ProcessRegistry,
    key: String,
}

impl Drop for Taken {
    fn drop(&mut self) {
        self.registry.map().remove(&self.key);
    }
}

struct Place {
    taken: Taken,
    cancel: oneshot::Receiver<()>,
    leave: oneshot::Receiver<()>,
    notes: mpsc::UnboundedReceiver<String>,
}

impl Place {
    fn follow(self, pid: Option<u32>, link: Link) -> (RunHandle, mpsc::Sender<String>) {
        let (events, rx) = mpsc::channel(64);
        let (stdin, input) = mpsc::channel(16);
        let taken = self.taken;
        let wires = Wires {
            events: events.clone(),
            input,
            notes: self.notes,
            cancel: self.cancel,
            leave: self.leave,
        };
        tokio::spawn(async move {
            held::follow(link, pid, wires).await;
            // the key is free before the events end
            drop(taken);
            drop(events);
        });
        (RunHandle { pid, events: rx }, stdin)
    }

    /// The process has ended; `last` tells how, if it is known.
    fn over(self, past: Vec<Entry>, last: Option<Entry>) -> Attached {
        let (tx, events) = mpsc::channel(1);
        let last = match last {
            Some(Entry::Exit { success, stderr }) => Some(ProcEvent::Exit { success, stderr }),
            Some(Entry::Fault(m)) => Some(ProcEvent::Fault(m)),
            Some(Entry::Cancelled) => None,
            _ => Some(ProcEvent::Lost),
        };
        if let Some(e) = last {
            let _ = tx.try_send(e);
        }
        Attached {
            past,
            run: RunHandle { pid: None, events },
            stdin: mpsc::channel(1).0,
        }
    }
}
