//! The recovery phrase and the master key of Private (network v2).
//!
//! A network has one recovery phrase: 12 BIP39 words (128 bits) shown once when it is made and
//! never stored. The master key is derived from it, so typing the phrase on a new device gives
//! the same key back. Only devices with full access to Private hold the master key
//! (`<data>/keys/master.key`, owner-only), bound to the network it belongs to.

use blake2::{Blake2s256, Digest};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;
use zeroize::{Zeroize, Zeroizing};

const WORDS: usize = 12;

/// How far ahead of this device's clock a received key may be dated.
const MAX_CLOCK_SKEW_MS: u64 = 24 * 3600 * 1000;

#[derive(Debug, thiserror::Error)]
pub enum RecoveryError {
    #[error("the recovery phrase is not valid: check every word")]
    BadPhrase,
    #[error("the master key is malformed")]
    BadKey,
    #[error("master key file: {0}")]
    Io(#[from] std::io::Error),
}

/// A recovery phrase. `Debug` never prints the words.
pub struct Phrase(bip39::Mnemonic);

impl std::fmt::Debug for Phrase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Phrase(..)")
    }
}

impl Phrase {
    pub fn generate() -> Result<Self, RecoveryError> {
        let mut entropy = Zeroizing::new([0u8; 16]);
        rand::fill(&mut entropy[..]);
        bip39::Mnemonic::from_entropy(&entropy[..])
            .map(Self)
            .map_err(|_| RecoveryError::BadPhrase)
    }

    /// The phrase as typed: case and spacing do not matter, the words and checksum do.
    pub fn parse(typed: &str) -> Result<Self, RecoveryError> {
        let words: Vec<String> = typed.split_whitespace().map(str::to_lowercase).collect();
        if words.len() != WORDS {
            return Err(RecoveryError::BadPhrase);
        }
        let joined = Zeroizing::new(words.join(" "));
        bip39::Mnemonic::parse_normalized(&joined)
            .map(Self)
            .map_err(|_| RecoveryError::BadPhrase)
    }

    pub fn words(&self) -> Vec<&'static str> {
        self.0.words().collect()
    }

    /// The master key this phrase opens. The derivation is fixed forever: BIP39 seed (no
    /// passphrase), then BLAKE2s-256 under the context `octo-master-v1`.
    pub fn master_key(&self) -> MasterKey {
        let seed = Zeroizing::new(self.0.to_seed_normalized(""));
        let mut h = Blake2s256::new();
        h.update(b"octo-master-v1");
        h.update(&seed[..]);
        MasterKey(h.finalize().into())
    }
}

/// The master key of Private, zeroized on drop. Not `Clone`; `Debug` never prints it.
pub struct MasterKey([u8; 32]);

impl Drop for MasterKey {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl std::fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MasterKey({})", self.id())
    }
}

impl MasterKey {
    /// A short public fingerprint (16 hex digits): tells keys apart without revealing them.
    pub fn id(&self) -> String {
        let mut h = Blake2s256::new();
        h.update(b"octo-master-id-v1");
        h.update(self.0);
        hex(&h.finalize()[..8])
    }

    /// Lowercase hex of the key, for an encrypted session or the key file only.
    pub fn to_hex(&self) -> String {
        hex(&self.0)
    }

    /// A 32-byte subkey for one purpose, named by `label` (fixed forever once used).
    pub(crate) fn derive(&self, label: &[u8]) -> Zeroizing<[u8; 32]> {
        let mut h = Blake2s256::new();
        h.update(b"octo-master-derive-v1");
        h.update((label.len() as u64).to_le_bytes());
        h.update(label);
        h.update(self.0);
        Zeroizing::new(h.finalize().into())
    }

    /// The recovery signing key of this network (label `recovery-sign-v1`, fixed forever). Its
    /// public half goes to every member; a device that types the phrase proves it by signing.
    pub fn recovery(&self) -> RecoverySigner {
        RecoverySigner(ed25519_dalek::SigningKey::from_bytes(
            &self.derive(b"recovery-sign-v1"),
        ))
    }

    pub fn from_hex(s: &str) -> Result<Self, RecoveryError> {
        if s.len() != 64 || !s.is_ascii() {
            return Err(RecoveryError::BadKey);
        }
        let mut b = [0u8; 32];
        for (i, out) in b.iter_mut().enumerate() {
            *out =
                u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| RecoveryError::BadKey)?;
        }
        Ok(Self(b))
    }
}

/// Signs with the recovery key (ed25519). `Debug` shows only the public key; the secret is
/// zeroized on drop.
pub struct RecoverySigner(ed25519_dalek::SigningKey);

impl std::fmt::Debug for RecoverySigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RecoverySigner({})", hex(&self.public()))
    }
}

impl RecoverySigner {
    pub fn public(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    pub fn sign(&self, msg: &[u8]) -> [u8; 64] {
        use ed25519_dalek::Signer;
        self.0.sign(msg).to_bytes()
    }
}

/// Whether `sig` is a signature of `msg` by the recovery key `public` (strict: no malleable or
/// weak keys).
pub fn verify_recovery(public: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
    let Ok(k) = ed25519_dalek::VerifyingKey::from_bytes(public) else {
        return false;
    };
    k.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(sig))
        .is_ok()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

/// The master key as a device holds it: for which network, and the decision that made it
/// (`ts` in ms, `by` the device that made it). A later decision wins; on equal `ts` the larger
/// `by`.
#[derive(Debug)]
pub struct Stored {
    pub key: MasterKey,
    pub network: String,
    pub ts: u64,
    pub by: String,
}

#[derive(Serialize, Deserialize)]
struct File {
    network: String,
    key: String,
    ts: u64,
    by: String,
}

impl Stored {
    pub fn new(key: MasterKey, network: &str, ts: u64, by: &str) -> Self {
        Self {
            key,
            network: network.to_owned(),
            ts,
            by: by.to_owned(),
        }
    }

    pub fn newer_than(&self, other: &Stored) -> bool {
        (self.ts, self.by.as_str()) > (other.ts, other.by.as_str())
    }

    /// Dated more than a day past `now_ms`: such a key would outrank every honest key for
    /// good, so it is refused.
    pub fn from_the_future(&self, now_ms: u64) -> bool {
        self.ts > now_ms.saturating_add(MAX_CLOCK_SKEW_MS)
    }

    /// The key held for `network`. A key for another network (this device left it) is
    /// deleted and `None` returned.
    pub fn load(path: &Path, network: &str) -> Result<Option<Self>, RecoveryError> {
        let bytes = match std::fs::read(path) {
            Ok(b) => Zeroizing::new(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let f: File = serde_json::from_slice(&bytes).map_err(|_| RecoveryError::BadKey)?;
        let f = Zeroizing::new(f);
        if f.network != network {
            Self::forget(path)?;
            return Ok(None);
        }
        Ok(Some(Self {
            key: MasterKey::from_hex(&f.key)?,
            network: f.network.clone(),
            ts: f.ts,
            by: f.by.clone(),
        }))
    }

    /// Writes the key file atomically, owner-only.
    pub fn save(&self, path: &Path) -> Result<(), RecoveryError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let body = Zeroizing::new(
            serde_json::to_vec(&File {
                network: self.network.clone(),
                key: self.key.to_hex(),
                ts: self.ts,
                by: self.by.clone(),
            })
            .map_err(|_| RecoveryError::BadKey)?,
        );
        let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::new_v4().simple()));
        let written = (|| {
            let mut f = crate::fsutil::create_new_private(&tmp)?;
            f.write_all(&body)?;
            f.sync_all()?;
            std::fs::rename(&tmp, path)
        })();
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        Ok(written?)
    }

    /// Deletes the key file (nothing to do if there is none).
    pub fn forget(path: &Path) -> Result<(), RecoveryError> {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }
}

impl Zeroize for File {
    fn zeroize(&mut self) {
        self.key.zeroize();
    }
}
