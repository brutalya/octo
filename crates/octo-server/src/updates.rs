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
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use ts_rs::TS;

/// How often a program that stays open looks for a new version.
const EVERY: Duration = Duration::from_secs(6 * 3600);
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
    /// Installs what was downloaded and starts it in place of this program: it returns only
    /// when that failed.
    pub install: Arc<dyn Fn() -> Step<()> + Send + Sync>,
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
    /// Ready; a reply comes that only this Octo can receive.
    Waiting {
        next: String,
        provider: ProviderKind,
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
}

impl Updates {
    pub fn new(hub: Shared, updater: Updater) -> Arc<Self> {
        Arc::new(Self {
            hub,
            updater,
            state: watch::channel(UpdateState::Current).0,
            found: Mutex::default(),
            cancel: watch::channel(false).0,
        })
    }

    /// Looks for a new version now and every few hours, as long as this is kept.
    pub fn watch(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(updates) = me.upgrade() else { return };
                updates.check().await;
                drop(updates);
                tokio::time::sleep(EVERY).await;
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

    pub async fn check(&self) {
        if !self.begin(|| UpdateState::Checking) {
            return;
        }
        let next = match (self.updater.check)().await {
            Ok(found) => {
                *self.found.lock().unwrap_or_else(|e| e.into_inner()) = found;
                self.available()
            }
            Err(error) => UpdateState::Failed { next: None, error },
        };
        self.state.send_replace(next);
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
                Ok(true) => {
                    me.state.send_replace(UpdateState::Installing {
                        next: r.version.clone(),
                    });
                    let failed = (me.updater.install)().await.err();
                    me.hub.take_back().await;
                    failed.unwrap_or_else(|| "it did not start".into())
                }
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
            if let Some(provider) = self.hub.answers_here() {
                self.state.send_replace(UpdateState::Waiting {
                    next: next.to_string(),
                    provider,
                });
            } else if self.hub.hand_over().await {
                return Ok(true);
            }
            tokio::select! {
                () = cancelled() => return Ok(false),
                () = tokio::time::sleep(AGAIN) => {}
            }
        }
    }

    /// Ends an update that is not being installed yet.
    pub fn cancel(&self) {
        if matches!(
            *self.state.borrow(),
            UpdateState::Downloading { .. } | UpdateState::Waiting { .. }
        ) {
            self.cancel.send_replace(true);
        }
    }

    pub fn view(&self) -> UpdateView {
        UpdateView {
            version: crate::version().to_string(),
            agents: self.hub.agents_at_work(),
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
