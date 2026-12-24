//! Terminals: shells on servers, each over a connection of its own.
//!
//! A terminal lives in [`Terminals`] until it is closed. Its output goes to one reader at a
//! time; without one it is kept up to a limit, so that a reader that comes back (a tab shown
//! again, a phone unlocked) goes on where it was. One nobody reads for a while is closed.
use crate::client::{Connection, Stay, Timeouts, sign_in_to};
use crate::{CheckResult, Secret, Target};
use russh::{ChannelMsg, ChannelReadHalf, ChannelWriteHalf, client::Msg};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;
use tokio::sync::{Notify, mpsc};
use tokio::time::{Instant, sleep_until, timeout_at};
use ts_rs::TS;

/// Output kept for a reader that comes back.
const KEEP: usize = 256 * 1024;
/// With a reader this far behind, the server is not read until it catches up.
const BEHIND: u64 = 128 * 1024;
const CHUNK: usize = 32 * 1024;
const MAX_SIDE: u32 = 1000;
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub per_host: usize,
    pub total: usize,
    /// A terminal without a reader is closed after this, an ended one forgotten.
    pub unread: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            per_host: 8,
            total: 32,
            unread: Duration::from_secs(10 * 60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct Size {
    pub cols: u32,
    pub rows: u32,
}

impl Size {
    fn clamped(self) -> Self {
        Self {
            cols: self.cols.clamp(1, MAX_SIDE),
            rows: self.rows.clamp(1, MAX_SIDE),
        }
    }
}

/// How a terminal ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "reason", rename_all = "snake_case")]
#[ts(export, rename = "TerminalEnd")]
pub enum End {
    /// The shell exited; `null` when the server gave no code.
    Exited { code: Option<u32> },
    /// The connection to the server was lost.
    Lost,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "TerminalInfo")]
pub struct Info {
    pub id: String,
    pub host_id: String,
    pub name: String,
    pub ended: Option<End>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum OpenError {
    TooMany,
    /// The host was changed or removed meanwhile.
    Changed,
    /// The connection did not get to a shell.
    Check(CheckResult),
}

/// What a reader gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// `at`: how many bytes the terminal had written before these.
    Output {
        at: u64,
        data: Vec<u8>,
    },
    Ended(End),
    /// Another reader took over.
    Taken,
}

enum Input {
    Data(Vec<u8>),
    Resize(Size),
}

struct OutState {
    buf: VecDeque<u8>,
    /// Bytes written since the start; `buf` holds the last of them.
    written: u64,
    ended: Option<End>,
    /// Grows with every reader: only the newest one reads.
    reader: u64,
    /// The name that one gave.
    name: String,
    /// How far any reader got.
    seen: u64,
    /// How far that reader is; `None` when it left.
    read_to: Option<u64>,
    left_at: Instant,
}

struct Output {
    state: Mutex<OutState>,
    /// For the reader: there is output, an end, or another reader.
    fresh: Notify,
    /// For the terminal: the reader went on, came or left.
    read: Notify,
}

impl Output {
    fn new() -> Self {
        Self {
            state: Mutex::new(OutState {
                buf: VecDeque::new(),
                written: 0,
                ended: None,
                reader: 0,
                name: String::new(),
                seen: 0,
                read_to: None,
                left_at: Instant::now(),
            }),
            fresh: Notify::new(),
            read: Notify::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, OutState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Someone wants it, reading or not.
    fn used(&self) {
        self.state().left_at = Instant::now();
        self.read.notify_waiters();
    }

    fn push(&self, data: &[u8]) {
        let mut s = self.state();
        s.buf.extend(data);
        s.written += data.len() as u64;
        let extra = s.buf.len().saturating_sub(KEEP);
        s.buf.drain(..extra);
        drop(s);
        self.fresh.notify_waiters();
    }

    fn end(&self, end: End) {
        self.state().ended.get_or_insert(end);
        self.fresh.notify_waiters();
    }

    /// Returns when the reader is not too far behind, or there is none.
    async fn room(&self) {
        loop {
            let read = self.read.notified();
            tokio::pin!(read);
            read.as_mut().enable();
            {
                let s = self.state();
                if s.read_to.is_none_or(|r| s.written - r < BEHIND) {
                    return;
                }
            }
            read.await;
        }
    }

    /// Returns when nobody has read for `limit`.
    async fn unread(&self, limit: Duration) {
        loop {
            let read = self.read.notified();
            tokio::pin!(read);
            read.as_mut().enable();
            let due = {
                let s = self.state();
                s.read_to.is_none().then_some(s.left_at + limit)
            };
            match due {
                Some(t) if t <= Instant::now() => return,
                Some(t) => tokio::select! {
                    () = sleep_until(t) => {}
                    () = read => {}
                },
                None => read.await,
            }
        }
    }
}

/// Reads one terminal; dropping it leaves the terminal open.
pub struct Reader {
    out: Arc<Output>,
    me: u64,
    at: u64,
    seen: Option<u64>,
    done: bool,
}

impl Reader {
    /// Bytes that readers before this one got; `None` when it did not take over.
    pub fn seen(&self) -> Option<u64> {
        self.seen
    }

    /// The next event; `None` after the end or after another reader took over.
    pub async fn next(&mut self) -> Option<Event> {
        if self.done {
            return None;
        }
        let out = self.out.clone();
        loop {
            let fresh = out.fresh.notified();
            tokio::pin!(fresh);
            fresh.as_mut().enable();
            {
                let mut s = out.state();
                if s.reader != self.me {
                    self.done = true;
                    return Some(Event::Taken);
                }
                // What was handed out before is read by now.
                s.read_to = Some(self.at);
                let start = s.written - s.buf.len() as u64;
                self.at = self.at.max(start);
                let skip = (self.at - start) as usize;
                if skip < s.buf.len() {
                    let data: Vec<u8> = s.buf.iter().skip(skip).take(CHUNK).copied().collect();
                    let at = self.at;
                    self.at += data.len() as u64;
                    s.seen = s.seen.max(self.at);
                    drop(s);
                    out.read.notify_waiters();
                    return Some(Event::Output { at, data });
                }
                if let Some(e) = s.ended.clone() {
                    self.done = true;
                    return Some(Event::Ended(e));
                }
            }
            out.read.notify_waiters();
            fresh.await;
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let mut s = self.out.state();
        if s.reader == self.me {
            s.read_to = None;
            s.left_at = Instant::now();
            drop(s);
            self.out.read.notify_waiters();
        }
    }
}

/// Ends the task, and with it the connection it holds.
struct Task(tokio::task::JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Terminal {
    host_id: String,
    name: String,
    input: mpsc::Sender<Input>,
    out: Arc<Output>,
    /// Keeps the order in which terminals were opened.
    seq: u64,
    _task: Task,
}

impl Drop for Terminal {
    /// Whoever still reads it is told.
    fn drop(&mut self) {
        self.out.end(End::Lost);
    }
}

#[derive(Default)]
struct Table {
    open: HashMap<String, Terminal>,
    /// Per host: terminals on their way.
    opening: HashMap<String, usize>,
    /// Per host: how often its terminals were closed because it changed.
    changes: HashMap<String, u64>,
    seq: u64,
}

/// The terminals of this device. Dropping it closes them all.
pub struct Terminals {
    table: Arc<Mutex<Table>>,
    limits: Limits,
}

fn lock(t: &Mutex<Table>) -> MutexGuard<'_, Table> {
    t.lock().unwrap_or_else(|e| e.into_inner())
}

/// A place among the open terminals, given back when opening fails or is cancelled.
pub struct Place<'a> {
    table: &'a Arc<Mutex<Table>>,
    unread: Duration,
    host_id: &'a str,
    changes: u64,
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        let mut t = lock(self.table);
        if let Some(n) = t.opening.get_mut(self.host_id) {
            *n -= 1;
            if *n == 0 {
                t.opening.remove(self.host_id);
            }
        }
    }
}

impl Place<'_> {
    /// Connects, signs in and starts the user's shell. `given` as in [`crate::client::check`].
    pub async fn open(
        self,
        name: &str,
        target: Target,
        given: Option<Secret>,
        size: Size,
        times: Timeouts,
    ) -> Result<Info, OpenError> {
        let (conn, (read, write)) = connect(target, given, size.clamped(), times)
            .await
            .map_err(OpenError::Check)?;
        let id = uuid::Uuid::new_v4().simple().to_string();
        let (input, inputs) = mpsc::channel(64);
        let out = Arc::new(Output::new());
        let task = tokio::spawn(live(
            Shell {
                read,
                write,
                inputs,
                conn,
            },
            out.clone(),
            self.unread,
            Arc::downgrade(self.table),
            id.clone(),
        ));
        let info = Info {
            id: id.clone(),
            host_id: self.host_id.into(),
            name: name_of(name),
            ended: None,
        };
        let mut t = lock(self.table);
        t.seq += 1;
        let terminal = Terminal {
            host_id: self.host_id.into(),
            name: info.name.clone(),
            input,
            out,
            seq: t.seq,
            _task: Task(task),
        };
        if t.changes.get(self.host_id).copied().unwrap_or(0) != self.changes {
            drop(t);
            return Err(OpenError::Changed);
        }
        t.open.insert(id, terminal);
        drop(t);
        Ok(info)
    }
}

impl Default for Terminals {
    fn default() -> Self {
        Self::new(Limits::default())
    }
}

impl Terminals {
    pub fn new(limits: Limits) -> Self {
        Self {
            table: Arc::default(),
            limits,
        }
    }

    /// Takes a place for a terminal on `host_id`; ask for it before the host's data is read.
    pub fn place<'a>(&'a self, host_id: &'a str) -> Result<Place<'a>, OpenError> {
        let mut t = lock(&self.table);
        let live = |x: &&Terminal| x.out.state().ended.is_none();
        let here = t.open.values().filter(|x| x.host_id == host_id);
        let here = here.filter(live).count() + t.opening.get(host_id).unwrap_or(&0);
        let all = t.open.len() + t.opening.values().sum::<usize>();
        if here >= self.limits.per_host || all >= self.limits.total {
            return Err(OpenError::TooMany);
        }
        *t.opening.entry(host_id.into()).or_default() += 1;
        Ok(Place {
            table: &self.table,
            unread: self.limits.unread,
            host_id,
            changes: t.changes.get(host_id).copied().unwrap_or(0),
        })
    }

    /// In the order they were opened.
    pub fn list(&self) -> Vec<Info> {
        let t = lock(&self.table);
        let mut all: Vec<_> = t.open.iter().collect();
        all.sort_by_key(|(_, x)| x.seq);
        all.into_iter()
            .map(|(id, x)| Info {
                id: id.clone(),
                host_id: x.host_id.clone(),
                name: x.name.clone(),
                ended: x.out.state().ended.clone(),
            })
            .collect()
    }

    pub fn rename(&self, id: &str, name: &str) -> bool {
        let mut t = lock(&self.table);
        let Some(x) = t.open.get_mut(id) else {
            return false;
        };
        x.name = name_of(name);
        true
    }

    pub fn close(&self, id: &str) -> bool {
        lock(&self.table).open.remove(id).is_some()
    }

    /// The host was removed, or is another server now.
    pub fn close_host(&self, host_id: &str) {
        let mut t = lock(&self.table);
        *t.changes.entry(host_id.into()).or_default() += 1;
        t.open.retain(|_, x| x.host_id != host_id);
    }

    /// Reads from byte `from` on, or from the oldest one kept; an earlier reader is told and ends.
    /// `name` is the reader's own; with `resume` it goes on only if nobody else read since.
    pub fn read(&self, id: &str, from: u64, name: &str, resume: bool) -> Option<Reader> {
        let out = lock(&self.table).open.get(id)?.out.clone();
        let mut s = out.state();
        if resume && s.name != name {
            drop(s);
            return Some(Reader {
                out,
                me: 0,
                at: 0,
                seen: None,
                done: false,
            });
        }
        s.name = name.into();
        s.reader += 1;
        let at = from.min(s.written);
        s.read_to = Some(at);
        let (me, seen) = (s.reader, s.seen);
        drop(s);
        out.fresh.notify_waiters();
        out.read.notify_waiters();
        Some(Reader {
            out,
            me,
            at,
            seen: Some(seen),
            done: false,
        })
    }

    async fn send(&self, id: &str, i: Input) -> bool {
        let Some((tx, out)) = lock(&self.table)
            .open
            .get(id)
            .map(|x| (x.input.clone(), x.out.clone()))
        else {
            return false;
        };
        out.used();
        tx.send(i).await.is_ok()
    }

    /// Counts as reading it, for how long it is kept. False when it is not there.
    pub fn keep(&self, id: &str) -> bool {
        let out = lock(&self.table).open.get(id).map(|x| x.out.clone());
        out.is_some_and(|o| {
            o.used();
            true
        })
    }

    /// False when there is no such terminal or it has ended.
    pub async fn write(&self, id: &str, data: Vec<u8>) -> bool {
        self.send(id, Input::Data(data)).await
    }

    pub async fn resize(&self, id: &str, size: Size) -> bool {
        self.send(id, Input::Resize(size.clamped())).await
    }
}

fn name_of(name: &str) -> String {
    let n = crate::store::one_line(name);
    if n.is_empty() {
        return "Terminal".into();
    }
    n.chars().take(MAX_NAME).collect()
}

type Halves = (ChannelReadHalf, ChannelWriteHalf<Msg>);

async fn connect(
    target: Target,
    given: Option<Secret>,
    size: Size,
    times: Timeouts,
) -> Result<(Connection, Halves), CheckResult> {
    let end = Instant::now() + times.total;
    let conn = sign_in_to(target, given, times, Stay::Terminal).await?;
    let none = |error: &str| CheckResult::Unreachable {
        error: error.into(),
    };
    let start = async {
        let mut ch = conn.session.channel_open_session().await.ok()?;
        ch.request_pty(true, "xterm-256color", size.cols, size.rows, 0, 0, &[])
            .await
            .ok()?;
        ch.request_shell(true).await.ok()?;
        for _ in 0..2 {
            loop {
                match ch.wait().await? {
                    ChannelMsg::Success => break,
                    ChannelMsg::Failure | ChannelMsg::Close => return None,
                    _ => {}
                }
            }
        }
        Some(ch.split())
    };
    match timeout_at(end, start).await {
        Ok(Some(halves)) => Ok((conn, halves)),
        Ok(None) => Err(none("the server gives no terminal")),
        Err(_) => Err(none("no answer")),
    }
}

struct Shell {
    read: ChannelReadHalf,
    write: ChannelWriteHalf<Msg>,
    inputs: mpsc::Receiver<Input>,
    conn: Connection,
}

/// Runs a terminal to its end, then keeps its last output until nobody wants it.
async fn live(
    shell: Shell,
    out: Arc<Output>,
    unread: Duration,
    table: Weak<Mutex<Table>>,
    id: String,
) {
    let Shell {
        mut read,
        write,
        mut inputs,
        conn,
    } = shell;
    // Apart from each other: a server that does not take input must not stop the output it
    // waits to get rid of.
    let writing = async {
        while let Some(i) = inputs.recv().await {
            let sent = match i {
                Input::Data(d) => write.data_bytes(d).await,
                Input::Resize(s) => write.window_change(s.cols, s.rows, 0, 0).await,
            };
            if sent.is_err() {
                break;
            }
        }
        // The reading side tells how it ended.
        std::future::pending::<()>().await;
    };
    let reading = async {
        let mut end = End::Lost;
        loop {
            out.room().await;
            match read.wait().await {
                Some(ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. }) => {
                    out.push(&data);
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => {
                    end = End::Exited {
                        code: Some(exit_status),
                    };
                }
                Some(ChannelMsg::ExitSignal { .. }) => end = End::Exited { code: None },
                Some(ChannelMsg::Close) => {
                    if end == End::Lost {
                        end = End::Exited { code: None };
                    }
                    return end;
                }
                None => return end,
                Some(_) => {}
            }
        }
    };
    let ended = tokio::select! {
        end = reading => Some(end),
        () = writing => None,
        () = out.unread(unread) => None,
    };
    drop(inputs);
    drop(conn);
    if let Some(end) = ended {
        out.end(end);
        out.unread(unread).await;
    }
    if let Some(t) = table.upgrade() {
        // Drops this task's handle too; there is nothing left to do.
        lock(&t).open.remove(&id);
    }
}
