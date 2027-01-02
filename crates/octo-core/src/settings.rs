use crate::apis::{ApiConnection, ApiView};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};
use ts_rs::TS;

pub const DEFAULT_OLLAMA_URL: &str = "http://127.0.0.1:11434";
pub const DEFAULT_HISTORY_BUDGET: usize = 24_000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub ollama_url: String,
    pub openrouter_api_key: Option<String>,
    /// Changed only through [`crate::Hub::save_api`] and [`crate::Hub::remove_api`].
    pub apis: Vec<ApiConnection>,
    pub history_char_budget: usize,
    pub relay_url: Option<String>,
    pub node_name: Option<String>,
    /// This device's label for its network (default in the UI: the relay host).
    pub network_name: Option<String>,
    /// Copy Public files that other devices have and this one does not (never overwrites).
    pub public_sync: bool,
    /// The same for Private, on a device with access.
    pub private_sync: bool,
    /// Private files may be opened in other apps of this device, which get a decrypted copy.
    pub open_private: bool,
    /// Direct connections on the local network; `None`: the default of this kind of device.
    pub lan: Option<bool>,
    /// Octo's files folder (`<picked>/octo`) holding the Public folder; `None`: `<data>/public`.
    /// Changed only through [`crate::Hub::set_files_root`].
    pub files_root: Option<PathBuf>,
    /// Pinned windows of this device's UI. Changed only through [`crate::Hub::set_pins`].
    pub pins: Vec<crate::windows::Window>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            ollama_url: DEFAULT_OLLAMA_URL.into(),
            openrouter_api_key: None,
            apis: Vec::new(),
            history_char_budget: DEFAULT_HISTORY_BUDGET,
            relay_url: None,
            node_name: None,
            network_name: None,
            public_sync: false,
            private_sync: false,
            open_private: false,
            lan: None,
            files_root: None,
            pins: Vec::new(),
        }
    }
}

/// Keys are redacted so they can never end up in logs.
impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Settings")
            .field("ollama_url", &self.ollama_url)
            .field(
                "openrouter_api_key",
                &self.openrouter_api_key.as_ref().map(|_| "<set>"),
            )
            .field("apis", &self.apis.len())
            .field("history_char_budget", &self.history_char_budget)
            .field("relay_url", &self.relay_url)
            .field("node_name", &self.node_name)
            .field("network_name", &self.network_name)
            .field("public_sync", &self.public_sync)
            .field("private_sync", &self.private_sync)
            .field("open_private", &self.open_private)
            .field("lan", &self.lan)
            .field("files_root", &self.files_root)
            .field("pins", &self.pins.len())
            .finish()
    }
}

/// What the API returns: the key is masked.
#[derive(Debug, Clone, Serialize, TS)]
#[ts(export)]
pub struct SettingsView {
    pub ollama_url: String,
    pub openrouter_api_key: Option<String>,
    pub apis: Vec<ApiView>,
    #[ts(type = "number")]
    pub history_char_budget: usize,
    pub relay_url: Option<String>,
    pub node_name: Option<String>,
    pub network_name: Option<String>,
    pub public_sync: bool,
    pub private_sync: bool,
    /// The Public folder in use (absolute).
    pub public_dir: String,
    /// What the UI prefills when `node_name` is not chosen yet: host name, or platform and
    /// short id.
    pub suggested_name: String,
}

/// The part of the settings the network node cares about.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NetSettings {
    pub relay_url: Option<String>,
    pub node_name: Option<String>,
    pub public_sync: bool,
    pub private_sync: bool,
    pub lan: Option<bool>,
}

/// Absent field = unchanged. `openrouter_api_key: ""` clears the key.
#[derive(Debug, Default, Deserialize, TS)]
#[ts(export)]
pub struct SettingsPatch {
    #[ts(optional)]
    pub ollama_url: Option<String>,
    #[ts(optional)]
    pub openrouter_api_key: Option<String>,
    #[ts(optional, type = "number")]
    pub history_char_budget: Option<usize>,
    /// `ws://host:port/relay`; `""` clears.
    #[ts(optional)]
    pub relay_url: Option<String>,
    /// Display name of this node (max 64 chars); `""` resets to the default.
    #[ts(optional)]
    pub node_name: Option<String>,
    /// This device's label for its network (max 64 chars); `""` resets to the relay host.
    #[ts(optional)]
    pub network_name: Option<String>,
    #[ts(optional)]
    pub public_sync: Option<bool>,
    #[ts(optional)]
    pub private_sync: Option<bool>,
    /// Let other apps of this device open Private files.
    #[ts(optional)]
    pub open_private: Option<bool>,
    /// Direct connections on the local network.
    #[ts(optional)]
    pub lan: Option<bool>,
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("ollama_url must start with http:// or https://")]
    BadUrl,
    #[error("history_char_budget must be positive")]
    BadBudget,
    #[error("relay_url must start with ws:// or wss://")]
    BadRelayUrl,
    #[error("node_name must not contain control characters")]
    BadName,
    #[error("settings file: {0}")]
    Io(#[from] std::io::Error),
    #[error("settings file is not valid JSON")]
    Parse,
    #[error("cannot serialize settings")]
    Serialize,
}

/// A parseable URL with one of `schemes`, a host and no credentials.
pub(crate) fn valid_url(u: &str, schemes: &[&str]) -> bool {
    url::Url::parse(u).is_ok_and(|p| {
        schemes.contains(&p.scheme())
            && p.host().is_some()
            && p.username().is_empty()
            && p.password().is_none()
    })
}

/// A readable default for the device name: the host name, or the platform when the host
/// name says nothing (Android reports `localhost`).
pub fn suggested_name() -> String {
    suggested_name_for(host_name(), "")
}

/// The suggestion for the device with id `node_id`: `host`, or else the platform followed by
/// the short id (every device of a platform would otherwise get the same suggestion).
pub fn suggested_name_for(host: Option<String>, node_id: &str) -> String {
    host.unwrap_or_else(|| {
        let platform = if cfg!(target_os = "android") {
            "Android device"
        } else {
            "This device"
        };
        match crate::nodes::short_id(node_id) {
            "" => platform.into(),
            id => format!("{platform} {id}"),
        }
    })
}

/// The host name, when it says something.
fn host_name() -> Option<String> {
    ["HOSTNAME", "COMPUTERNAME"]
        .iter()
        .filter_map(|k| std::env::var(k).ok())
        .chain(std::fs::read_to_string("/proc/sys/kernel/hostname").ok())
        .chain(std::fs::read_to_string("/etc/hostname").ok())
        .map(|h| {
            h.trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>()
        })
        .find(|h| !h.is_empty() && !h.eq_ignore_ascii_case("localhost"))
}

pub fn mask_key(key: &str) -> String {
    let n = key.chars().count();
    if n < 12 {
        return "...".into();
    }
    let head: String = key.chars().take(3).collect();
    let tail: String = key.chars().skip(n - 4).collect();
    format!("{head}...{tail}")
}

impl Settings {
    /// The Public folder to use: inside `files_root` while that folder exists, else
    /// `<data>/public` (a missing root, e.g. an unplugged drive, is never created).
    pub fn public_dir(&self, data_dir: &Path) -> PathBuf {
        match self.files_root.as_deref() {
            Some(r) if r.is_dir() => crate::files::root::public_of(r),
            _ => data_dir.join("public"),
        }
    }

    /// The view on the device with id `node_id` (its suggested name is distinct), reporting
    /// the Public folder in use (the hub knows it, see `Files::public_dir`).
    pub fn view_with(&self, node_id: &str, public_dir: &Path) -> SettingsView {
        SettingsView {
            ollama_url: self.ollama_url.clone(),
            openrouter_api_key: self.openrouter_api_key.as_deref().map(mask_key),
            apis: self.apis.iter().map(ApiConnection::view).collect(),
            history_char_budget: self.history_char_budget,
            relay_url: self.relay_url.clone(),
            node_name: self.node_name.clone(),
            network_name: self.network_name.clone(),
            public_sync: self.public_sync,
            private_sync: self.private_sync,
            public_dir: public_dir.to_string_lossy().into_owned(),
            suggested_name: suggested_name_for(host_name(), node_id),
        }
    }

    pub fn net(&self) -> NetSettings {
        NetSettings {
            relay_url: self.relay_url.clone(),
            node_name: self.node_name.clone(),
            public_sync: self.public_sync,
            private_sync: self.private_sync,
            lan: self.lan,
        }
    }

    /// Validates the whole patch before changing anything.
    pub fn apply(&mut self, p: SettingsPatch) -> Result<(), SettingsError> {
        let url = match p.ollama_url {
            Some(u) => {
                let u = u.trim().trim_end_matches('/').to_string();
                if !valid_url(&u, &["http", "https"]) {
                    return Err(SettingsError::BadUrl);
                }
                Some(u)
            }
            None => None,
        };
        if p.history_char_budget == Some(0) {
            return Err(SettingsError::BadBudget);
        }
        let relay = match p.relay_url {
            Some(u) => {
                let u = u.trim().to_string();
                if u.is_empty() {
                    Some(None)
                } else if valid_url(&u, &["ws", "wss"]) {
                    Some(Some(u))
                } else {
                    return Err(SettingsError::BadRelayUrl);
                }
            }
            None => None,
        };
        if let Some(r) = relay {
            self.relay_url = r;
        }
        if p.node_name
            .as_deref()
            .is_some_and(|n| n.chars().any(char::is_control))
        {
            return Err(SettingsError::BadName);
        }
        if let Some(n) = p.node_name {
            let n: String = n.trim().chars().take(64).collect();
            self.node_name = (!n.is_empty()).then_some(n);
        }
        if let Some(n) = p.network_name {
            let n: String = n.trim().chars().take(64).collect();
            self.network_name = (!n.is_empty()).then_some(n);
        }
        if let Some(on) = p.public_sync {
            self.public_sync = on;
        }
        if let Some(on) = p.private_sync {
            self.private_sync = on;
        }
        if let Some(on) = p.open_private {
            self.open_private = on;
        }
        if let Some(on) = p.lan {
            self.lan = Some(on);
        }
        if let Some(u) = url {
            self.ollama_url = u;
        }
        if let Some(k) = p.openrouter_api_key {
            let k = k.trim();
            self.openrouter_api_key = (!k.is_empty()).then(|| k.to_string());
        }
        if let Some(b) = p.history_char_budget {
            self.history_char_budget = b;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, SettingsError> {
        match std::fs::read(path) {
            Ok(b) => serde_json::from_slice(&b).map_err(|_| SettingsError::Parse),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes atomically (temp file with mode 0600, then rename).
    pub fn save(&self, path: &Path) -> Result<(), SettingsError> {
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(self).map_err(|_| SettingsError::Serialize)?;
        let _ = std::fs::remove_file(&tmp);
        let mut f = crate::fsutil::create_new_private(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}
