//! The private keys in `~/.ssh`, to choose one from: path and type, never contents.
use crate::client::{expand, key_kind, read_key_file};
use serde::{Deserialize, Serialize};
use std::path::Path;
use ts_rs::TS;

const MAX_ENTRIES: usize = 1000;
/// Names `ssh` tries by itself, the preferred one first.
const DEFAULTS: [&str; 3] = ["id_ed25519", "id_ecdsa", "id_rsa"];

/// A private key in `~/.ssh` of the device that connects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export, rename = "SshKeyFile")]
pub struct KeyFile {
    /// `~/.ssh/<name>`.
    pub path: String,
    /// `ed25519`, `ecdsa` or `rsa`; `null` when only its passphrase would tell.
    pub kind: Option<String>,
}

/// The keys Octo can sign in with, the one to offer first at the start.
pub fn list() -> Vec<KeyFile> {
    expand("~/.ssh").map(|d| list_in(&d)).unwrap_or_default()
}

fn list_in(dir: &Path) -> Vec<KeyFile> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    // The usual names are looked for by themselves: they must not fall to the limit.
    let mut names: Vec<String> = entries
        .take(MAX_ENTRIES)
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| !DEFAULTS.contains(&n.as_str()))
        .chain(DEFAULTS.map(Into::into))
        .filter(|n| !n.contains(char::is_control))
        .collect();
    let rank = |n: &str| DEFAULTS.iter().position(|d| *d == n);
    names.sort_by_cached_key(|n| (rank(n).unwrap_or(DEFAULTS.len()), n.clone()));
    names
        .into_iter()
        .filter_map(|n| {
            let kind = key_kind(&read_key_file(&dir.join(&n))?)?;
            Some(KeyFile {
                path: format!("~/.ssh/{n}"),
                kind: kind.map(Into::into),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::{Algorithm, EcdsaCurve, LineEnding, PrivateKey};

    fn key(a: Algorithm) -> PrivateKey {
        PrivateKey::random(&mut rand::rng(), a).unwrap()
    }

    fn found(dir: &Path) -> Vec<(String, Option<String>)> {
        list_in(dir).into_iter().map(|k| (k.path, k.kind)).collect()
    }

    #[test]
    fn lists_private_keys_only_the_default_first() {
        let dir = tempfile::tempdir().unwrap();
        let put = |n: &str, t: &str| std::fs::write(dir.path().join(n), t).unwrap();
        let ed = key(Algorithm::Ed25519);
        let ec = key(Algorithm::Ecdsa {
            curve: EcdsaCurve::NistP256,
        });
        let sealed = ed.encrypt(&mut rand::rng(), "phrase").unwrap();
        put("a_work", &sealed.to_openssh(LineEnding::LF).unwrap());
        put("id_ecdsa", &ec.to_openssh(LineEnding::LF).unwrap());
        put("id_ed25519", &ed.to_openssh(LineEnding::CRLF).unwrap());
        let old = |kind: &str, dek: &str| {
            format!(
                "-----BEGIN {kind} PRIVATE KEY-----\nProc-Type: 4,ENCRYPTED\nDEK-Info: {dek},00\n\nAAAA\n-----END {kind} PRIVATE KEY-----\n"
            )
        };
        put("old", &old("RSA", "AES-128-CBC"));
        // Sealed in ways that cannot be opened here.
        put("old_3des", &old("RSA", "DES-EDE3-CBC"));
        put("old_256", &old("RSA", "AES-256-CBC"));
        put("old_ec", &old("EC", "AES-128-CBC"));
        let ppk = |a: &str| format!("PuTTY-User-Key-File-3: {a}\nEncryption: aes256-cbc\n");
        put("putty.ppk", &ppk("ssh-ed25519"));
        put("putty_dsa.ppk", &ppk("ssh-dss"));
        put("sealed8", "-----BEGIN ENCRYPTED PRIVATE KEY-----\nAAAA\n");
        put("id_ed25519.pub", &ed.public_key().to_openssh().unwrap());
        put("config", "Host a\n  IdentityFile ~/.ssh/a_work\n");
        put("known_hosts", "a ssh-ed25519 AAAA\n");
        put("id_rsa", "not a key");
        put("empty", "");
        std::fs::write(dir.path().join("binary"), [0xff, 0xfe, 0]).unwrap();
        std::fs::write(dir.path().join("huge"), vec![b'a'; 1 << 20]).unwrap();
        std::fs::create_dir(dir.path().join("folder")).unwrap();
        let s = |n: &str, k: Option<&str>| (format!("~/.ssh/{n}"), k.map(Into::into));
        assert_eq!(
            found(dir.path()),
            [
                s("id_ed25519", Some("ed25519")),
                s("id_ecdsa", Some("ecdsa")),
                s("a_work", Some("ed25519")),
                s("old", Some("rsa")),
                s("putty.ppk", Some("ed25519")),
                s("sealed8", None),
            ]
        );
    }

    #[test]
    fn the_default_key_is_found_in_a_crowded_folder() {
        let dir = tempfile::tempdir().unwrap();
        for i in 0..MAX_ENTRIES + 50 {
            std::fs::write(dir.path().join(format!("f{i}")), "").unwrap();
        }
        let text = key(Algorithm::Ed25519).to_openssh(LineEnding::LF).unwrap();
        std::fs::write(dir.path().join("id_ed25519"), &*text).unwrap();
        assert_eq!(found(dir.path()).len(), 1);
    }

    #[test]
    fn no_folder_no_keys() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(found(&dir.path().join("none")), []);
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_key_counts_and_a_dangling_link_or_unreadable_file_does_not() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let (dir, away) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let text = key(Algorithm::Ed25519).to_openssh(LineEnding::LF).unwrap();
        std::fs::write(away.path().join("k"), &*text).unwrap();
        symlink(away.path().join("k"), dir.path().join("linked")).unwrap();
        symlink(away.path().join("gone"), dir.path().join("dangling")).unwrap();
        let locked = dir.path().join("locked");
        std::fs::write(&locked, "x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let want = ("~/.ssh/linked".to_string(), Some("ed25519".to_string()));
        assert_eq!(found(dir.path()), [want]);
    }
}
