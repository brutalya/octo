//! One SSH connection, owned by its [`Connection`]: dropping it closes the socket.
use crate::detect;
use crate::{Auth, CheckResult, Detected, Secret, Target};
use russh::ChannelMsg;
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use std::io::{ErrorKind, Read};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout, timeout_at};
use zeroize::Zeroizing;

const MAX_KEY_FILE: u64 = 64 * 1024;
/// Most output kept of a command.
const MAX_OUTPUT: usize = 64 * 1024;
/// A connection nothing passes through is closed after this.
const IDLE: Duration = Duration::from_secs(60);

/// A terminal may be silent for long: the server is asked for a sign of life this often, and
/// is gone when it misses three.
const ALIVE: Duration = Duration::from_secs(15);

/// Longest wait for one address of a server.
const PER_ADDRESS: Duration = Duration::from_secs(4);

/// What a connection is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stay {
    /// One look: it closes when nothing passes through it.
    No,
    Terminal,
    Ports,
}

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
pub(crate) struct Verify {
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

pub(crate) struct Connection {
    pub(crate) session: Handle<Verify>,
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

/// The first of `addrs` that answers; each gets `each`, so one that drops packets does not
/// use up the time of the others.
async fn dial(addrs: &[SocketAddr], each: Duration) -> std::io::Result<TcpStream> {
    let mut last = ErrorKind::NotFound.into();
    for a in addrs {
        match timeout(each, TcpStream::connect(a)).await {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) => last = e,
            Err(_) => last = ErrorKind::TimedOut.into(),
        }
    }
    Err(last)
}

impl Connection {
    /// Connects and checks the host key; nothing about the user is sent yet.
    async fn open(t: &Target, stay: Stay) -> Result<Self, CheckResult> {
        let mut addrs = tokio::net::lookup_host((t.host.as_str(), t.port))
            .await
            .map_err(|_| unreachable("host not found"))?
            .collect::<Vec<_>>();
        addrs.dedup();
        let mut tcp = dial(&addrs, PER_ADDRESS)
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
        match stay {
            Stay::No => config.inactivity_timeout = Some(IDLE),
            Stay::Terminal | Stay::Ports => {
                config.keepalive_interval = Some(ALIVE);
                config.nodelay = true;
            }
        }
        if stay == Stay::Terminal {
            // Output on its way is still drawn after Ctrl+C: little of it.
            config.window_size = 256 * 1024;
        }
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
                let hashes = if key.algorithm().is_rsa() {
                    let best = self.session.best_supported_rsa_hash().await;
                    match best.map_err(|e| ssh_reason(&e))? {
                        Some(h) => vec![h],
                        // The server does not say: SHA-2 first, SHA-1 for old ones.
                        None => vec![Some(HashAlg::Sha512), None],
                    }
                } else {
                    vec![None]
                };
                let key = Arc::new(key);
                let mut last = Err(russh::Error::NoAuthMethod);
                for h in hashes {
                    let key = PrivateKeyWithHashAlg::new(key.clone(), h);
                    last = self.session.authenticate_publickey(user, key).await;
                    if !matches!(&last, Ok(r) if !r.success()) {
                        break;
                    }
                }
                last
            }
        };
        match result {
            Ok(r) if r.success() => Ok(()),
            Ok(_) => Err(CheckResult::AuthFailed),
            Err(e) => Err(ssh_reason(&e)),
        }
    }

    /// The start of what `command` prints; `None` when it could not be run.
    pub(crate) async fn output(&self, command: &str) -> Option<String> {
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

    /// Starts `command`; its input and output stay open until it ends or is dropped.
    pub(crate) async fn start(&self, command: &str) -> Option<Running> {
        let ch = self.session.channel_open_session().await.ok()?;
        ch.exec(true, command).await.ok()?;
        Some(Running(ch))
    }

    async fn detect(&self) -> Option<Detected> {
        if let Some(d) = detect::parse_unix(&self.output(detect::UNIX).await?) {
            return Some(d);
        }
        detect::parse_windows(&self.output(detect::WINDOWS).await?)
    }
}

pub(crate) enum Said {
    /// Of either output.
    Text(Vec<u8>),
    Exit(u32),
}

/// A command on the server.
pub(crate) struct Running(russh::Channel<client::Msg>);

impl Running {
    pub(crate) async fn write(&self, data: &[u8]) -> Option<()> {
        self.0.data(data).await.ok()
    }

    /// Nothing more is written.
    pub(crate) async fn end(&self) -> Option<()> {
        self.0.eof().await.ok()
    }

    /// None: it ended, or the connection did.
    pub(crate) async fn next(&mut self) -> Option<Said> {
        loop {
            match self.0.wait().await? {
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => {
                    return Some(Said::Text(data.to_vec()));
                }
                ChannelMsg::ExitStatus { exit_status } => return Some(Said::Exit(exit_status)),
                ChannelMsg::Failure | ChannelMsg::Close => return None,
                _ => {}
            }
        }
    }
}

/// Formats whose decoder does not say that a passphrase is missing.
fn is_sealed(text: &str) -> bool {
    let first = text.trim_start().lines().next().unwrap_or_default();
    let has = |f: fn(&str) -> bool| text.lines().take(8).any(f);
    if first.starts_with("PuTTY-User-Key-File-") {
        return has(|l| {
            l.strip_prefix("Encryption:")
                .is_some_and(|e| e.trim() != "none")
        });
    }
    first.starts_with("-----BEGIN ENCRYPTED PRIVATE KEY")
        || (first.starts_with("-----BEGIN ") && has(|l| l.starts_with("Proc-Type: 4,ENCRYPTED")))
}

/// The text of a key file; `None` when it cannot be one.
pub(crate) fn read_key_file(path: &std::path::Path) -> Option<Zeroizing<String>> {
    // Checked before opening: opening a pipe or a device could block.
    std::fs::metadata(path).ok().filter(|m| m.is_file())?;
    let mut text = Zeroizing::new(String::new());
    let mut f = std::fs::File::open(path).ok()?.take(MAX_KEY_FILE);
    f.read_to_string(&mut text).ok()?;
    Some(text)
}

/// The type of a private key Octo can sign in with, `Some(None)` when only its passphrase would
/// tell; `None` for anything else (keys on security tokens and DSA too).
pub(crate) fn key_kind(text: &str) -> Option<Option<&'static str>> {
    use russh::keys::{Algorithm, PrivateKey, decode_secret_key};
    // The OpenSSH format names the type also when the key is sealed.
    let key = match PrivateKey::from_openssh(text) {
        Ok(k) => Ok(k),
        Err(_) => decode_secret_key(text, None),
    };
    match key.map(|k| k.algorithm()) {
        Ok(Algorithm::Ed25519) => Some(Some("ed25519")),
        Ok(Algorithm::Ecdsa { .. }) => Some(Some("ecdsa")),
        Ok(Algorithm::Rsa { .. }) => Some(Some("rsa")),
        Ok(_) => None,
        Err(_) if is_sealed(text) => sealed_kind(text),
        Err(_) => None,
    }
}

/// [`key_kind`] of a sealed file by its header: only formats the decoder can open.
fn sealed_kind(text: &str) -> Option<Option<&'static str>> {
    let text = text.trim_start();
    if let Some(rest) = text.strip_prefix("PuTTY-User-Key-File-") {
        let name = rest.lines().next()?.split_once(": ")?.1.trim();
        return match name {
            "ssh-ed25519" => Some(Some("ed25519")),
            "ssh-rsa" => Some(Some("rsa")),
            n if n.starts_with("ecdsa-sha2-") => Some(Some("ecdsa")),
            _ => None,
        };
    }
    if text.starts_with("-----BEGIN RSA ") {
        let opens = text
            .lines()
            .any(|l| l.starts_with("DEK-Info: AES-128-CBC,"));
        return opens.then_some(Some("rsa"));
    }
    text.starts_with("-----BEGIN ENCRYPTED ").then_some(None)
}

/// Reads the user's key file. Why it cannot be used is not told apart: the path may come
/// from another device, which learns of this one's files only the keys in `~/.ssh` (see `keys`).
fn load_key(path: &str, passphrase: Option<&Secret>) -> Result<PrivateKey, CheckResult> {
    use russh::keys::{Error, decode_secret_key, ssh_key};
    let text = expand(path)
        .and_then(|p| read_key_file(&p))
        .ok_or(CheckResult::KeyUnreadable)?;
    match decode_secret_key(&text, None) {
        Ok(k) if !k.is_encrypted() => return Ok(k),
        Ok(_) | Err(Error::KeyIsEncrypted | Error::SshKey(ssh_key::Error::Encrypted)) => {}
        Err(_) if is_sealed(&text) => {}
        Err(_) => return Err(CheckResult::KeyUnreadable),
    }
    let Some(p) = passphrase else {
        return Err(CheckResult::NeedsPassphrase { wrong: false });
    };
    decode_secret_key(&text, Some(p.expose()))
        .map_err(|_| CheckResult::NeedsPassphrase { wrong: true })
}

/// A connection signed in to `target`, or why there is none.
pub(crate) async fn sign_in_to(
    target: Target,
    given: Option<Secret>,
    limits: Timeouts,
    stay: Stay,
) -> Result<Connection, CheckResult> {
    let end = Instant::now() + limits.total;
    let mut c = timeout(limits.connect, Connection::open(&target, stay))
        .await
        .map_err(|_| unreachable("no answer"))??;
    timeout_at(end, c.sign_in(&target.user, target.auth, given))
        .await
        .map_err(|_| unreachable("no answer"))??;
    Ok(c)
}

/// Connects once, signs in and looks at what runs there; the connection is closed when this
/// returns or is dropped. `given` is a password or passphrase for this attempt only.
pub async fn check(target: Target, given: Option<Secret>, limits: Timeouts) -> CheckResult {
    let end = Instant::now() + limits.total;
    let c = match sign_in_to(target, given, limits, Stay::No).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let found = timeout_at(end, c.detect()).await;
    CheckResult::Ok(found.ok().flatten().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_address_that_does_not_answer_does_not_hide_the_next() {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // TEST-NET-1: dropped or refused, never answered.
        let dead = "192.0.2.1:22".parse().unwrap();
        let addrs = [dead, l.local_addr().unwrap()];
        let s = dial(&addrs, Duration::from_millis(300)).await.unwrap();
        assert_eq!(s.peer_addr().unwrap(), addrs[1]);
        assert!(dial(&[], Duration::from_millis(300)).await.is_err());
    }

    #[test]
    fn sealed_key_files_are_told_by_their_header() {
        let ppk =
            |e: &str| format!("PuTTY-User-Key-File-3: ssh-ed25519\nEncryption: {e}\nComment: x\n");
        assert!(is_sealed(&ppk("aes256-cbc")));
        assert!(!is_sealed(&ppk("none")));
        assert!(is_sealed("-----BEGIN ENCRYPTED PRIVATE KEY-----\nAA\n"));
        assert!(is_sealed(
            "-----BEGIN RSA PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\n"
        ));
        assert!(!is_sealed("-----BEGIN PRIVATE KEY-----\nAA\n"));
        assert!(!is_sealed("my diary: Encryption: aes"));
    }
}
