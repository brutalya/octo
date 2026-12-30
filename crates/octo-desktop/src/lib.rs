//! Octo desktop: embeds the axum server on a random loopback port and loads it in a webview.

mod app;
mod folders;
#[cfg(desktop)]
pub mod holder;
#[cfg(target_os = "android")]
mod open_with;
pub mod transfers;
#[cfg(desktop)]
mod updater;
pub use app::run;
pub use folders::saf_tree_path;

use anyhow::{Context, Result};
use octo_core::{Config, Hub};
use octo_server::updates::{Updater, Updates};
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
    pub node: Arc<octo_server::node::Node>,
    /// Web ports open in tabs: their pages may load inside the app's page.
    pub ports: Arc<octo_server::LocalPorts>,
    updates: Option<Arc<Updates>>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<std::io::Result<()>>,
}

impl Server {
    pub fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }

    /// Ends the running agents (not those handed over to the next Octo) while axum shuts down
    /// gracefully.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        let end = async {
            if let Some(u) = &self.updates {
                u.close().await;
            }
            self.hub.end().await;
        };
        let ((), served) = tokio::join!(end, self.task);
        match served {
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

/// Ends the address of a web port that the user opens in the system browser: some webviews
/// do not tell the guard whether a page loads in a tab's frame or in place of the app.
pub const OUTSIDE: &str = "octo-outside";

/// True for a page of a web port that is open in a tab; the app shows it in a frame.
pub fn is_port_page(url: &tauri::Url, open: impl Fn(u16) -> bool) -> bool {
    if url.scheme() == "blob" {
        // A page's own blob: `blob:http://127.0.0.1:3000/<id>`.
        return url
            .path()
            .parse()
            .is_ok_and(|u: tauri::Url| u.scheme() == "http" && is_port_page(&u, open));
    }
    url.scheme() == "http"
        && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
        && !is_followed(url)
        && url.port_or_known_default().is_some_and(open)
}

/// True for a link the user followed in Octo itself (see `ExternalLink.tsx`). Where the guard is
/// asked about frames too, it cannot tell a link from a frame that a page loads by itself.
pub fn is_followed(url: &tauri::Url) -> bool {
    url.fragment().is_some_and(|f| f.ends_with(OUTSIDE))
}

/// The address to hand to the system browser: web links that are not pages of the app.
pub fn external_link(url: &tauri::Url, addr: SocketAddr) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") || is_app_url(url, addr) {
        return None;
    }
    let mut url = url.clone();
    if let Some(own) = url.fragment().and_then(|f| f.strip_suffix(OUTSIDE)) {
        let own = own.strip_suffix('#').map(String::from);
        url.set_fragment(own.as_deref());
    }
    Some(url.into())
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
    start_server_with(config, web, Default::default(), None).await
}

/// [`start_server`] with the device's native folder picker and file manager, and with updates.
pub async fn start_server_with(
    mut config: Config,
    web: Option<octo_server::WebAssets>,
    folders: octo_server::NativeFolders,
    updater: Option<Updater>,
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
    // Before the API answers: agents that went on while the app was updated.
    hub.take_over().await;
    let updates = updater.map(|u| Updates::new(hub.clone(), u));
    if let Some(u) = &updates {
        u.watch();
    }
    let opts = octo_server::node::NodeOpts {
        lan: octo_server::node::LanOpts {
            // A phone connects to the others; nothing connects to it.
            bind: (!cfg!(target_os = "android")).then_some(octo_server::node::LAN_ADDR),
            on: true,
        },
        ..Default::default()
    };
    let node =
        octo_server::node::Node::start(hub.clone(), &data_dir, opts).context("start node")?;
    let ports = Arc::<octo_server::LocalPorts>::default();
    let app = octo_server::app(
        hub.clone(),
        octo_server::AppConfig {
            web,
            token: Some(token.clone()),
            node: Some(node.clone()),
            allowed_host: None,
            framed: false,
            folders,
            ports: ports.clone(),
            updates: updates.clone(),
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
        node,
        ports,
        updates,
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
