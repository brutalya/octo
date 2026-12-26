//! Local API of the share units (`/api/shares`, docs/private-folders.md). Not reachable through
//! the tunnel: only this device's own UI uses it.
use crate::bridge;
use crate::node::{Node, NodeError};
use axum::extract::multipart::MultipartError;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use octo_core::files::FilesError;
use octo_core::shares::{ShareError, Ver};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

type N = State<Arc<Node>>;
type R<T> = Result<T, NodeError>;

pub(crate) fn routes(node: Arc<Node>) -> Router {
    Router::new()
        .route("/shares", get(list).post(create))
        .route("/shares/{id}", axum::routing::patch(patch))
        .route("/shares/{id}/members", post(add_member))
        .route(
            "/shares/{id}/members/{node}",
            axum::routing::delete(remove_member),
        )
        .route("/shares/{id}/leave", post(leave))
        .route(
            "/shares/{id}/files",
            get(files)
                .post(upload)
                // streamed: no limit besides the free disk space
                .layer(DefaultBodyLimit::disable()),
        )
        .route(
            "/shares/{id}/files/{fid}",
            get(details).patch(rename).delete(delete),
        )
        .route("/shares/{id}/files/{fid}/fetch", post(fetch))
        .route("/shares/{id}/files/{fid}/update", post(update))
        .route("/shares/{id}/files/{fid}/keep", post(keep))
        .route("/shares/{id}/files/{fid}/copy", post(copy))
        .route("/shares/{id}/files/{fid}/content", get(content))
        .route("/shares/{id}/fetch", post(fetch_dir))
        .route("/shares/{id}/dir", post(mkdir))
        .with_state(node)
}

/// HTTP status of a files error.
pub(crate) fn files_status(f: &FilesError) -> StatusCode {
    match f {
        FilesError::NotFound => StatusCode::NOT_FOUND,
        FilesError::Exists
        | FilesError::NotEmpty
        | FilesError::Moving
        | FilesError::Changed
        | FilesError::Busy
        | FilesError::KeepsAll
        | FilesError::Unavailable => StatusCode::CONFLICT,
        FilesError::Path(_)
        | FilesError::IsDir
        | FilesError::NotDir
        | FilesError::HashMismatch
        | FilesError::Invalid => StatusCode::BAD_REQUEST,
        FilesError::NoSpace { .. } => StatusCode::INSUFFICIENT_STORAGE,
        FilesError::Crypto(_) | FilesError::Corrupt | FilesError::Serialize | FilesError::Io(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }
}

/// 507 `{error, code: "insufficient_space", needed, free}` when `f` is a lack of disk space.
pub(crate) fn no_space(f: &FilesError) -> Option<axum::response::Response> {
    use axum::response::IntoResponse;
    let FilesError::NoSpace { needed, free } = f else {
        return None;
    };
    let body = serde_json::json!({
        "error": f.to_string(),
        "code": "insufficient_space",
        "needed": needed,
        "free": free,
    });
    Some((StatusCode::INSUFFICIENT_STORAGE, axum::Json(body)).into_response())
}

/// HTTP status of a share error.
pub(crate) fn status(e: &ShareError) -> StatusCode {
    match e {
        ShareError::NotFound => StatusCode::NOT_FOUND,
        ShareError::Invalid(_) => StatusCode::BAD_REQUEST,
        ShareError::Conflict(_) | ShareError::Key => StatusCode::CONFLICT,
        ShareError::NotMember => StatusCode::FORBIDDEN,
        ShareError::Offline => StatusCode::BAD_GATEWAY,
        ShareError::Files(f) => files_status(f),
    }
}

#[derive(Deserialize)]
struct CreateBody {
    from_path: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct PatchBody {
    name: Option<String>,
    autosync: Option<bool>,
    mount: Option<String>,
}

#[derive(Deserialize)]
struct MemberBody {
    node_id: String,
}

#[derive(Deserialize)]
struct PathBody {
    path: String,
}

#[derive(Deserialize)]
struct VerBody {
    ver: Ver,
}

#[derive(Deserialize)]
struct PathQuery {
    #[serde(default)]
    path: String,
}

async fn list(State(n): N) -> R<impl IntoResponse> {
    Ok(Json(n.shares_list().await?))
}

async fn create(State(n): N, Json(b): Json<CreateBody>) -> R<impl IntoResponse> {
    Ok(Json(n.share_create(b.from_path, b.name).await?))
}

async fn patch(
    State(n): N,
    Path(id): Path<String>,
    Json(b): Json<PatchBody>,
) -> R<impl IntoResponse> {
    Ok(Json(n.share_patch(&id, b.name, b.autosync, b.mount).await?))
}

async fn add_member(
    State(n): N,
    Path(id): Path<String>,
    Json(b): Json<MemberBody>,
) -> R<StatusCode> {
    n.share_add(&id, &b.node_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn remove_member(State(n): N, Path((id, node)): Path<(String, String)>) -> R<StatusCode> {
    n.share_remove(&id, &node).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn leave(State(n): N, Path(id): Path<String>) -> R<StatusCode> {
    n.share_leave(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn files(State(n): N, Path(id): Path<String>) -> R<impl IntoResponse> {
    Ok(Json(n.share_files(&id).await?))
}

async fn details(State(n): N, Path((id, fid)): Path<(String, String)>) -> R<impl IntoResponse> {
    Ok(Json(n.share_details(&id, &fid).await?))
}

/// Multipart upload into `?path=` (a folder of the unit): a new file, or a new version when
/// that path is a listed file.
async fn upload(
    State(n): N,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
    headers: HeaderMap,
    mut mp: Multipart,
) -> Response {
    let multipart =
        |e: MultipartError| (e.status(), Json(json!({"error": e.body_text()}))).into_response();
    // What the client announces; refused up front when it cannot fit.
    let announced = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<u64>().ok());
    if let Some(len) = announced
        && let Err(e) = n.share_room(len).await
    {
        return e.into_response();
    }
    let mut saved = vec![];
    loop {
        let mut field = match mp.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return multipart(e),
        };
        let Some(name) = field.file_name().map(str::to_string) else {
            continue;
        };
        let target = if q.path.is_empty() {
            name
        } else {
            format!("{}/{name}", q.path)
        };
        // Streamed chunk by chunk into the unit: memory stays bounded whatever the size.
        let (feed, reader) = bridge::channel();
        let (n2, id2) = (n.clone(), id.clone());
        let store = tokio::spawn(async move { n2.share_upload_from(&id2, &target, reader).await });
        let cut = loop {
            match field.chunk().await {
                Ok(Some(c)) => {
                    if !feed.send(c).await {
                        break None; // the store failed: its error is the answer
                    }
                }
                Ok(None) => break None,
                Err(e) => break Some(e),
            }
        };
        match cut {
            Some(_) => feed.fail("upload cut off").await,
            None => feed.finish().await,
        }
        let stored = store.await;
        if let Some(e) = cut {
            return multipart(e);
        }
        match stored {
            Ok(Ok(l)) => saved.push(l),
            Ok(Err(e)) => return e.into_response(),
            Err(_) => return NodeError::Internal.into_response(),
        }
    }
    if saved.is_empty() {
        let msg = json!({"error": "no file in request"});
        return (StatusCode::BAD_REQUEST, Json(msg)).into_response();
    }
    Json(saved).into_response()
}

async fn rename(
    State(n): N,
    Path((id, fid)): Path<(String, String)>,
    Json(b): Json<PathBody>,
) -> R<StatusCode> {
    n.share_rename(&id, &fid, &b.path).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete(State(n): N, Path((id, fid)): Path<(String, String)>) -> R<StatusCode> {
    n.share_delete(&id, &fid).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn fetch(State(n): N, Path((id, fid)): Path<(String, String)>) -> R<StatusCode> {
    n.share_fetch(&id, &fid).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn fetch_dir(
    State(n): N,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
) -> R<impl IntoResponse> {
    let fetched = n.share_fetch_dir(&id, &q.path).await?;
    Ok(Json(json!({"fetched": fetched})))
}

async fn update(
    State(n): N,
    Path((id, fid)): Path<(String, String)>,
    Json(b): Json<VerBody>,
) -> R<StatusCode> {
    n.share_update(&id, &fid, b.ver).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn keep(
    State(n): N,
    Path((id, fid)): Path<(String, String)>,
    Json(b): Json<VerBody>,
) -> R<StatusCode> {
    n.share_keep(&id, &fid, b.ver).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn copy(
    State(n): N,
    Path((id, fid)): Path<(String, String)>,
    Json(b): Json<VerBody>,
) -> R<impl IntoResponse> {
    let path = n.share_copy(&id, &fid, b.ver).await?;
    Ok(Json(json!({"path": path})))
}

async fn content(State(n): N, Path((id, fid)): Path<(String, String)>) -> R<impl IntoResponse> {
    let (size, reader) = n.share_content(&id, &fid).await?;
    // Never rendered by the browser: user files share the app's origin.
    Ok((
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_string()),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (header::CONTENT_SECURITY_POLICY, "sandbox".to_string()),
        ],
        bridge::reader_body(reader),
    ))
}

async fn mkdir(State(n): N, Path(id): Path<String>, Query(q): Query<PathQuery>) -> R<StatusCode> {
    n.share_mkdir(&id, &q.path).await?;
    Ok(StatusCode::CREATED)
}
