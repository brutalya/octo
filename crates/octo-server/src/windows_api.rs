//! `/api/windows/pins`: the windows pinned in this device's UI. Local only: not part of the
//! router member nodes are dispatched into, and not in the tunnel allow-list (see `policy`).

use crate::node::Node;
use crate::{ApiResult, Shared, blocking};
use axum::extract::State;
use axum::http::header::{ETAG, IF_MATCH};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use octo_core::windows::Window;
use std::sync::Arc;

#[derive(Clone)]
struct Ctx {
    hub: Shared,
    node: Option<Arc<Node>>,
}

pub(crate) fn routes(hub: Shared, node: Option<Arc<Node>>) -> Router {
    Router::new()
        .route("/windows/pins", get(list).put(replace))
        .with_state(Ctx { hub, node })
}

/// This device and the members of its network: the devices a pin may belong to.
async fn known(c: &Ctx) -> Vec<String> {
    match &c.node {
        Some(n) => n.list().await.into_iter().map(|d| d.node_id).collect(),
        None => vec![c.hub.node_id().to_string()],
    }
}

/// The list with its tag in `ETag`; a PUT may send it back in `If-Match`.
fn tagged((pins, tag): (Vec<Window>, String)) -> Response {
    let mut r = Json(pins).into_response();
    if let Ok(v) = HeaderValue::from_str(&tag) {
        r.headers_mut().insert(ETAG, v);
    }
    r
}

async fn list(State(c): State<Ctx>) -> ApiResult<Response> {
    let known = known(&c).await;
    let hub = c.hub.clone();
    Ok(tagged(blocking(move || hub.pins(&known)).await?))
}

/// Replaces the list; with `If-Match`, only if it has not changed since that tag (else 409).
async fn replace(
    State(c): State<Ctx>,
    headers: HeaderMap,
    Json(pins): Json<Vec<Window>>,
) -> ApiResult<Response> {
    let expected = headers
        .get(IF_MATCH)
        .map(|v| v.to_str().unwrap_or_default().to_string());
    let known = known(&c).await;
    let hub = c.hub.clone();
    Ok(tagged(
        blocking(move || hub.set_pins(pins, &known, expected.as_deref())).await?,
    ))
}
