//! Network v2 recovery: two signed records.
//!
//! - A member certificate: "this node key is a member of this network", signed with the
//!   certificate key (from the master key, so any full device can certify a new member). A
//!   device that only typed the phrase derives the master key and checks it, to tell a member
//!   from a stranger. A removed device that held the master key can still sign one until the
//!   phrase is replaced.
//! - An admission: "the device with this key and name holds the phrase, as of `ts`", signed
//!   with the recovery key, which only the words give (not the master key: a stolen or removed
//!   full device cannot admit itself). Any member that knows the network's public recovery key
//!   takes it: the device is full and manages.
//!
//! The signing halves live in `octo-core`; this crate only verifies.
use crate::access::PrivateAccess;
use crate::membership::{Member, valid_display_name};
use serde::{Deserialize, Serialize};

const CERT_DOMAIN: &[u8] = b"octo-member-cert-v1";
const ADMIT_DOMAIN: &[u8] = b"octo-recovery-admit-v1";
const NET_DOMAIN: &[u8] = b"octo-recovery-net-v1";

/// What the recovery key signs, when the phrase is made, to name the network it belongs to.
/// Only the words give it, so a device that held only the master key (a removed one) cannot
/// steer a recovering device into a network of its own.
pub fn net_message(network_id: &[u8; 32]) -> Vec<u8> {
    [NET_DOMAIN, network_id.as_slice()].concat()
}

/// Whether the recovery key `recovery` named `network_id` as its network.
pub fn verify_net(recovery: &[u8; 32], network_id: &[u8; 32], sig: &[u8; 64]) -> bool {
    verify(recovery, &net_message(network_id), sig)
}

/// What the certificate key signs to certify `pubkey` as a member of network `network_id`.
pub fn cert_message(network_id: &[u8; 32], pubkey: &[u8; 32]) -> Vec<u8> {
    let mut m = Vec::with_capacity(CERT_DOMAIN.len() + 64);
    m.extend_from_slice(CERT_DOMAIN);
    m.extend_from_slice(network_id);
    m.extend_from_slice(pubkey);
    m
}

/// Whether `sig` certifies `pubkey` as a member of `network_id` under certificate key `key`.
pub fn verify_cert(
    key: &[u8; 32],
    network_id: &[u8; 32],
    pubkey: &[u8; 32],
    sig: &[u8; 64],
) -> bool {
    verify(key, &cert_message(network_id, pubkey), sig)
}

/// A device let in by proving the recovery phrase: its key and name, when, and the recovery
/// key's signature over exactly these. Nothing else travels: a member that passes it on cannot
/// add anything.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Admission {
    #[serde(with = "hex32")]
    pub pubkey: [u8; 32],
    pub name: String,
    /// Unix milliseconds on the recovering device.
    pub ts: u64,
    #[serde(with = "hex64")]
    pub sig: [u8; 64],
}

impl Admission {
    /// What the recovery key signs to admit the device `pubkey` named `name` into
    /// `network_id` at `ts`.
    pub fn message(network_id: &[u8; 32], pubkey: &[u8; 32], name: &str, ts: u64) -> Vec<u8> {
        let name = name.as_bytes();
        let mut m = Vec::with_capacity(ADMIT_DOMAIN.len() + 76 + name.len());
        m.extend_from_slice(ADMIT_DOMAIN);
        m.extend_from_slice(network_id);
        m.extend_from_slice(pubkey);
        m.extend_from_slice(&ts.to_be_bytes());
        m.extend_from_slice(&(name.len() as u32).to_be_bytes());
        m.extend_from_slice(name);
        m
    }

    /// Whether the recovery key `recovery` signed this admission into `network_id`, with a
    /// valid display name.
    pub fn verify(&self, recovery: &[u8; 32], network_id: &[u8; 32]) -> bool {
        valid_display_name(&self.name)
            && verify(
                recovery,
                &Self::message(network_id, &self.pubkey, &self.name, self.ts),
                &self.sig,
            )
    }

    /// The device as a new member here: named as signed, dated by this device's clock, full
    /// and managing, no local permissions.
    pub fn member(&self) -> Member {
        let mut m = Member::new(self.pubkey, &self.name);
        m.private = PrivateAccess::Full;
        m.manages = true;
        m
    }
}

/// Strict ed25519 verification (no malleable signatures, no weak keys).
fn verify(public: &[u8; 32], msg: &[u8], sig: &[u8; 64]) -> bool {
    let Ok(k) = ed25519_dalek::VerifyingKey::from_bytes(public) else {
        return false;
    };
    !k.is_weak()
        && k.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(sig))
            .is_ok()
}

mod hex32 {
    use data_encoding::HEXLOWER;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&HEXLOWER.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let v = HEXLOWER
            .decode(String::deserialize(d)?.as_bytes())
            .map_err(serde::de::Error::custom)?;
        v.try_into()
            .map_err(|_| serde::de::Error::custom("expected 32 bytes"))
    }
}

pub(crate) mod hex64 {
    use data_encoding::HEXLOWER;
    use serde::{Deserialize, Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &[u8; 64], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&HEXLOWER.encode(v))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 64], D::Error> {
        let s = String::deserialize(d)?;
        let v = HEXLOWER
            .decode(s.as_bytes())
            .map_err(serde::de::Error::custom)?;
        v.try_into()
            .map_err(|_| serde::de::Error::custom("expected 64 bytes"))
    }
}
