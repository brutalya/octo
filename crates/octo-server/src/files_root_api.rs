//! `/api/settings/files*`: where the Public folder lives. Settings routes are never tunneled
//! (see `policy`), and these are not even part of the router member nodes are dispatched into.

use crate::{ApiError, ApiResult, Shared, blocking};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use octo_core::CoreError;
use octo_core::files::root::{MoveStatus, RootError};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use ts_rs::TS;

/// Shows the OS folder picker; `Ok(None)` when the user cancels, `Err` with a message for the
/// user (e.g. missing storage access on Android). Called off the async runtime.
pub type PickFolder = Arc<dyn Fn() -> Result<Option<PathBuf>, String> + Send + Sync>;
/// Opens a folder in the OS file manager. Called off the async runtime.
pub type OpenFolder = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// What the device running the server can do natively; the desktop app fills it in.
#[derive(Clone, Default)]
pub struct NativeFolders {
    pub pick: Option<PickFolder>,
    pub open: Option<OpenFolder>,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct FilesView {
    /// The Public folder in use (absolute).
    pub public_dir: String,
    /// `POST /api/settings/files/pick` shows a native folder picker.
    pub can_pick: bool,
    /// `POST /api/settings/files/open` opens the Public folder in the file manager.
    pub can_open: bool,
    pub status: MoveStatus,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct PickedFolder {
    /// `null` when the picker was cancelled.
    pub path: Option<String>,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct FilesRootCheck {
    /// The picked folder for display (`~` for the home folder).
    pub display: String,
    /// The new Public folder, `<picked>/octo/public`.
    pub public_dir: String,
    pub current: octo_core::files::root::Tally,
    pub target: octo_core::files::root::Tally,
}

#[derive(Deserialize)]
struct PathBody {
    path: PathBuf,
}

#[derive(Deserialize)]
struct RootBody {
    path: PathBuf,
    #[serde(rename = "move")]
    move_files: bool,
}

#[derive(Clone)]
struct Ctx {
    hub: Shared,
    folders: NativeFolders,
}

pub(crate) fn routes(hub: Shared, folders: NativeFolders) -> Router {
    Router::new()
        .route("/settings/files", get(view))
        .route("/settings/files/pick", post(pick))
        .route("/settings/files/open", post(open))
        .route("/settings/files/check", post(check))
        .route("/settings/files/root", post(set_root))
        .with_state(Ctx { hub, folders })
}

pub(crate) fn status(e: &RootError) -> StatusCode {
    match e {
        RootError::Moving | RootError::Running => StatusCode::CONFLICT,
        RootError::Io(_) | RootError::Verify(_) => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    }
}

async fn view(State(c): State<Ctx>) -> Json<FilesView> {
    Json(FilesView {
        public_dir: c.hub.files().public_dir().to_string_lossy().into_owned(),
        can_pick: c.folders.pick.is_some(),
        can_open: c.folders.open.is_some(),
        status: c.hub.files_move_status(),
    })
}

fn not_here() -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({"error": "not available on this device"})),
    )
        .into_response()
}

type Response = axum::response::Response;

/// Runs a native hook off the runtime; its error is a message for the user.
async fn native<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, Box<Response>> {
    match tokio::task::spawn_blocking(f).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(msg)) => Err(Box::new(
            (StatusCode::BAD_REQUEST, Json(json!({"error": msg}))).into_response(),
        )),
        Err(e) => {
            eprintln!("octo: folder dialog failed: {e}");
            Err(Box::new(
                ApiError::Core(CoreError::Internal("task failed")).into_response(),
            ))
        }
    }
}

async fn pick(State(c): State<Ctx>) -> Response {
    let Some(pick) = c.folders.pick else {
        return not_here();
    };
    match native(move || pick()).await {
        Ok(p) => Json(PickedFolder {
            path: p.map(|p| p.to_string_lossy().into_owned()),
        })
        .into_response(),
        Err(r) => *r,
    }
}

async fn open(State(c): State<Ctx>) -> Response {
    let Some(open) = c.folders.open else {
        return not_here();
    };
    let dir = c.hub.files().public_dir();
    match native(move || open(&dir)).await {
        Ok(()) => Json(json!({})).into_response(),
        Err(r) => *r,
    }
}

async fn check(State(c): State<Ctx>, Json(b): Json<PathBody>) -> ApiResult<Json<FilesRootCheck>> {
    let r = blocking(move || c.hub.check_files_root(&b.path)).await?;
    Ok(Json(FilesRootCheck {
        display: r.display,
        public_dir: r.public_dir.to_string_lossy().into_owned(),
        current: r.current,
        target: r.target,
    }))
}

async fn set_root(State(c): State<Ctx>, Json(b): Json<RootBody>) -> ApiResult<Json<MoveStatus>> {
    // a move continues on tokio's blocking pool; the UI polls the view
    let hub = c.hub;
    Ok(Json(
        blocking(move || hub.set_files_root(&b.path, b.move_files)).await?,
    ))
}
