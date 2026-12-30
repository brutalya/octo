//! SSH servers this device connects to: the host store, the client, and what runs there.
//! Octo reads the user's keys and never changes a server's SSH setup.
//!
//! A crate of its own so that `octo-core` does not carry an SSH stack.

pub mod client;
pub mod config_file;
mod detect;
pub mod install;
pub mod keys;
mod listening;
pub mod ports;
pub mod relay;
pub mod store;
pub mod terminal;

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use zeroize::Zeroizing;

/// A password or passphrase: wiped when dropped, never printed.
#[derive(Clone, Deserialize)]
#[serde(from = "String")]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(s: impl Into<String>) -> Self {
        Self(Zeroizing::new(s.into()))
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl From<String> for Secret {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(..)")
    }
}

/// How a host is signed in to, as the UI sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[ts(export, rename = "SshAuth")]
pub enum AuthView {
    /// A key file on the device that connects; read when needed, never copied.
    Key {
        path: String,
    },
    Password {
        saved: bool,
    },
}

/// A server reached by SSH from the device that keeps this entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "SshHost")]
pub struct HostView {
    pub id: String,
    pub name: String,
    pub user: String,
    pub host: String,
    pub port: u16,
    pub auth: AuthView,
    /// SHA-256 fingerprint of the host key the user trusted; `null` before the first connect.
    pub host_key: Option<String>,
    /// The network device this server is; `null`: known by SSH only.
    pub device_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AuthInput {
    Key {
        path: String,
    },
    /// With `password`, it is saved (sealed); without, it is asked for at every connect.
    Password {
        #[serde(default)]
        password: Option<Secret>,
    },
}

fn default_port() -> u16 {
    22
}

#[derive(Debug, Clone, Deserialize)]
pub struct NewHost {
    #[serde(default)]
    pub name: Option<String>,
    pub user: String,
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    pub auth: AuthInput,
    /// The fingerprint the user confirmed while checking the server.
    #[serde(default)]
    pub host_key: Option<String>,
    #[serde(default)]
    pub device_id: Option<String>,
}

/// Absent fields stay as they are.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HostPatch {
    pub name: Option<String>,
    pub user: Option<String>,
    pub host: Option<String>,
    pub port: Option<u16>,
    pub auth: Option<AuthInput>,
}

/// Everything a connection needs; a saved password is opened here.
#[derive(Debug, Clone)]
pub struct Target {
    pub user: String,
    pub host: String,
    pub port: u16,
    pub auth: Auth,
    /// The trusted fingerprint.
    pub host_key: Option<String>,
}

#[derive(Debug, Clone)]
pub enum Auth {
    Key(String),
    Password(Option<Secret>),
}

/// What was found on a server. Empty strings: a system Octo does not know.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "SshDetected")]
pub struct Detected {
    /// `Linux`, `Darwin`, `Windows`, or whatever `uname -s` says.
    pub os: String,
    /// `x86_64`, `aarch64`, or as the system names it.
    pub arch: String,
    pub octo_installed: bool,
    /// `null`: the server has no way to tell.
    pub octo_running: Option<bool>,
    /// `null` when the installed node does not report one.
    pub octo_version: Option<String>,
}

/// The outcome of one connection attempt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
#[ts(export, rename = "SshCheck")]
pub enum CheckResult {
    Ok(Detected),
    /// First connect: nothing was sent yet; the user confirms the fingerprint.
    UnknownKey {
        fingerprint: String,
    },
    /// Not the key the user trusted: refused.
    ChangedKey {
        trusted: String,
        fingerprint: String,
    },
    NeedsPassword,
    NeedsPassphrase {
        /// One was given and did not open the key.
        wrong: bool,
    },
    /// The key file is missing or is not a private key.
    KeyUnreadable,
    AuthFailed,
    Unreachable {
        error: String,
    },
}

/// A host of `~/.ssh/config`, offered when adding one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "SshSuggestion")]
pub struct Suggestion {
    pub name: String,
    pub host: String,
    pub user: Option<String>,
    pub port: u16,
    pub key: Option<String>,
    /// An `IdentityFile` is set that Octo cannot use (a relative path, or a token such as `%h`).
    #[serde(default)]
    pub other_key: bool,
}
