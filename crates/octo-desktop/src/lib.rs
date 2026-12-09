//! Octo desktop: embeds the axum server on a random loopback port and loads it in a webview.

mod app;
mod folders;
pub use app::run;
pub use folders::saf_tree_path;

use anyhow::{Context, Result};
use octo_core::{Config, Hub};
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

/// Per-launch secret: 32 random bytes, hex-encoded.
pub fn new_token() -> String {
    let mut bytes = [0u8; 32];
    rand::fill(&mut bytes[..]);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A running embedded server. Call [`Server::shutdown`] to stop it and kill child processes.
pub struct Server {
    pub addr: SocketAddr,
    pub token: String,
    hub: Arc<Hub>,
    /// Keeps the node service (relay link, pairing, sync, tunnel) alive.
    _node: Arc<octo_server::node::Node>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<std::io::Result<()>>,
}

impl Server {
    pub fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    /// Cancels running agents, then waits for axum's graceful shutdown.
    pub async fn shutdown(mut self) {
        self.hub.shutdown();
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        match self.task.await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => eprintln!("octo: server stopped with an error: {e}"),
            Err(e) => eprintln!("octo: server task failed: {e}"),
        }
    }
}

/// True for pages of the embedded server (`http://127.0.0.1:<port>`); the webview may show
/// nothing else, so a link or redirect can never turn it into a browser with the app's token.
pub fn is_app_url(url: &tauri::Url, addr: SocketAddr) -> bool {
    url.scheme() == "http"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() == Some(addr.port())
        && matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip == addr.ip())
}

/// The address to hand to the system browser: web links that are not pages of the app.
pub fn external_link(url: &tauri::Url, addr: SocketAddr) -> Option<String> {
    (matches!(url.scheme(), "http" | "https") && !is_app_url(url, addr))
        .then(|| url.as_str().to_string())
}

/// Runs `open` on its own thread. The navigation guard is called on Android's UI thread, and
/// the opener plugin waits for that thread to run its Kotlin side: opening inline hangs the app.
pub fn open_detached(open: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new()
        .name("octo-open-link".into())
        .spawn(open)
    {
        eprintln!("octo: cannot open the link: {e}");
    }
}

/// Binds `127.0.0.1:0` and serves the API (token required, node service included) plus the
/// built web UI.
pub async fn start_server(config: Config, web: Option<octo_server::WebAssets>) -> Result<Server> {
    start_server_with(config, web, Default::default()).await
}

/// [`start_server`] with the device's native folder picker and file manager.
pub async fn start_server_with(
    mut config: Config,
    web: Option<octo_server::WebAssets>,
    folders: octo_server::NativeFolders,
) -> Result<Server> {
    let token = new_token();
    // Bind first: Claude's approval prompts call back to the address actually bound.
    // Each step names itself: on a phone the error chain in logcat is all there is.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .context("bind 127.0.0.1")?;
    let addr = listener.local_addr()?;
    config.local_api = Some(addr);
    let data_dir = config.data_dir.clone();
    let node_id = octo_server::node::node_id(&data_dir)
        .with_context(|| format!("node key in {}", data_dir.display()))?;
    let hub = Hub::new(config, &node_id)
        .with_context(|| format!("open data in {}", data_dir.display()))?;
    let hub = Arc::new(hub);
    let node = octo_server::node::Node::start(hub.clone(), &data_dir, Default::default())
        .context("start node")?;
    let app = octo_server::app(
        hub.clone(),
        octo_server::AppConfig {
            web,
            token: Some(token.clone()),
            node: Some(node.clone()),
            allowed_host: None,
            folders,
        },
    );
    let (stop, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(octo_server::serve(listener, app, async {
        let _ = rx.await;
    }));
    Ok(Server {
        addr,
        token,
        hub,
        _node: node,
        stop: Some(stop),
        task,
    })
}

/// Script injected into every page before it runs. The token is only set on the app's own
/// origin (e.g. `http://127.0.0.1:4321`), never on a page that got in by other means;
/// `__OCTO_APP__` makes the UI render web links as plain navigations for the guard.
pub fn init_script(token: &str, origin: &str) -> String {
    format!(
        "if (location.origin === \"{origin}\") {{ window.__OCTO_TOKEN__ = \"{token}\"; window.__OCTO_APP__ = true; }}"
    )
}
