//! `/api/windows/pins`: the windows pinned in this device's UI. Local only: not part of the
//! router member nodes are dispatched into, and not in the tunnel allow-list (see `policy`).

use crate::node::Node;
use crate::{ApiResult, Shared, blocking};
use axum::extract::State;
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

async fn list(State(c): State<Ctx>) -> ApiResult<Json<Vec<Window>>> {
    let known = known(&c).await;
    let hub = c.hub.clone();
    Ok(Json(blocking(move || hub.pins(&known)).await?))
}

async fn replace(
    State(c): State<Ctx>,
    Json(pins): Json<Vec<Window>>,
) -> ApiResult<Json<Vec<Window>>> {
    let known = known(&c).await;
    let hub = c.hub.clone();
    Ok(Json(blocking(move || hub.set_pins(pins, &known)).await?))
}
