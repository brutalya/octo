//! Open approval requests of running threads (`confirm` mode: Claude, Antigravity).
use crate::providers::AgentEvent;
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use ts_rs::TS;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct PendingApproval {
    pub id: String,
    pub tool: String,
    pub summary: String,
    /// Full tool input as pretty JSON (below the agent's own title, if it gave one), at
    /// most 4000 chars.
    pub detail: String,
}

const SUMMARY_MAX: usize = 200;

/// Input keys that name what a tool acts on: Claude's, then agy's (`rawInput` over ACP).
const KEYS: [&str; 12] = [
    "command",
    "file_path",
    "url",
    "pattern",
    "path",
    "query",
    "CommandLine",
    "TargetFile",
    "AbsolutePath",
    "DirectoryPath",
    "SearchPath",
    "Url",
];

fn key_input(input: &Value) -> Option<&str> {
    KEYS.iter()
        .find_map(|k| input[*k].as_str())
        .filter(|s| !s.is_empty())
}

/// Tool name plus a short form of the input (command / file path / url), at most 200 chars.
pub fn summarize(tool: &str, input: &Value) -> String {
    let full = match key_input(input) {
        Some(k) => format!("{tool}: {k}"),
        None => tool.to_string(),
    };
    one_line(&full)
}

/// As `summarize`, but an input without a known key is shown as compact JSON instead of
/// being dropped: the summary always comes from what the tool will actually get.
pub(crate) fn summarize_input(tool: &str, input: &Value) -> String {
    let empty = match input {
        Value::Null => true,
        Value::Object(m) => m.is_empty(),
        _ => false,
    };
    if empty || key_input(input).is_some() {
        return summarize(tool, input);
    }
    let compact = serde_json::to_string(input).unwrap_or_default();
    one_line(&format!("{tool}: {compact}"))
}

/// One line (no markdown can be forged through newlines), at most `SUMMARY_MAX` chars.
fn one_line(s: &str) -> String {
    let joined = s.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(SUMMARY_MAX).collect()
}

const DETAIL_MAX: usize = 4000;

fn detail_of(title: Option<&str>, input: &Value) -> String {
    let json = serde_json::to_string_pretty(input).unwrap_or_default();
    let full = match title.map(one_line).filter(|t| !t.is_empty()) {
        Some(t) => format!("{t}\n\n{json}"),
        None => json,
    };
    if full.chars().count() <= DETAIL_MAX {
        return full;
    }
    let mut s: String = full.chars().take(DETAIL_MAX - 1).collect();
    s.push('…');
    s
}

struct Entry {
    approval: PendingApproval,
    tx: oneshot::Sender<bool>,
}

type Open = HashMap<String, Vec<Entry>>;

/// Per hub. Requests are denied on timeout. On `cancel_thread` (Stop, run end) they end
/// with no decision: the receiver sees a closed channel, which is not reported as a deny.
pub struct ApprovalBroker {
    timeout: Duration,
    open: Arc<Mutex<Open>>,
}

fn lock(m: &Mutex<Open>) -> MutexGuard<'_, Open> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn take(open: &Mutex<Open>, thread: &str, id: &str) -> Option<Entry> {
    let mut g = lock(open);
    let list = g.get_mut(thread)?;
    let i = list.iter().position(|e| e.approval.id == id)?;
    let e = list.remove(i);
    if list.is_empty() {
        g.remove(thread);
    }
    Some(e)
}

impl ApprovalBroker {
    /// Another handle on the same open requests.
    pub fn clone_handle(&self) -> Self {
        Self {
            timeout: self.timeout,
            open: self.open.clone(),
        }
    }

    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            open: Arc::default(),
        }
    }

    /// Registers a request; the receiver yields the decision (`false` = deny) or an error
    /// when the request ended undecided (cancel, forget). Must be
    /// called inside a tokio runtime (the timeout runs as a task).
    pub fn request(
        &self,
        thread: &str,
        tool: &str,
        input: &Value,
    ) -> (PendingApproval, oneshot::Receiver<bool>) {
        self.open_request(thread, tool, summarize(tool, input), detail_of(None, input))
    }

    /// As `request`, for an agent that also gives a `title` (agy over ACP). The title and
    /// any text inside the input are the agent's own words and may not match what runs, so
    /// the summary comes only from the input (its command / path / url, else the input as
    /// JSON); the title is shown as the first line of the detail.
    pub fn request_titled(
        &self,
        thread: &str,
        tool: &str,
        title: Option<&str>,
        input: &Value,
    ) -> (PendingApproval, oneshot::Receiver<bool>) {
        let summary = summarize_input(tool, input);
        self.open_request(thread, tool, summary, detail_of(title, input))
    }

    fn open_request(
        &self,
        thread: &str,
        tool: &str,
        summary: String,
        detail: String,
    ) -> (PendingApproval, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        let approval = PendingApproval {
            id: uuid::Uuid::new_v4().to_string(),
            tool: tool.to_string(),
            summary,
            detail,
        };
        lock(&self.open)
            .entry(thread.to_string())
            .or_default()
            .push(Entry {
                approval: approval.clone(),
                tx,
            });
        let open = self.open.clone();
        let (thread, id, timeout) = (thread.to_string(), approval.id.clone(), self.timeout);
        tokio::spawn(async move {
            tokio::time::sleep(timeout).await;
            if let Some(e) = take(&open, &thread, &id) {
                let _ = e.tx.send(false);
            }
        });
        (approval, rx)
    }

    pub fn pending(&self, thread: &str) -> Vec<PendingApproval> {
        lock(&self.open)
            .get(thread)
            .map(|l| l.iter().map(|e| e.approval.clone()).collect())
            .unwrap_or_default()
    }

    /// `false` if the request is unknown, already decided, or belongs to another thread.
    pub fn resolve(&self, thread: &str, id: &str, allow: bool) -> bool {
        match take(&self.open, thread, id) {
            Some(e) => {
                let _ = e.tx.send(allow);
                true
            }
            None => false,
        }
    }

    /// Shows a request in the UIs and waits for its end; `None`: it ended undecided. If the
    /// caller goes away while waiting, the request is forgotten.
    pub(crate) async fn ask(
        &self,
        thread: &str,
        (p, rx): (PendingApproval, oneshot::Receiver<bool>),
        events: &mpsc::Sender<AgentEvent>,
    ) -> Option<bool> {
        let mut guard = Unasked {
            broker: self.clone_handle(),
            thread: thread.to_string(),
            id: p.id.clone(),
            events: events.clone(),
            armed: true,
        };
        let id = p.id.clone();
        let _ = events
            .send(AgentEvent::Approval {
                id: p.id,
                tool: p.tool,
                summary: p.summary,
                detail: p.detail,
            })
            .await;
        let decision = rx.await.ok();
        guard.armed = false;
        let _ = events.send(AgentEvent::ApprovalDone { id }).await;
        decision
    }

    /// Drops an open request without deciding it (its receiver sees a closed channel).
    pub fn forget(&self, thread: &str, id: &str) {
        let _ = take(&self.open, thread, id);
    }

    /// Ends every open request of the thread undecided (dropping the senders).
    pub fn cancel_thread(&self, thread: &str) {
        drop(lock(&self.open).remove(thread));
    }
}

/// A request whose caller may go away before it is decided.
struct Unasked {
    broker: ApprovalBroker,
    thread: String,
    id: String,
    events: mpsc::Sender<AgentEvent>,
    armed: bool,
}

impl Drop for Unasked {
    fn drop(&mut self) {
        if self.armed {
            self.broker.forget(&self.thread, &self.id);
            let _ = self.events.try_send(AgentEvent::ApprovalDone {
                id: self.id.clone(),
            });
        }
    }
}
