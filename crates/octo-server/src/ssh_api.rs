//! `/api/ssh/*`: the SSH hosts of this device. Members reach these routes through the tunnel
//! only with `Action::RemoteShell` (see `policy`).

use crate::{ApiError, ApiResult, blocking};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use octo_core::CoreError;
use octo_ssh::store::{self, HostStore, StoreError};
use octo_ssh::{CheckResult, HostPatch, HostView, NewHost, Secret, Suggestion, Target, client};
use serde::Deserialize;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Most connection checks at a time.
const MAX_CHECKS: usize = 8;

#[derive(Clone)]
struct Ctx {
    store: Arc<HostStore>,
    checks: Arc<Semaphore>,
}

pub(crate) fn routes(data_dir: &std::path::Path) -> Router {
    Router::new()
        .route("/ssh/hosts", get(list).post(add))
        .route("/ssh/hosts/{id}", patch(change).delete(remove))
        .route("/ssh/hosts/{id}/check", post(check))
        .route("/ssh/hosts/{id}/trust-key", post(trust_key))
        .route("/ssh/check", post(check_draft))
        .route("/ssh/suggestions", get(suggestions))
        .with_state(Ctx {
            store: Arc::new(HostStore::new(data_dir)),
            checks: Arc::new(Semaphore::new(MAX_CHECKS)),
        })
}

impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        ApiError::Core(match e {
            StoreError::NotFound => CoreError::NotFound,
            StoreError::Invalid(m) => CoreError::Invalid(m),
            StoreError::KeyHeld => CoreError::Conflict("another host key is trusted"),
            StoreError::Io(e) => CoreError::Io(e),
            StoreError::Damaged => {
                CoreError::Conflict("the SSH host list (ssh.json) is damaged; repair or delete it")
            }
            StoreError::Crypto(_) => CoreError::Internal("cannot seal or open an SSH password"),
        })
    }
}

async fn list(State(c): State<Ctx>) -> ApiResult<Json<Vec<HostView>>> {
    Ok(Json(blocking(move || c.store.list()).await?))
}

async fn add(
    State(c): State<Ctx>,
    Json(new): Json<NewHost>,
) -> ApiResult<(StatusCode, Json<HostView>)> {
    let host = blocking(move || c.store.add(new)).await?;
    Ok((StatusCode::CREATED, Json(host)))
}

async fn change(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(p): Json<HostPatch>,
) -> ApiResult<Json<HostView>> {
    Ok(Json(blocking(move || c.store.patch(&id, p)).await?))
}

async fn remove(State(c): State<Ctx>, Path(id): Path<String>) -> ApiResult<StatusCode> {
    blocking(move || c.store.remove(&id)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Default)]
struct CheckBody {
    /// The password or the key's passphrase, for this attempt only.
    #[serde(default)]
    secret: Option<Secret>,
}

/// Connects once and says how it went; the connection is closed before the answer. A caller
/// here that goes away ends it at once; one on another device leaves it to its time limit.
async fn check(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    body: Option<Json<CheckBody>>,
) -> ApiResult<Json<CheckResult>> {
    let store = c.store.clone();
    let target = blocking(move || store.target(&id)).await?;
    connect(&c, target, body.and_then(|Json(b)| b.secret)).await
}

#[derive(Deserialize)]
struct DraftBody {
    #[serde(flatten)]
    host: NewHost,
    /// The key's passphrase (or the password), for this attempt only.
    #[serde(default)]
    secret: Option<Secret>,
}

/// The same for a server that is not added yet; nothing is kept.
async fn check_draft(
    State(c): State<Ctx>,
    Json(b): Json<DraftBody>,
) -> ApiResult<Json<CheckResult>> {
    connect(&c, store::draft(b.host)?, b.secret).await
}

async fn connect(c: &Ctx, target: Target, secret: Option<Secret>) -> ApiResult<Json<CheckResult>> {
    let _permit = c
        .checks
        .try_acquire()
        .map_err(|_| CoreError::Conflict("too many SSH checks at once"))?;
    Ok(Json(
        client::check(target, secret, client::Timeouts::default()).await,
    ))
}

#[derive(Deserialize)]
struct TrustBody {
    fingerprint: String,
    /// The trusted fingerprint this one replaces, when the server's key has changed.
    #[serde(default)]
    replaces: Option<String>,
}

async fn trust_key(
    State(c): State<Ctx>,
    Path(id): Path<String>,
    Json(b): Json<TrustBody>,
) -> ApiResult<Json<HostView>> {
    Ok(Json(
        blocking(move || {
            c.store
                .trust_key(&id, &b.fingerprint, b.replaces.as_deref())
        })
        .await?,
    ))
}

async fn suggestions() -> ApiResult<Json<Vec<Suggestion>>> {
    Ok(Json(
        blocking(|| Ok::<_, StoreError>(octo_ssh::config_file::suggestions())).await?,
    ))
}
