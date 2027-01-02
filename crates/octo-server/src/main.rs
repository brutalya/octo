use anyhow::Result;
use clap::{Parser, Subcommand};
use octo_core::{Config, Hub};
use octo_server::WebAssets;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Parser)]
#[command(version = octo_server::version(), args_conflicts_with_subcommands = true)]
struct Args {
    #[command(subcommand)]
    command: Option<Command>,
    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long, default_value = "127.0.0.1:7878")]
    addr: String,
    /// Built web UI to serve. Defaults to the one in this binary (release builds), else to
    /// ./web/dist when it exists; an explicit path that is not a directory is an error.
    #[arg(long)]
    web_dir: Option<PathBuf>,
    /// Require `Authorization: Bearer <token>` on /api/*. Open when omitted. Visible in the
    /// process list: prefer --token-file.
    #[arg(long)]
    token: Option<String>,
    /// Read the token from this file; a random one (0600) is created on first start.
    #[arg(long, conflicts_with = "token")]
    token_file: Option<PathBuf>,
    /// Let Octo on another device show the web UI in a port tab (through SSH). It is opened with
    /// `#token=<token>` after the address.
    #[arg(long)]
    framed: bool,
    /// Probe http://<ADDR>/healthz and exit 0/1 (for container HEALTHCHECK).
    #[arg(long, value_name = "ADDR")]
    healthcheck: Option<String>,
    #[arg(long)]
    claude_bin: Option<PathBuf>,
    #[arg(long)]
    agy_bin: Option<PathBuf>,
    /// Claude Code projects dir (default: ~/.claude/projects).
    #[arg(long)]
    claude_projects_dir: Option<PathBuf>,
    /// Antigravity CLI dir (default: ~/.gemini/antigravity-cli).
    #[arg(long)]
    agy_dir: Option<PathBuf>,
    /// Connect directly to own devices on the local network, and take their connections here
    /// (e.g. 0.0.0.0:7879). Only members of the network get an answer. Without it this is off
    /// until it is turned on in the UI.
    #[arg(long)]
    lan_addr: Option<std::net::SocketAddr>,
    /// Run a relay on a SEPARATE listener: only /relay (WebSocket) and /healthz.
    /// The API listener never serves /relay.
    #[arg(long)]
    relay_addr: Option<String>,
    /// Run only the relay (needs --relay-addr); no API listener, hub or node.
    #[arg(long, requires = "relay_addr")]
    relay_only: bool,
    /// Private relay: admit only nodes whose relay URL carries `?key=<secret>`. The secret is
    /// read from this file; a random one (0600) is created on first start.
    #[arg(long, requires = "relay_addr")]
    relay_secret_file: Option<PathBuf>,
    /// Address devices use to reach this relay (e.g. `wss://relay.example.com/relay` behind a
    /// proxy); only printed in the relay code. Default: the local listener.
    #[arg(long, requires = "relay_addr")]
    relay_public_url: Option<String>,
    /// Most the relay takes from one device, in MiB per second; faster senders are slowed down.
    #[arg(long, requires = "relay_addr", value_name = "MIB_PER_SEC",
        default_value_t = octo_net::relay::DEFAULT_MAX_RATE,
        value_parser = clap::value_parser!(u32).range(1..=1024))]
    relay_max_rate: u32,
}

/// Commands for the node that runs on this machine.
#[derive(Subcommand)]
enum Command {
    /// Print the version, the device id and the network of the node as JSON.
    Status {
        #[command(flatten)]
        node: LocalNode,
    },
    /// Take the node out of its network. Its data stays.
    Leave {
        #[command(flatten)]
        node: LocalNode,
    },
    /// Join a network: reads the pairing code from standard input, prints the number to compare,
    /// and joins once the number the other device shows is typed in.
    Join {
        #[command(flatten)]
        node: LocalNode,
        /// This device's name in the network.
        #[arg(long, default_value = "")]
        name: String,
        /// Let the device that made the code run agents here.
        #[arg(long)]
        allow_agents: bool,
    },
    /// Hold one agent (started by the node itself).
    #[command(hide = true)]
    Hold { dir: PathBuf },
}

/// This program as the holder of the agents. `/proc/self/exe` is still this program after an
/// update has replaced its file.
fn holder() -> Option<octo_core::held::Program> {
    let own = PathBuf::from("/proc/self/exe");
    let program = if cfg!(target_os = "linux") && own.exists() {
        own
    } else {
        std::env::current_exe().ok()?
    };
    Some(octo_core::held::Program {
        program,
        args: vec!["hold".into()],
    })
}

#[derive(clap::Args)]
struct LocalNode {
    /// Where the node listens (loopback only).
    #[arg(long, default_value = "127.0.0.1:7878")]
    addr: String,
    /// The node's --token-file.
    #[arg(long)]
    token_file: Option<PathBuf>,
}

fn run(command: Command) -> Result<()> {
    use octo_server::local::{self, Local};
    let open = |n: LocalNode| Local::new(&n.addr, n.token_file.as_deref());
    match command {
        Command::Hold { dir } => octo_holder::run(&dir)?,
        Command::Status { node } => println!("{}", local::status(&open(node)?)?),
        Command::Leave { node } => local::leave(&open(node)?)?,
        Command::Join {
            node,
            name,
            allow_agents,
        } => {
            let node = open(node)?;
            on_interrupt(Local::clone(&node))?;
            let input = local::lines(std::io::BufReader::new(std::io::stdin()));
            local::join(&node, &name, allow_agents, &input, &mut std::io::stdout())?;
        }
    }
    Ok(())
}

/// Ctrl-C, SIGTERM or a lost terminal ends the join on both devices before this process goes.
fn on_interrupt(node: octo_server::local::Local) -> Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    // Listens from here on, not only once the thread runs.
    #[cfg(unix)]
    let mut hangup = {
        let _in_runtime = rt.enter();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::hangup())?
    };
    std::thread::spawn(move || {
        rt.block_on(async {
            #[cfg(unix)]
            tokio::select! {
                _ = termination() => {}
                _ = hangup.recv() => {}
            }
            #[cfg(not(unix))]
            termination().await;
        });
        octo_server::local::give_up(&node);
        std::process::exit(130);
    });
    Ok(())
}

/// Resolves on Ctrl-C or SIGTERM.
async fn termination() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// A future that resolves once `stop` flips to true (or its sender is gone).
async fn stopped(mut stop: tokio::sync::watch::Receiver<bool>) {
    let _ = stop.wait_for(|s| *s).await;
}

/// Where a local client reaches a listener: a wildcard bind is dialed on loopback.
fn callback_addr(mut a: std::net::SocketAddr) -> std::net::SocketAddr {
    if a.ip().is_unspecified() {
        a.set_ip(match a {
            std::net::SocketAddr::V4(_) => std::net::Ipv4Addr::LOCALHOST.into(),
            std::net::SocketAddr::V6(_) => std::net::Ipv6Addr::LOCALHOST.into(),
        });
    }
    a
}

fn main() -> Result<()> {
    let mut args = Args::parse();
    match args.command.take() {
        Some(c) => run(c),
        None => serve(args),
    }
}

#[tokio::main]
async fn serve(mut args: Args) -> Result<()> {
    if let Some(a) = &args.healthcheck {
        if let Err(e) = octo_server::healthcheck(a) {
            eprintln!("unhealthy: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(p) = &args.token_file {
        args.token = Some(octo_server::load_or_create_token(p)?);
    }
    let relay_secret = match &args.relay_secret_file {
        Some(p) => Some(octo_server::load_or_create_token(p)?),
        None => None,
    };
    if let Some(t) = &args.token {
        octo_server::check_token(t).map_err(anyhow::Error::msg)?;
    }
    if args.framed && args.token.is_none() {
        anyhow::bail!("--framed needs --token-file");
    }
    // Everything that can be wrong with the configuration is checked before any port is bound.
    if args
        .lan_addr
        .is_some_and(|a| !octo_server::node::can_listen(&a))
    {
        anyhow::bail!(
            "--lan-addr must be 0.0.0.0 or a private IPv4 address, with port 1024 or higher"
        );
    }
    if args.relay_only && args.relay_addr.is_none() {
        anyhow::bail!("--relay-only needs --relay-addr");
    }
    if let Some(u) = &args.relay_public_url
        && (!(u.starts_with("ws://") || u.starts_with("wss://")) || u.contains('?'))
    {
        anyhow::bail!("--relay-public-url must be a ws:// or wss:// URL without a query");
    }
    let relay_sock: Option<std::net::SocketAddr> =
        args.relay_addr.as_deref().map(str::parse).transpose()?;
    let api_addr: std::net::SocketAddr = args.addr.parse()?;
    if !args.relay_only {
        octo_server::check_exposure(api_addr, args.token.as_deref()).map_err(anyhow::Error::msg)?;
    }
    let web = match args.web_dir {
        Some(p) if p.is_dir() => Some(WebAssets::Dir(p)),
        Some(p) => anyhow::bail!("--web-dir {} is not a directory", p.display()),
        None => octo_server::built_in_web().or_else(|| {
            let built = PathBuf::from("web/dist");
            built.is_dir().then_some(WebAssets::Dir(built))
        }),
    };
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        termination().await;
        let _ = stop_tx.send(true);
    });
    let relay_task = match relay_sock {
        Some(sock) => {
            let l = tokio::net::TcpListener::bind(sock).await?;
            let local = format!("ws://{}/relay", l.local_addr()?);
            println!("Octo relay: {local}");
            let secret = relay_secret.clone();
            if let Some(key) = &secret {
                println!("Octo relay: private (clients need ?key=<secret> in the relay URL)");
                // What the first device pastes into Settings, Network, Create a network.
                let public = args.relay_public_url.as_deref().unwrap_or(&local);
                println!("Octo relay code: {public}?key={key}");
            }
            let relay = octo_net::relay::Relay::with_secret(
                octo_net::relay::RelayLimits::with_max_rate(args.relay_max_rate),
                secret,
            )?;
            let app = octo_server::relay_app(relay);
            let stop = stop_rx.clone();
            Some(tokio::spawn(async move {
                if let Err(e) = octo_server::serve(l, app, stopped(stop)).await {
                    eprintln!("octo: relay listener failed: {e}");
                }
            }))
        }
        None => None,
    };
    if args.relay_only {
        if let Some(t) = relay_task {
            t.await?;
        }
        return Ok(());
    }
    // Bind first: Claude's approval prompts call back to the address actually bound.
    let listener = tokio::net::TcpListener::bind(api_addr).await?;
    let mut config = Config::new(args.data_dir);
    config.local_api = Some(callback_addr(listener.local_addr()?));
    config.holder = holder();
    if let Some(p) = args.claude_bin {
        config.claude_bin = p;
    }
    if let Some(p) = args.agy_bin {
        config.agy_bin = p;
    }
    if let Some(p) = args.claude_projects_dir {
        config.claude_projects_dir = p;
    }
    if let Some(p) = args.agy_dir {
        config.agy_dir = p;
    }
    let web_built = web.is_some();
    let data_dir = config.data_dir.clone();
    let hub = Arc::new(Hub::new(config, &octo_server::node::node_id(&data_dir)?)?);
    hub.take_over().await;
    let opts = octo_server::node::NodeOpts {
        lan: octo_server::node::LanOpts {
            bind: Some(args.lan_addr.unwrap_or(octo_server::node::LAN_ADDR)),
            on: args.lan_addr.is_some(),
        },
        ..Default::default()
    };
    let node = octo_server::node::Node::start(hub.clone(), &data_dir, opts)?;
    let allowed_host = Some(match api_addr.ip() {
        std::net::IpAddr::V6(ip) => format!("[{ip}]"),
        ip => ip.to_string(),
    });
    let app = octo_server::app(
        hub.clone(),
        octo_server::AppConfig {
            web,
            token: args.token,
            node: Some(node),
            allowed_host,
            framed: args.framed,
            folders: Default::default(),
            ports: Default::default(),
            updates: None,
        },
    );
    println!("Octo: http://{}", listener.local_addr()?);
    if !web_built {
        println!("web UI not built: cd web && npm ci && npm run build");
    }
    // At the signal the agents are ended while the open streams are drained: a stream that shows
    // a reply ends with it.
    let (agents, told) = (hub.clone(), stop_rx.clone());
    let ending = tokio::spawn(async move {
        stopped(told).await;
        agents.end().await;
    });
    let served = octo_server::serve(listener, app, stopped(stop_rx)).await;
    if served.is_err() {
        ending.abort();
        hub.end().await;
    } else {
        let _ = ending.await;
    }
    if let Some(t) = relay_task {
        let _ = t.await;
    }
    served?;
    Ok(())
}
