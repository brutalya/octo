//! API types of the node / pairing endpoints (the logic lives in `octo-server`).
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Network-wide trust of a member: `full` devices are in Private ("Mine": private folders can be
/// shared with them), `public` ones are guests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum TrustLevel {
    Full,
    Public,
}

/// A member's network-wide access to Private: `stores` devices hold sealed copies without
/// the keys to read them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PrivateLevel {
    None,
    Stores,
    Full,
}

/// The first characters of a node id: enough to tell two devices with one name apart.
pub fn short_id(node_id: &str) -> &str {
    node_id.get(..4).unwrap_or(node_id)
}

/// `(node_id, name)` entries whose names are the same (ignoring case and outer spaces) get
/// the short id after the name: `octo (ab12)`.
pub fn distinct_names(entries: &mut [(String, String)]) {
    let key = |n: &str| n.trim().to_lowercase();
    let keys: Vec<String> = entries.iter().map(|(_, n)| key(n)).collect();
    for (i, (id, name)) in entries.iter_mut().enumerate() {
        if keys
            .iter()
            .enumerate()
            .any(|(j, k)| j != i && *k == keys[i])
        {
            *name = format!("{name} ({})", short_id(id));
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct NodeInfo {
    pub node_id: String,
    /// Display name; followed by the short id when another listed device has the same name.
    pub name: String,
    pub is_self: bool,
    pub online: bool,
    /// Network-wide trust of the member (as this node last heard it); `null` for the node itself.
    pub trust: Option<TrustLevel>,
    /// Whether this node lets the member run CLI agents here; `null` for the node itself.
    pub agents: Option<bool>,
    /// Network-wide Private access of the member; absent for the node itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub private: Option<PrivateLevel>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairingInvite {
    pub code: String,
    /// Unix seconds.
    #[ts(type = "number")]
    pub expires_at: u64,
}

/// Where this node's pairing stands; lets Settings show a running invite again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum PairingStage {
    Idle,
    /// A code is out (or being created) and nobody has used it yet.
    Inviting,
    /// Connecting with a code from another device.
    Joining,
    /// Both sides see the numbers; waiting for Confirm / Numbers differ.
    Confirm,
    /// Decision taken; the exchange is being completed.
    Finishing,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairingState {
    pub stage: PairingStage,
    /// The code this node handed out, while it is inviting or confirming that pairing.
    pub invite: Option<PairingInvite>,
    /// Why the last pairing failed (short, for the user); kept until the next invite, join
    /// or cancel. None after a success or a local reject.
    pub error: Option<String>,
}

/// This node's link to its relay. `active`: a link is kept open (only when there are members).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RelayStatus {
    pub configured: bool,
    pub active: bool,
    pub online: bool,
    pub error: Option<String>,
}

/// This device's network as Settings shows it. A device is in a network once it has a relay
/// (it created one, or joined with a code) or members.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct NetworkView {
    pub joined: bool,
    /// This device's label for the network: the saved name, else the relay host.
    pub name: Option<String>,
    pub relay_host: Option<String>,
    /// Devices in the network, this one included.
    pub devices: u32,
    /// Name of the device that removed this one from its last network (until dismissed or a
    /// new network is created or joined).
    pub removed_by: Option<String>,
    /// This device is a guest (`public`) in the network, as a full member told it: it cannot
    /// add devices.
    pub guest: bool,
}

/// What the caller may do on this node: run CLI agents (the node's switch for the caller) and
/// use the private space (full trust). Asked through the tunnel; locally both are true.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct AccessView {
    pub agents: bool,
    pub private_files: bool,
}

/// Result of a one-off connection attempt to a relay.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RelayCheck {
    pub ok: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PairingPending {
    pub sas: String,
    /// The other device's name; followed by its short id when this device or a member has
    /// the same name.
    pub peer_name: String,
}
