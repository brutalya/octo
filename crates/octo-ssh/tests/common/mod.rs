//! A real SSH server in the test process: password and key auth, `exec` runs the command.
#![allow(dead_code)]
use russh::keys::ssh_key::{Algorithm, PrivateKey, PublicKey};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

pub const USER: &str = "ann";
pub const PASSWORD: &str = "correct horse";

/// What `exec` does.
#[derive(Clone)]
pub enum Exec {
    /// Runs it in `sh` with this `HOME` and nothing but the system's `PATH`.
    #[cfg(unix)]
    Shell { home: PathBuf },
    /// The same with input and output as they come, and `path` searched first. Like `sshd`, it
    /// leaves the command running when the connection ends.
    #[cfg(unix)]
    Live { home: PathBuf, path: PathBuf },
    /// Answers by the start of the command; anything else fails with 1.
    Canned(Vec<(&'static str, &'static str)>),
    /// Never answers.
    Hang,
    /// Sends output without end.
    Flood,
}

pub struct TestServer {
    pub addr: SocketAddr,
    pub fingerprint: String,
    /// Connections open now.
    pub open: Arc<AtomicUsize>,
    /// Passwords and keys tried.
    pub auths: Arc<AtomicUsize>,
    pub commands: Arc<Mutex<Vec<String>>>,
    /// Bytes `flood` got rid of.
    pub flooded: Arc<AtomicUsize>,
    accept: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.accept.abort();
    }
}

pub fn new_key() -> PrivateKey {
    PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).unwrap()
}

pub fn fingerprint(k: &PublicKey) -> String {
    k.fingerprint(russh::keys::HashAlg::Sha256).to_string()
}

pub async fn serve(host_key: PrivateKey, user_key: Option<PublicKey>, exec: Exec) -> TestServer {
    serve_at("127.0.0.1:0".parse().unwrap(), host_key, user_key, exec).await
}

pub async fn serve_at(
    addr: SocketAddr,
    host_key: PrivateKey,
    user_key: Option<PublicKey>,
    exec: Exec,
) -> TestServer {
    let fingerprint = fingerprint(host_key.public_key());
    let mut config = server::Config::default();
    config.keys = vec![host_key];
    config.auth_rejection_time = std::time::Duration::ZERO;
    let config = Arc::new(config);
    let l = tokio::net::TcpListener::bind(addr).await.unwrap();
    let addr = l.local_addr().unwrap();
    let open = Arc::new(AtomicUsize::new(0));
    let auths = Arc::new(AtomicUsize::new(0));
    let commands = Arc::new(Mutex::new(Vec::new()));
    let flooded = Arc::new(AtomicUsize::new(0));
    let (o, a, c) = (open.clone(), auths.clone(), commands.clone());
    let f = flooded.clone();
    let accept = tokio::spawn(async move {
        while let Ok((s, _)) = l.accept().await {
            let h = Conn {
                user_key: user_key.clone(),
                exec: exec.clone(),
                auths: a.clone(),
                commands: c.clone(),
                size: String::new(),
                flooded: f.clone(),
                forwards: Vec::new(),
                inputs: Default::default(),
            };
            let (config, open) = (config.clone(), o.clone());
            tokio::spawn(async move {
                open.fetch_add(1, Ordering::SeqCst);
                if let Ok(run) = server::run_stream(config, s, h).await {
                    let _ = run.await;
                }
                open.fetch_sub(1, Ordering::SeqCst);
            });
        }
    });
    TestServer {
        addr,
        fingerprint,
        open,
        auths,
        commands,
        flooded,
        accept,
    }
}

struct Conn {
    user_key: Option<PublicKey>,
    exec: Exec,
    auths: Arc<AtomicUsize>,
    commands: Arc<Mutex<Vec<String>>>,
    size: String,
    flooded: Arc<AtomicUsize>,
    /// Channels that are forwarded: their data is not typed into a shell.
    forwards: Vec<ChannelId>,
    /// What commands of [`Exec::Live`] read; closed at the end of the input.
    inputs: std::collections::HashMap<ChannelId, tokio::process::ChildStdin>,
}

fn verdict(ok: bool) -> Auth {
    if ok { Auth::Accept } else { Auth::reject() }
}

impl server::Handler for Conn {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, Self::Error> {
        self.auths.fetch_add(1, Ordering::SeqCst);
        Ok(verdict(user == USER && password == PASSWORD))
    }

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        self.auths.fetch_add(1, Ordering::SeqCst);
        let known = self
            .user_key
            .as_ref()
            .is_some_and(|k| k.key_data() == key.public_key.key_data());
        Ok(verdict(user == USER && known))
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        reply.accept().await;
        Ok(())
    }

    /// Forwards to loopback, like `sshd`; port 1 is refused by the server's rules.
    async fn channel_open_direct_tcpip(
        &mut self,
        channel: Channel<Msg>,
        host: &str,
        port: u32,
        _from: &str,
        _from_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        let to = format!("{host} {port}");
        self.commands.lock().unwrap().push(format!("forward {to}"));
        if port == 1 {
            reply
                .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return Ok(());
        }
        match tokio::net::TcpStream::connect((host, port as u16)).await {
            Ok(mut tcp) => {
                reply.accept().await;
                self.forwards.push(channel.id());
                tokio::spawn(async move {
                    let mut s = channel.into_stream();
                    let _ = tokio::io::copy_bidirectional(&mut s, &mut tcp).await;
                });
            }
            Err(_) => reply.reject(russh::ChannelOpenFailure::ConnectFailed).await,
        }
        Ok(())
    }

    async fn pty_request(
        &mut self,
        ch: ChannelId,
        term: &str,
        cols: u32,
        rows: u32,
        _pw: u32,
        _ph: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if matches!(self.exec, Exec::Hang) {
            return session.channel_failure(ch);
        }
        self.size = format!("{term} {cols}x{rows}");
        session.channel_success(ch)
    }

    /// A shell of sorts: `size`, `exit N`, `flood` and `drop` do that, anything else comes back.
    async fn shell_request(
        &mut self,
        ch: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(ch)?;
        session.data(ch, "$ ")
    }

    async fn window_change_request(
        &mut self,
        ch: ChannelId,
        cols: u32,
        rows: u32,
        _pw: u32,
        _ph: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.size = format!("resized {cols}x{rows}");
        session.data(ch, format!("[{}]", self.size))
    }

    async fn data(
        &mut self,
        ch: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if self.forwards.contains(&ch) {
            return Ok(());
        }
        if let Some(i) = self.inputs.get_mut(&ch) {
            use tokio::io::AsyncWriteExt;
            let _ = i.write_all(data).await;
            return Ok(());
        }
        let line = String::from_utf8_lossy(data).trim().to_owned();
        match line.split_once(' ').unwrap_or((&line, "")) {
            ("size", _) => session.data(ch, format!("[{}]", self.size)),
            ("exit", code) => {
                session.exit_status_request(ch, code.parse().unwrap_or(0))?;
                session.close(ch)
            }
            ("drop", _) => Err(russh::Error::Disconnect),
            ("flood", n) => {
                let (h, n) = (session.handle(), n.parse::<usize>().unwrap_or(0));
                let sent = self.flooded.clone();
                tokio::spawn(async move {
                    for i in 0..n {
                        if h.data(ch, format!("{i:07}\n").into_bytes()).await.is_err() {
                            return;
                        }
                        sent.fetch_add(8, Ordering::SeqCst);
                    }
                });
                Ok(())
            }
            _ => session.data(ch, data.to_vec()),
        }
    }

    async fn channel_eof(
        &mut self,
        ch: ChannelId,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.inputs.remove(&ch);
        Ok(())
    }

    async fn exec_request(
        &mut self,
        ch: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        let cmd = String::from_utf8_lossy(data).into_owned();
        self.commands.lock().unwrap().push(cmd.clone());
        session.channel_success(ch)?;
        let (out, code) = match &self.exec {
            Exec::Hang => return Ok(()),
            Exec::Flood => {
                let h = session.handle();
                tokio::spawn(async move { while h.data(ch, vec![b'x'; 4096]).await.is_ok() {} });
                return Ok(());
            }
            Exec::Canned(answers) => match answers.iter().find(|(c, _)| cmd.starts_with(c)) {
                Some((_, out)) => (out.as_bytes().to_vec(), 0),
                None => (Vec::new(), 1),
            },
            #[cfg(unix)]
            Exec::Live { home, path } => {
                let mut child = tokio::process::Command::new("/bin/sh")
                    .args(["-c", &format!("exec 2>&1; {cmd}")])
                    .env_clear()
                    .env("HOME", home)
                    .env("PATH", format!("{}:/usr/bin:/bin", path.display()))
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::piped())
                    .spawn()?;
                self.inputs.insert(ch, child.stdin.take().unwrap());
                let mut out = child.stdout.take().unwrap();
                let h = session.handle();
                tokio::spawn(async move {
                    use tokio::io::AsyncReadExt;
                    let mut b = vec![0; 4096];
                    while let Ok(n) = out.read(&mut b).await {
                        if n == 0 || h.data(ch, b[..n].to_vec()).await.is_err() {
                            break;
                        }
                    }
                    let code = child.wait().await.ok().and_then(|s| s.code());
                    let _ = h.exit_status_request(ch, code.unwrap_or(1) as u32).await;
                    let _ = h.eof(ch).await;
                    let _ = h.close(ch).await;
                });
                return Ok(());
            }
            #[cfg(unix)]
            Exec::Shell { home } => {
                let o = tokio::process::Command::new("/bin/sh")
                    .args(["-c", &cmd])
                    .env_clear()
                    .env("HOME", home)
                    .env("PATH", "/usr/bin:/bin")
                    .kill_on_drop(true)
                    .output()
                    .await?;
                (o.stdout, o.status.code().unwrap_or(1) as u32)
            }
        };
        session.data(ch, out)?;
        session.exit_status_request(ch, code)?;
        session.eof(ch)?;
        session.close(ch)
    }
}
