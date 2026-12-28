//! `<data>/ssh.json`: the servers this device connects to. Local to the device; a saved
//! password is sealed with the device's at-rest key and bound to its server and user.
use crate::{Auth, AuthInput, AuthView, HostPatch, HostView, NewHost, Secret, Target};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use octo_core::crypto::{self, CryptoError, Key};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zeroize::Zeroizing;

const MAX_HOSTS: usize = 200;
const MAX_NAME: usize = 200;
const MAX_ID: usize = 128;
const MAX_HOST: usize = 253;
const MAX_USER: usize = 128;
const MAX_PATH: usize = 4096;
const MAX_PASSWORD: usize = 1024;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("no such SSH host")]
    NotFound,
    #[error("{0}")]
    Invalid(&'static str),
    /// Another host key is trusted; replacing it needs its fingerprint.
    #[error("another host key is trusted for this server")]
    KeyHeld,
    /// Left as it is, for the user to repair or delete.
    #[error("ssh.json is damaged")]
    Damaged,
    #[error("{0}")]
    Crypto(#[from] CryptoError),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

type Result<T> = std::result::Result<T, StoreError>;

#[derive(Serialize, Deserialize, Default)]
struct File {
    hosts: Vec<Host>,
}

#[derive(Serialize, Deserialize)]
struct Host {
    id: String,
    name: String,
    user: String,
    host: String,
    port: u16,
    auth: StoredAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    device_id: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum StoredAuth {
    Key {
        path: String,
    },
    Password {
        /// Base64 of the sealed password.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sealed: Option<String>,
    },
}

impl Host {
    fn view(&self) -> HostView {
        HostView {
            id: self.id.clone(),
            name: self.name.clone(),
            user: self.user.clone(),
            host: self.host.clone(),
            port: self.port,
            auth: match &self.auth {
                StoredAuth::Key { path } => AuthView::Key { path: path.clone() },
                StoredAuth::Password { sealed } => AuthView::Password {
                    saved: sealed.is_some(),
                },
            },
            host_key: self.host_key.clone(),
            device_id: self.device_id.clone(),
        }
    }

    /// Ties a sealed password to where it may be sent.
    fn aad(&self) -> Vec<u8> {
        format!(
            "octo-ssh-password-v1\0{}\0{}\0{}\0{}",
            self.id, self.user, self.host, self.port
        )
        .into_bytes()
    }
}

/// One line of display text, cut to `MAX_NAME` characters.
pub(crate) fn one_line(s: &str) -> String {
    let spaced: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(MAX_NAME).collect()
}

/// A host or user name: no spaces, and not something a command line would take for an option.
fn plain(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && !s.starts_with('-')
        && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// An IPv6 address may be typed in brackets; it is kept without them.
fn bare(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .filter(|h| h.parse::<std::net::Ipv6Addr>().is_ok())
        .unwrap_or(host)
}

fn check_server(user: &str, host: &str, port: u16) -> Result<()> {
    if !plain(host, MAX_HOST) || host.contains(['[', ']']) {
        return Err(StoreError::Invalid("host is not a host name or address"));
    }
    if !plain(user, MAX_USER) {
        return Err(StoreError::Invalid("user is not a user name"));
    }
    if port == 0 {
        return Err(StoreError::Invalid("port must be 1-65535"));
    }
    Ok(())
}

/// `SHA256:` and 43 characters of unpadded base64.
fn is_fingerprint(s: &str) -> bool {
    s.strip_prefix("SHA256:").is_some_and(|b| {
        b.len() == 43
            && b.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '/')
    })
}

fn check_key_path(path: &str) -> Result<()> {
    if path.len() > MAX_PATH || crate::client::expand(path).is_none() {
        return Err(StoreError::Invalid(
            "key must be an absolute path or start with ~/",
        ));
    }
    Ok(())
}

fn check_password(p: &Secret) -> Result<()> {
    if p.expose().is_empty() || p.expose().len() > MAX_PASSWORD {
        return Err(StoreError::Invalid("password is empty or too long"));
    }
    Ok(())
}

fn check_fingerprint(s: &str) -> Result<()> {
    if !is_fingerprint(s) {
        return Err(StoreError::Invalid("not a SHA256 fingerprint"));
    }
    Ok(())
}

/// A server that is not in the store (yet), checked as if it were added.
pub fn draft(new: NewHost) -> Result<Target> {
    let host = bare(&new.host).to_string();
    check_server(&new.user, &host, new.port)?;
    new.host_key.as_deref().map_or(Ok(()), check_fingerprint)?;
    let auth = match new.auth {
        AuthInput::Key { path } => {
            let path = path.trim();
            check_key_path(path)?;
            Auth::Key(path.into())
        }
        AuthInput::Password { password } => {
            password.as_ref().map_or(Ok(()), check_password)?;
            Auth::Password(password)
        }
    };
    Ok(Target {
        user: new.user,
        host,
        port: new.port,
        auth,
        host_key: new.host_key,
    })
}

pub struct HostStore {
    path: PathBuf,
    key_path: PathBuf,
    /// Held over each read-change-write of the file.
    lock: Mutex<()>,
}

impl HostStore {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            path: data_dir.join("ssh.json"),
            key_path: data_dir.join("keys").join("private.key"),
            lock: Mutex::new(()),
        }
    }

    fn load(&self) -> Result<File> {
        match std::fs::read(&self.path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|_| StoreError::Damaged),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(File::default()),
            Err(e) => Err(e.into()),
        }
    }

    fn save(&self, f: &File) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = serde_json::to_vec_pretty(f).map_err(|_| StoreError::Damaged)?;
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
        let written = (|| {
            let mut out = octo_core::fsutil::create_new_private(&tmp)?;
            out.write_all(&body)?;
            out.sync_all()?;
            std::fs::rename(&tmp, &self.path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(written?)
    }

    /// Runs `f` on the host and saves the file.
    fn change(&self, id: &str, f: impl FnOnce(&mut Host) -> Result<()>) -> Result<HostView> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        let h = file
            .hosts
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or(StoreError::NotFound)?;
        f(h)?;
        let view = h.view();
        self.save(&file)?;
        Ok(view)
    }

    /// Sets how `h` is signed in to; its user, host and port are final by now.
    fn set_auth(&self, h: &mut Host, auth: AuthInput) -> Result<()> {
        h.auth = match auth {
            AuthInput::Key { path } => {
                let path = path.trim();
                check_key_path(path)?;
                StoredAuth::Key { path: path.into() }
            }
            AuthInput::Password { password: None } => StoredAuth::Password { sealed: None },
            AuthInput::Password { password: Some(p) } => {
                check_password(&p)?;
                let key = Key::load_or_create(&self.key_path)?;
                let sealed = crypto::encrypt(&key, p.expose().as_bytes(), &h.aad())?;
                StoredAuth::Password {
                    sealed: Some(STANDARD.encode(sealed)),
                }
            }
        };
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<HostView>> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        Ok(self.load()?.hosts.iter().map(Host::view).collect())
    }

    pub fn add(&self, mut new: NewHost) -> Result<HostView> {
        new.host = bare(&new.host).to_string();
        check_server(&new.user, &new.host, new.port)?;
        new.host_key.as_deref().map_or(Ok(()), check_fingerprint)?;
        if new.device_id.as_deref().is_some_and(|d| !plain(d, MAX_ID)) {
            return Err(StoreError::Invalid("not a device id"));
        }
        let name = one_line(new.name.as_deref().unwrap_or_default());
        let mut h = Host {
            id: uuid::Uuid::new_v4().simple().to_string(),
            name: if name.is_empty() {
                format!("{}@{}", new.user, new.host)
            } else {
                name
            },
            user: new.user,
            host: new.host,
            port: new.port,
            auth: StoredAuth::Password { sealed: None },
            host_key: new.host_key,
            device_id: new.device_id,
        };
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        if file.hosts.len() >= MAX_HOSTS {
            return Err(StoreError::Invalid("too many SSH hosts"));
        }
        self.set_auth(&mut h, new.auth)?;
        let view = h.view();
        file.hosts.push(h);
        self.save(&file)?;
        Ok(view)
    }

    /// Another host or port is another server: its trusted key goes. The saved password goes
    /// with any change of where it would be sent, unless the patch brings a new one.
    pub fn patch(&self, id: &str, p: HostPatch) -> Result<HostView> {
        self.change(id, |h| {
            let user = p.user.unwrap_or_else(|| h.user.clone());
            let host = p
                .host
                .map_or_else(|| h.host.clone(), |n| bare(&n).to_string());
            let port = p.port.unwrap_or(h.port);
            check_server(&user, &host, port)?;
            let moved = host != h.host || port != h.port;
            if moved {
                h.host_key = None;
            }
            if (moved || user != h.user)
                && let StoredAuth::Password { sealed } = &mut h.auth
            {
                *sealed = None;
            }
            (h.user, h.host, h.port) = (user, host, port);
            if let Some(n) = p.name.as_deref().map(one_line).filter(|n| !n.is_empty()) {
                h.name = n;
            }
            match p.auth {
                Some(a) => self.set_auth(h, a),
                None => Ok(()),
            }
        })
    }

    pub fn remove(&self, id: &str) -> Result<()> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut file = self.load()?;
        let before = file.hosts.len();
        file.hosts.retain(|h| h.id != id);
        if file.hosts.len() == before {
            return Err(StoreError::NotFound);
        }
        self.save(&file)
    }

    /// Which network device this server is; none: known by SSH only.
    pub fn link(&self, id: &str, device_id: Option<&str>) -> Result<HostView> {
        self.change(id, |h| {
            h.device_id = device_id.map(Into::into);
            Ok(())
        })
    }

    /// Trusts the host key the user confirmed. To replace a trusted key, `replaces` must name it.
    pub fn trust_key(
        &self,
        id: &str,
        fingerprint: &str,
        replaces: Option<&str>,
    ) -> Result<HostView> {
        check_fingerprint(fingerprint)?;
        self.change(id, |h| {
            match h.host_key.as_deref() {
                Some(held) if held != fingerprint && replaces != Some(held) => {
                    return Err(StoreError::KeyHeld);
                }
                _ => h.host_key = Some(fingerprint.into()),
            }
            Ok(())
        })
    }

    /// The host with its saved password opened. One that does not open (another key, or an
    /// entry changed by hand) counts as not saved.
    pub fn target(&self, id: &str) -> Result<Target> {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let file = self.load()?;
        let h = file
            .hosts
            .iter()
            .find(|h| h.id == id)
            .ok_or(StoreError::NotFound)?;
        let auth = match &h.auth {
            StoredAuth::Key { path } => Auth::Key(path.clone()),
            StoredAuth::Password { sealed: None } => Auth::Password(None),
            StoredAuth::Password { sealed: Some(s) } => {
                let key = Key::load_or_create(&self.key_path)?;
                let opened = STANDARD
                    .decode(s)
                    .ok()
                    .and_then(|b| crypto::decrypt(&key, &b, &h.aad()).ok())
                    .map(Zeroizing::new)
                    .and_then(|b| std::str::from_utf8(&b).ok().map(Secret::new));
                Auth::Password(opened)
            }
        };
        Ok(Target {
            user: h.user.clone(),
            host: h.host.clone(),
            port: h.port,
            auth,
            host_key: h.host_key.clone(),
        })
    }
}
