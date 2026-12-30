//! The address Claude asks for permissions. Its questions go to the Octo of the moment; one that
//! is open while Octo is replaced is asked again of the next.
use crate::Client;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use std::net::{Ipv4Addr, SocketAddr};
use tokio::sync::watch;

type Clients = watch::Receiver<Client>;

/// Returns the address it listens on.
pub(crate) async fn serve(clients: Clients) -> std::io::Result<SocketAddr> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    // loopback: a proxy of the environment has no part in it
    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .map_err(std::io::Error::other)?;
    let app = Router::new()
        .route("/mcp/{token}", post(pass_on))
        .with_state((http, clients));
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(addr)
}

async fn pass_on(
    State((http, mut clients)): State<(reqwest::Client, Clients)>,
    Path(token): Path<String>,
    body: Bytes,
) -> Response {
    if token.is_empty() || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return StatusCode::NOT_FOUND.into_response();
    }
    loop {
        let Ok(c) = clients.wait_for(|c| c.api.is_some()).await.map(|c| *c) else {
            return StatusCode::BAD_GATEWAY.into_response();
        };
        let Some(api) = c.api else { continue };
        let ask = async {
            let r = http
                .post(format!("http://{api}/mcp/{token}"))
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.clone())
                .send()
                .await?;
            Ok::<_, reqwest::Error>((r.status(), r.bytes().await?))
        };
        let answer = tokio::select! {
            biased;
            // An Octo that leaves closes its open questions; that is no answer.
            _ = clients.wait_for(|n| n.turn != c.turn || !n.here) => continue,
            a = ask => a,
        };
        match answer {
            Ok((status, bytes)) => {
                return (status, [(header::CONTENT_TYPE, "application/json")], bytes)
                    .into_response();
            }
            // It is gone or about to be: the connection to it tells.
            Err(_) => {
                let changed = clients.wait_for(|n| n.turn != c.turn || !n.here);
                if tokio::time::timeout(std::time::Duration::from_secs(5), changed)
                    .await
                    .is_err()
                {
                    return StatusCode::BAD_GATEWAY.into_response();
                }
            }
        }
    }
}
