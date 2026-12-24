//! One SSH connection, owned by its [`Connection`]: dropping it closes the socket.
use crate::detect;
use crate::{Auth, CheckResult, Detected, Secret, Target};
use russh::ChannelMsg;
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use std::io::{ErrorKind, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use zeroize::Zeroizing;

const MAX_KEY_FILE: u64 = 64 * 1024;
/// Most output kept of a command.
const MAX_OUTPUT: usize = 16 * 1024;
/// A connection nothing passes through is closed after this.
const IDLE: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
pub struct Timeouts {
    /// Reaching the server and the key exchange.
    pub connect: Duration,
    /// The whole check. Below the 30 s a tunneled request waits for its answer.
    pub total: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(10),
            total: Duration::from_secs(20),
        }
    }
}

/// An absolute path, or one in the user's home (`~/...`).
pub(crate) fn expand(path: &str) -> Option<PathBuf> {
    if let Some(rest) = path.strip_prefix("~/").or(path.strip_prefix("~\\")) {
        return Some(directories::BaseDirs::new()?.home_dir().join(rest));
    }
    let p = PathBuf::from(path);
    p.is_absolute().then_some(p)
}

/// Accepts only the trusted host key; anything else ends the connection before sign-in.
struct Verify {
    trusted: Option<String>,
    refused: Arc<Mutex<Option<CheckResult>>>,
}

impl client::Handler for Verify {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let refusal = match &self.trusted {
            Some(t) if *t == fingerprint => return Ok(true),
            Some(t) => CheckResult::ChangedKey {
                trusted: t.clone(),
                fingerprint,
            },
            None => CheckResult::UnknownKey { fingerprint },
        };
        *self.refused.lock().unwrap_or_else(|e| e.into_inner()) = Some(refusal);
        Ok(false)
    }
}

/// Carries bytes between the socket and the SSH session. The session runs in a task of its
/// own that outlives a cancelled connect, so the socket is held here and goes with the owner.
struct Pump(tokio::task::JoinHandle<()>);

impl Drop for Pump {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Connection {
    session: Handle<Verify>,
    _pump: Pump,
}

fn unreachable(error: &str) -> CheckResult {
    CheckResult::Unreachable {
        error: error.into(),
    }
}

fn io_reason(e: &std::io::Error) -> &'static str {
    match e.kind() {
        ErrorKind::ConnectionRefused => "connection refused",
        ErrorKind::TimedOut => "no answer",
        ErrorKind::HostUnreachable | ErrorKind::NetworkUnreachable => "no route to the server",
        ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof => "the server closed the connection",
        _ => "cannot reach the server",
    }
}

fn ssh_reason(e: &russh::Error) -> CheckResult {
    match e {
        russh::Error::IO(e) => unreachable(io_reason(e)),
        russh::Error::NoCommonAlgo { .. } => {
            unreachable("the server supports no algorithm Octo accepts")
        }
        _ => unreachable("the server closed the connection"),
    }
}

impl Connection {
    /// Connects and checks the host key; nothing about the user is sent yet.
    async fn open(t: &Target) -> Result<Self, CheckResult> {
        let mut addrs = tokio::net::lookup_host((t.host.as_str(), t.port))
            .await
            .map_err(|_| unreachable("host not found"))?
            .collect::<Vec<_>>();
        addrs.dedup();
        let mut tcp = TcpStream::connect(addrs.as_slice())
            .await
            .map_err(|e| unreachable(io_reason(&e)))?;
        let _ = tcp.set_nodelay(true);
        let (ours, mut theirs) = tokio::io::duplex(64 * 1024);
        let pump = Pump(tokio::spawn(async move {
            let _ = tokio::io::copy_bidirectional(&mut tcp, &mut theirs).await;
        }));
        let refused = Arc::new(Mutex::new(None));
        let verify = Verify {
            trusted: t.host_key.clone(),
            refused: refused.clone(),
        };
        let mut config = client::Config::default();
        config.inactivity_timeout = Some(IDLE);
        match client::connect_stream(Arc::new(config), ours, verify).await {
            Ok(session) => Ok(Self {
                session,
                _pump: pump,
            }),
            Err(e) => {
                let refused = refused.lock().unwrap_or_else(|e| e.into_inner()).take();
                Err(refused.unwrap_or_else(|| ssh_reason(&e)))
            }
        }
    }

    async fn sign_in(
        &mut self,
        user: &str,
        auth: Auth,
        given: Option<Secret>,
    ) -> Result<(), CheckResult> {
        let result = match auth {
            Auth::Password(saved) => {
                let p = given.or(saved).ok_or(CheckResult::NeedsPassword)?;
                self.session.authenticate_password(user, p.expose()).await
            }
            Auth::Key(path) => {
                let key = tokio::task::spawn_blocking(move || load_key(&path, given.as_ref()))
                    .await
                    .map_err(|_| CheckResult::KeyUnreadable)??;
                let hash = if key.algorithm().is_rsa() {
                    let best = self.session.best_supported_rsa_hash().await;
                    best.map_err(|e| ssh_reason(&e))?.flatten()
                } else {
                    None
                };
                let key = PrivateKeyWithHashAlg::new(Arc::new(key), hash);
                self.session.authenticate_publickey(user, key).await
            }
        };
        match result {
            Ok(r) if r.success() => Ok(()),
            Ok(_) => Err(CheckResult::AuthFailed),
            Err(e) => Err(ssh_reason(&e)),
        }
    }

    /// The start of what `command` prints; `None` when it could not be run.
    async fn output(&self, command: &str) -> Option<String> {
        let mut ch = self.session.channel_open_session().await.ok()?;
        ch.exec(true, command).await.ok()?;
        let mut out = Vec::new();
        while let Some(m) = ch.wait().await {
            match m {
                ChannelMsg::Data { data } => {
                    out.extend_from_slice(&data);
                    if out.len() >= MAX_OUTPUT {
                        out.truncate(MAX_OUTPUT);
                        break;
                    }
                }
                ChannelMsg::Failure | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Some(String::from_utf8_lossy(&out).into_owned())
    }

    async fn detect(&self) -> Option<Detected> {
        if let Some(d) = detect::parse_unix(&self.output(detect::UNIX).await?) {
            return Some(d);
        }
        detect::parse_windows(&self.output(detect::WINDOWS).await?)
    }
}

/// Reads the user's key file. Why it cannot be used is not told apart: the path may come
/// from another device, which must not learn about this one's files.
fn load_key(path: &str, passphrase: Option<&Secret>) -> Result<PrivateKey, CheckResult> {
    use russh::keys::{Error, decode_secret_key, ssh_key};
    let read = || -> Option<Zeroizing<String>> {
        let path = expand(path)?;
        // Checked before opening: opening a pipe or a device could block.
        std::fs::metadata(&path).ok().filter(|m| m.is_file())?;
        let mut text = Zeroizing::new(String::new());
        let mut f = std::fs::File::open(path).ok()?.take(MAX_KEY_FILE);
        f.read_to_string(&mut text).ok()?;
        Some(text)
    };
    let text = read().ok_or(CheckResult::KeyUnreadable)?;
    let encrypted = match decode_secret_key(&text, None) {
        Ok(k) if !k.is_encrypted() => return Ok(k),
        Ok(_) | Err(Error::KeyIsEncrypted | Error::SshKey(ssh_key::Error::Encrypted)) => true,
        Err(_) => false,
    };
    if !encrypted {
        return Err(CheckResult::KeyUnreadable);
    }
    let Some(p) = passphrase else {
        return Err(CheckResult::NeedsPassphrase { wrong: false });
    };
    decode_secret_key(&text, Some(p.expose()))
        .map_err(|_| CheckResult::NeedsPassphrase { wrong: true })
}

/// Connects once, signs in and looks at what runs there; the connection is closed when this
/// returns or is dropped. `given` is a password or passphrase for this attempt only.
pub async fn check(target: Target, given: Option<Secret>, limits: Timeouts) -> CheckResult {
    let end = Instant::now() + limits.total;
    let mut c = match timeout(limits.connect, Connection::open(&target)).await {
        Ok(Ok(c)) => c,
        Ok(Err(r)) => return r,
        Err(_) => return unreachable("no answer"),
    };
    match timeout_at(end, c.sign_in(&target.user, target.auth, given)).await {
        Ok(Ok(())) => {}
        Ok(Err(r)) => return r,
        Err(_) => return unreachable("no answer"),
    }
    let found = timeout_at(end, c.detect()).await;
    CheckResult::Ok(found.ok().flatten().unwrap_or_default())
}
