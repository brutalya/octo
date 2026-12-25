//! `/api/settings/files*`: where the Public folder lives, and opening files in other apps. Settings routes are never tunneled
//! (see `policy`), and these are not even part of the router member nodes are dispatched into.

use crate::node::Node;
use crate::{ApiError, ApiResult, Shared, blocking};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
use axum::{Json, Router};
use octo_core::CoreError;
use octo_core::files::root::{MoveStatus, RootError};
use octo_core::files::{drop_plain_copies, plain_copy};
use octo_core::storage::Space;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use ts_rs::TS;

/// Shows the OS folder picker; `Ok(None)` when the user cancels, `Err` with a message for the
/// user (e.g. missing storage access on Android). Called off the async runtime.
pub type PickFolder = Arc<dyn Fn() -> Result<Option<PathBuf>, String> + Send + Sync>;
/// Opens a folder in the OS file manager. Called off the async runtime.
pub type OpenFolder = Arc<dyn Fn(&Path) -> Result<(), String> + Send + Sync>;

/// Opens a file in another app of the device; `true`: ask which one, even if the user chose one
/// for good before. `Err` is a message for the user. Called off the async runtime.
pub type ShowFile = Arc<dyn Fn(&Path, bool) -> Result<(), String> + Send + Sync>;

/// "Open with": files opened in other apps of the device.
#[derive(Clone)]
pub struct OpenWith {
    /// Holds the decrypted copy of the Private file opened last. Only Octo can list or read it;
    /// the app of the user's choice gets that one file.
    pub dir: PathBuf,
    pub show: ShowFile,
}

/// What the device running the server can do natively; the desktop app fills it in.
#[derive(Clone, Default)]
pub struct NativeFolders {
    pub pick: Option<PickFolder>,
    /// Shows the OS file picker for an SSH key file, as `pick` does for a folder.
    pub pick_key: Option<PickFolder>,
    pub open: Option<OpenFolder>,
    pub open_with: Option<OpenWith>,
}

#[derive(Serialize, TS)]
#[ts(export)]
pub struct FilesView {
    /// The Public folder in use (absolute).
    pub public_dir: String,
    /// `POST /api/settings/files/pick` shows a native folder picker.
    pub can_pick: bool,
    /// `POST /api/settings/files/pick-key` shows a native file picker for an SSH key.
    pub can_pick_key: bool,
    /// `POST /api/settings/files/open` opens the Public folder in the file manager.
    pub can_open: bool,
    /// `POST /api/settings/files/open-with` opens a file in another app.
    pub can_open_with: bool,
    /// The user allows that for Private files too (setting `open_private`).
    pub open_private: bool,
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

/// A file on this device: at `path` in `space`, or `fid` of the shared folder or file `share`
/// (always Private).
#[derive(Deserialize)]
struct OpenWithBody {
    space: Space,
    path: String,
    #[serde(default)]
    share: Option<ShareFile>,
    #[serde(default)]
    choose: bool,
}

#[derive(Deserialize)]
struct ShareFile {
    id: String,
    fid: String,
}

#[derive(Clone)]
struct Ctx {
    hub: Shared,
    node: Option<Arc<Node>>,
    folders: NativeFolders,
    /// Held while a Private file is copied and handed over.
    opening: Arc<Mutex<()>>,
}

pub(crate) fn routes(hub: Shared, node: Option<Arc<Node>>, folders: NativeFolders) -> Router {
    Router::new()
        .route("/settings/files", get(view))
        .route("/settings/files/pick", post(pick))
        .route("/settings/files/pick-key", post(pick_key))
        .route("/settings/files/open", post(open))
        .route("/settings/files/open-with", post(open_with))
        .route("/settings/files/check", post(check))
        .route("/settings/files/root", post(set_root))
        .with_state(Ctx {
            hub,
            node,
            folders,
            opening: Arc::default(),
        })
}

pub(crate) fn status(e: &RootError) -> StatusCode {
    match e {
        RootError::Moving | RootError::Running => StatusCode::CONFLICT,
        RootError::Io(_) | RootError::Verify(_) => StatusCode::INTERNAL_SERVER_ERROR,
        _ => StatusCode::BAD_REQUEST,
    }
}

async fn view(State(c): State<Ctx>) -> Json<FilesView> {
    // Before the folder: a move that ends in between must not be "done" with the old folder.
    let status = c.hub.files_move_status();
    Json(FilesView {
        public_dir: c.hub.files().public_dir().to_string_lossy().into_owned(),
        can_pick: c.folders.pick.is_some(),
        can_pick_key: c.folders.pick_key.is_some(),
        can_open: c.folders.open.is_some(),
        can_open_with: c.folders.open_with.is_some(),
        open_private: c.hub.open_private(),
        status,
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
    picked(c.folders.pick).await
}

async fn pick_key(State(c): State<Ctx>) -> Response {
    picked(c.folders.pick_key).await
}

async fn picked(hook: Option<PickFolder>) -> Response {
    let Some(pick) = hook else {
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

async fn open_with(State(c): State<Ctx>, Json(b): Json<OpenWithBody>) -> Response {
    let Some(app) = c.folders.open_with.clone() else {
        return not_here();
    };
    let private = b.space == Space::Private || b.share.is_some();
    if private && !c.hub.open_private() {
        let msg = "Private files are not opened in other apps; allow it in Settings, Files";
        return (StatusCode::FORBIDDEN, Json(json!({"error": msg}))).into_response();
    }
    if private {
        return match open_private(&c, b, app).await {
            Ok(r) => r,
            Err(e) => e.into_response(),
        };
    }
    let files = c.hub.files().clone();
    match blocking(move || files.public_path(&b.path)).await {
        Ok(path) => shown(native(move || (app.show)(&path, b.choose)).await),
        Err(e) => e.into_response(),
    }
}

fn shown(r: Result<(), Box<Response>>) -> Response {
    match r {
        Ok(()) => Json(json!({})).into_response(),
        Err(r) => *r,
    }
}

/// Decrypts a Private file and opens the copy. One at a time, until the other app has it: the
/// next copy replaces this one.
async fn open_private(c: &Ctx, b: OpenWithBody, app: OpenWith) -> Result<Response, ApiError> {
    let name = b.path.rsplit('/').next().unwrap_or_default().to_string();
    if name.is_empty() || name == "." || name == ".." || name.contains(['\\', '\0']) {
        return Err(CoreError::Invalid("bad file name").into());
    }
    let (size, mut reader) = match &b.share {
        Some(s) => {
            let node = c.node.as_ref().ok_or(CoreError::NotFound)?;
            node.share_content(&s.id, &s.fid).await?
        }
        None => {
            let files = c.hub.files().clone();
            blocking(move || files.open_read(Space::Private, &b.path)).await?
        }
    };
    let opening = c.opening.clone();
    let r = native(move || {
        let _one = opening.lock().unwrap_or_else(|e| e.into_inner());
        let path = match plain_copy(&app.dir, &name, size, &mut reader) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        (app.show)(&path, b.choose).inspect_err(|_| {
            if let Err(e) = drop_plain_copies(&app.dir) {
                eprintln!("octo: cannot remove the copy of a file: {e}");
            }
        })?;
        Ok(Ok(()))
    });
    Ok(match r.await {
        Ok(Ok(())) => shown(Ok(())),
        Ok(Err(e)) => return Err(e.into()),
        Err(r) => shown(Err(r)),
    })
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
