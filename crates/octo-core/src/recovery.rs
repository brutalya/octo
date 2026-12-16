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

    /// The recovery signing key of this network: BLAKE2s-256 of the BIP39 seed under the
    /// context `octo-recovery-sign-v1` (fixed forever), a branch the master key does not reach.
    /// Its public half goes to every member; only a device that types the phrase can sign, so
    /// a device that merely held the master key (stolen, removed) cannot admit itself.
    pub fn recovery(&self) -> RecoverySigner {
        let seed = Zeroizing::new(self.0.to_seed_normalized(""));
        let mut h = Blake2s256::new();
        h.update(b"octo-recovery-sign-v1");
        h.update(&seed[..]);
        let k: Zeroizing<[u8; 32]> = Zeroizing::new(h.finalize().into());
        RecoverySigner(ed25519_dalek::SigningKey::from_bytes(&k))
    }

    pub fn words(&self) -> Vec<&'static str> {
        self.0.words().collect()
    }

    /// The secret half the master key is made from: BLAKE2s-256 of the BIP39 seed (no
    /// passphrase) under `octo-master-seed-v1` (fixed forever). It gives nothing about the
    /// recovery signer.
    pub fn master_seed(&self) -> MasterSeed {
        let seed = Zeroizing::new(self.0.to_seed_normalized(""));
        let mut h = Blake2s256::new();
        h.update(b"octo-master-seed-v1");
        h.update(&seed[..]);
        MasterSeed(Zeroizing::new(h.finalize().into()))
    }

    /// The master key this phrase opens: its master seed bound to its public recovery key
    /// (`MasterKey::bound`). Fixed forever, so the same words give the same key on any device.
    pub fn master_key(&self) -> MasterKey {
        MasterKey::bound(&self.master_seed(), &self.recovery().public())
    }
}

/// The secret the master key is derived from, with the public recovery key. It is what is
/// stored and sent, so the recovery key cannot be changed without changing the master key.
/// Zeroized on drop; `Debug` never prints it.
pub struct MasterSeed(Zeroizing<[u8; 32]>);

impl std::fmt::Debug for MasterSeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("MasterSeed(..)")
    }
}

impl MasterSeed {
    pub fn to_hex(&self) -> String {
        hex(&self.0[..])
    }

    pub fn from_hex(s: &str) -> Result<Self, RecoveryError> {
        unhex32(s).map(|b| Self(Zeroizing::new(b)))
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

    /// The member certificate signing key (label `member-cert-v1`, fixed forever): a device
    /// that holds the master key certifies members with it, so a device that only typed the
    /// phrase can tell a member from a stranger. Not the recovery key: that one needs the words.
    pub fn cert_signer(&self) -> RecoverySigner {
        RecoverySigner(ed25519_dalek::SigningKey::from_bytes(
            &self.derive(b"member-cert-v1"),
        ))
    }

    pub fn from_hex(s: &str) -> Result<Self, RecoveryError> {
        unhex32(s).map(Self)
    }

    /// The master key of `seed` and the public recovery key `recovery`: BLAKE2s-256 under
    /// `octo-master-v2` over both (fixed forever). A device that holds the master key cannot
    /// pair it with another recovery key.
    pub fn bound(seed: &MasterSeed, recovery: &[u8; 32]) -> Self {
        let mut h = Blake2s256::new();
        h.update(b"octo-master-v2");
        h.update(&seed.0[..]);
        h.update(recovery);
        Self(h.finalize().into())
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
    /// Derived from `seed` and `recovery`, never stored or sent itself.
    pub key: MasterKey,
    pub seed: MasterSeed,
    /// Public recovery key of the phrase (the master key cannot give it: it travels with it).
    pub recovery: [u8; 32],
    /// The recovery key's signature naming the network (checked by the network crate).
    pub net_sig: [u8; 64],
    pub network: String,
    pub ts: u64,
    pub by: String,
}

#[derive(Serialize, Deserialize)]
struct File {
    network: String,
    seed: String,
    recovery: String,
    net_sig: String,
    ts: u64,
    by: String,
}

impl Stored {
    pub fn new(
        seed: MasterSeed,
        recovery: [u8; 32],
        net_sig: [u8; 64],
        network: &str,
        ts: u64,
        by: &str,
    ) -> Self {
        Self {
            key: MasterKey::bound(&seed, &recovery),
            seed,
            recovery,
            net_sig,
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
            key: MasterKey::bound(&MasterSeed::from_hex(&f.seed)?, &unhex32(&f.recovery)?),
            seed: MasterSeed::from_hex(&f.seed)?,
            recovery: unhex32(&f.recovery)?,
            net_sig: unhex(&f.net_sig)?,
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
                seed: self.seed.to_hex(),
                recovery: hex(&self.recovery),
                net_sig: hex(&self.net_sig),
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

fn unhex32(s: &str) -> Result<[u8; 32], RecoveryError> {
    unhex(s)
}

fn unhex<const N: usize>(s: &str) -> Result<[u8; N], RecoveryError> {
    if s.len() != 2 * N || !s.is_ascii() {
        return Err(RecoveryError::BadKey);
    }
    let mut b = [0u8; N];
    for (i, out) in b.iter_mut().enumerate() {
        *out = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| RecoveryError::BadKey)?;
    }
    Ok(b)
}

impl Zeroize for File {
    fn zeroize(&mut self) {
        self.seed.zeroize();
    }
}
