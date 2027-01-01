//! Updates of the program itself: looks for a new version, downloads it, waits until nothing
//! would be lost, and installs it. How each of these is done is given by the program
//! (`Updater`); the desktop app uses Tauri's updater.
use crate::{ApiResult, Shared};
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use octo_core::providers::ProviderKind;
use serde::Serialize;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::watch;
use ts_rs::TS;

/// How often a program that stays open looks for a new version.
const EVERY: Duration = Duration::from_secs(6 * 3600);
/// The same after a check that failed, for example before the Wi-Fi was up.
const SOON: Duration = Duration::from_secs(300);
/// How often it asks whether the reply it waits for has come.
const AGAIN: Duration = Duration::from_millis(500);

/// A step's result; an error is a short reason for the user ("no connection").
pub type Step<T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send>>;
/// Called with the bytes that came and, when known, all bytes.
pub type Progress = Box<dyn Fn(u64, Option<u64>) + Send + Sync>;

/// A newer version than this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: String,
    /// The page that tells what is new; downloads are there too.
    pub page: String,
}

/// What the program can do.
#[derive(Clone)]
pub struct Updater {
    /// `None`: this version is the newest.
    pub check: Arc<dyn Fn() -> Step<Option<Release>> + Send + Sync>,
    /// Downloads what `check` found and makes sure that it is the released one.
    pub download: Arc<dyn Fn(Progress) -> Step<()> + Send + Sync>,
    /// Installs what was downloaded. It may end this program (Windows).
    pub install: Arc<dyn Fn() -> Step<()> + Send + Sync>,
    /// Starts the installed program in place of this one.
    pub restart: Arc<dyn Fn() + Send + Sync>,
    /// False for a copy that cannot replace itself; it only tells of a new version.
    pub can_install: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export)]
pub enum UpdateState {
    Checking,
    Current,
    Available {
        next: String,
        page: String,
        can_install: bool,
    },
    Downloading {
        next: String,
        #[ts(type = "number")]
        done: u64,
        #[ts(type = "number | null")]
        total: Option<u64>,
    },
    /// Ready; a reply comes that only this Octo can receive, or (`provider` is null) a node or
    /// relay is being set up on a server.
    Waiting {
        next: String,
        provider: Option<ProviderKind>,
    },
    Installing {
        next: String,
    },
    /// `next`: the version that was not installed; `null` when looking for one failed.
    Failed {
        next: Option<String>,
        error: String,
    },
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct UpdateView {
    pub version: String,
    /// Agents at work now; they go on during an update.
    pub agents: usize,
    /// Open terminals of servers; they are closed by an update.
    pub terminals: usize,
    pub update: UpdateState,
}

pub struct Updates {
    hub: Shared,
    updater: Updater,
    state: watch::Sender<UpdateState>,
    /// The version found last.
    found: Mutex<Option<Release>>,
    /// True ends the update that is under way.
    cancel: watch::Sender<bool>,
    /// The new version is installed and about to start.
    installed: AtomicBool,
    work: OnceLock<Work>,
}

/// What else would end with this program.
struct Work {
    terminals: Box<dyn Fn() -> usize + Send + Sync>,
    on_server: Box<dyn Fn() -> bool + Send + Sync>,
}

impl Updates {
    pub fn new(hub: Shared, updater: Updater) -> Arc<Self> {
        Arc::new(Self {
            hub,
            updater,
            state: watch::channel(UpdateState::Current).0,
            found: Mutex::default(),
            cancel: watch::channel(false).0,
            installed: AtomicBool::new(false),
            work: OnceLock::new(),
        })
    }

    pub(crate) fn mind(
        &self,
        terminals: impl Fn() -> usize + Send + Sync + 'static,
        on_server: impl Fn() -> bool + Send + Sync + 'static,
    ) {
        let _ = self.work.set(Work {
            terminals: Box::new(terminals),
            on_server: Box::new(on_server),
        });
    }

    fn on_server(&self) -> bool {
        self.work.get().is_some_and(|w| (w.on_server)())
    }

    /// Looks for a new version now and every few hours, as long as this is kept.
    pub fn watch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(updates) = me.upgrade() else { return };
                let looked = updates.check().await;
                drop(updates);
                tokio::time::sleep(if looked { EVERY } else { SOON }).await;
            }
        });
    }

    fn found(&self) -> Option<Release> {
        self.found.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn available(&self) -> UpdateState {
        match self.found() {
            Some(r) => UpdateState::Available {
                next: r.version,
                page: r.page,
                can_install: self.updater.can_install,
            },
            None => UpdateState::Current,
        }
    }

    /// Moves on from a state in which nothing is under way; false when something is.
    fn begin(&self, f: impl FnOnce() -> UpdateState) -> bool {
        self.state.send_if_modified(|s| {
            let free = matches!(
                s,
                UpdateState::Current | UpdateState::Available { .. } | UpdateState::Failed { .. }
            );
            if free {
                *s = f();
            }
            free
        })
    }

    /// False when it could not look.
    pub async fn check(&self) -> bool {
        if !self.begin(|| UpdateState::Checking) {
            return true;
        }
        let mut looked = true;
        let next = match (self.updater.check)().await {
            Ok(found) => {
                *self.found.lock().unwrap_or_else(|e| e.into_inner()) = found;
                self.available()
            }
            Err(error) => {
                looked = false;
                match self.available() {
                    // what was found before is still there
                    UpdateState::Current => UpdateState::Failed { next: None, error },
                    found => found,
                }
            }
        };
        self.state.send_replace(next);
        looked
    }

    /// Starts the update to the version that was found; false when there is none, this copy
    /// cannot install it, or an update is under way.
    pub fn start(self: &Arc<Self>) -> bool {
        let Some(r) = self.found().filter(|_| self.updater.can_install) else {
            return false;
        };
        let first = UpdateState::Downloading {
            next: r.version.clone(),
            done: 0,
            total: None,
        };
        if !self.begin(|| first) {
            return false;
        }
        self.cancel.send_replace(false);
        let me = self.clone();
        tokio::spawn(async move {
            let failed = match me.get_ready(&r.version).await {
                Ok(true) => match (me.updater.install)().await {
                    Ok(()) => {
                        me.installed.store(true, SeqCst);
                        (me.updater.restart)();
                        return;
                    }
                    Err(e) => {
                        me.hub.take_back().await;
                        e
                    }
                },
                Ok(false) => {
                    me.state.send_replace(me.available());
                    return;
                }
                Err(e) => e,
            };
            me.state.send_replace(UpdateState::Failed {
                next: Some(r.version),
                error: failed,
            });
        });
        true
    }

    /// Downloads, then hands the running agents over once nothing else is under way. False when
    /// it was cancelled; the agents are not handed over then.
    async fn get_ready(self: &Arc<Self>, next: &str) -> Result<bool, String> {
        let mut cancel = self.cancel.subscribe();
        let mut cancelled = async move || {
            let _ = cancel.wait_for(|c| *c).await;
        };
        let (me, version) = (Arc::downgrade(self), next.to_string());
        let progress: Progress = Box::new(move |done, total| {
            let Some(me) = me.upgrade() else { return };
            me.state.send_if_modified(|s| {
                let on = matches!(s, UpdateState::Downloading { .. });
                if on {
                    *s = UpdateState::Downloading {
                        next: version.clone(),
                        done,
                        total,
                    };
                }
                on
            });
        });
        tokio::select! {
            biased;
            () = cancelled() => return Ok(false),
            r = (self.updater.download)(progress) => r?,
        }
        loop {
            let provider = self.hub.answers_here();
            if provider.is_some() || self.on_server() {
                self.state.send_replace(UpdateState::Waiting {
                    next: next.to_string(),
                    provider,
                });
            } else if self.hub.hand_over().await {
                // Cancelled, or something began on a server, while the agents were handed over.
                if !self.on_server() && self.install_now(next) {
                    return Ok(true);
                }
                self.hub.take_back().await;
            }
            tokio::select! {
                () = cancelled() => return Ok(false),
                () = tokio::time::sleep(AGAIN) => {}
            }
        }
    }

    /// From here on it cannot be cancelled; false when it was.
    fn install_now(&self, next: &str) -> bool {
        self.state.send_if_modified(|s| {
            let go = !*self.cancel.borrow();
            if go {
                *s = UpdateState::Installing {
                    next: next.to_string(),
                };
            }
            go
        })
    }

    /// Ends an update that is not being installed yet.
    pub fn cancel(&self) {
        // under the lock of the state, like `install_now`
        self.state.send_if_modified(|s| {
            if matches!(
                s,
                UpdateState::Downloading { .. } | UpdateState::Waiting { .. }
            ) {
                self.cancel.send_replace(true);
            }
            false
        });
    }

    /// This program is being closed. Unless the new version takes its place, the agents that
    /// were handed over are taken back, so that they end with it.
    pub async fn close(&self) {
        let installing = matches!(*self.state.borrow(), UpdateState::Installing { .. });
        if installing && !self.installed.load(SeqCst) {
            self.hub.take_back().await;
        }
    }

    pub fn view(&self) -> UpdateView {
        UpdateView {
            version: crate::version().to_string(),
            agents: self.hub.agents_at_work(),
            terminals: self.work.get().map_or(0, |w| (w.terminals)()),
            update: self.state.borrow().clone(),
        }
    }
}

/// For this device only: like the other routes outside `local_api`, no member node reaches them.
/// Without an updater there is only `GET /update`, which answers `null`.
pub(crate) fn routes(updates: Option<Arc<Updates>>) -> Router {
    let Some(updates) = updates else {
        return Router::new().route("/update", get(|| async { Json(None::<UpdateView>) }));
    };
    Router::new()
        .route("/update", get(view))
        .route("/update/check", post(check))
        .route("/update/start", post(start))
        .route("/update/cancel", post(cancel))
        .with_state(updates)
}

async fn view(State(u): State<Arc<Updates>>) -> Json<UpdateView> {
    Json(u.view())
}

async fn check(State(u): State<Arc<Updates>>) -> Json<UpdateView> {
    // a page that goes away must not leave it at "checking"
    let me = u.clone();
    let _ = tokio::spawn(async move { me.check().await }).await;
    Json(u.view())
}

async fn start(State(u): State<Arc<Updates>>) -> ApiResult<Json<UpdateView>> {
    if !u.start() {
        return Err(octo_core::CoreError::Conflict("no update to start").into());
    }
    Ok(Json(u.view()))
}

async fn cancel(State(u): State<Arc<Updates>>) -> StatusCode {
    u.cancel();
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;
    use octo_core::{Config, Hub};

    fn updates(dir: &std::path::Path) -> Arc<Updates> {
        let hub = Hub::new(Config::new(Some(dir.join("data"))), "test-node").unwrap();
        let found = Release {
            version: "9.9.9".into(),
            page: String::new(),
        };
        let updater = Updater {
            check: Arc::new(move || {
                let r = found.clone();
                Box::pin(async { Ok(Some(r)) })
            }),
            download: Arc::new(|_| Box::pin(async { Ok(()) })),
            install: Arc::new(|| Box::pin(async { Ok(()) })),
            restart: Arc::new(|| {}),
            can_install: true,
        };
        Updates::new(Arc::new(hub), updater)
    }

    async fn state(u: &Updates, f: impl Fn(&UpdateState) -> bool) {
        let mut s = u.state.subscribe();
        tokio::time::timeout(Duration::from_secs(10), s.wait_for(|s| f(s)))
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn waits_for_work_on_a_server_and_counts_terminals() {
        let dir = tempfile::tempdir().unwrap();
        let u = updates(dir.path());
        let busy = Arc::new(AtomicBool::new(true));
        let b = busy.clone();
        u.mind(|| 2, move || b.load(SeqCst));
        assert_eq!(u.view().terminals, 2);
        u.check().await;
        assert!(u.start());
        state(&u, |s| {
            matches!(s, UpdateState::Waiting { provider: None, .. })
        })
        .await;
        busy.store(false, SeqCst);
        state(&u, |s| matches!(s, UpdateState::Installing { .. })).await;
    }

    #[tokio::test]
    async fn a_cancel_is_kept_until_the_installation_begins_and_refused_after() {
        let dir = tempfile::tempdir().unwrap();
        let u = updates(dir.path());
        let downloading = UpdateState::Downloading {
            next: "9.9.9".into(),
            done: 0,
            total: None,
        };
        u.state.send_replace(downloading.clone());
        u.cancel();
        assert!(!u.install_now("9.9.9"));
        assert_eq!(*u.state.borrow(), downloading);
        u.cancel.send_replace(false);
        assert!(u.install_now("9.9.9"));
        u.cancel();
        assert!(!*u.cancel.borrow());
    }
}
