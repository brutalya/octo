//! API types of the node / pairing endpoints (the logic lives in `octo-server`).
use crate::files::FileKind;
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

/// A member's network-wide access to Private, with storage as a level of its own: `stores` is
/// a device that stores sealed copies and has no access (`NodeInfo::stores` tells storage
/// next to any access).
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
    /// Whether the device stores sealed copies of Private, apart from its access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stores: Option<bool>,
}

/// Where the upload of one device to a storage device stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum UploadState {
    /// The storage device has everything.
    UpToDate,
    Uploading,
    /// It stands still; `StorageOwner::reason` says why, if known.
    Waiting,
}

/// Why an upload waits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum WaitReason {
    /// The storage device cannot be reached.
    Offline,
    /// Its disk is full.
    NoSpace,
    /// It has not heard yet that it stores, or that this device has access.
    NotReady,
    /// Its version cannot store next to full access.
    OldVersion,
    /// The network has no recovery phrase yet.
    NoPhrase,
    /// Something else went wrong; tried again.
    Error,
}

/// One device whose Private a storage device keeps.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct StorageOwner {
    pub node_id: String,
    /// `null` for a device that is not in the network (any more).
    pub name: Option<String>,
    pub is_self: bool,
    pub state: UploadState,
    /// Known only for the upload of the device that is asked.
    pub reason: Option<WaitReason>,
    #[ts(type = "number")]
    pub bytes_done: u64,
    #[ts(type = "number")]
    pub bytes_total: u64,
    /// When the storage device last had everything (Unix ms).
    #[ts(type = "number | null")]
    pub up_to_date_at: Option<u64>,
}

/// The Private storage of a device.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct StorageView {
    /// Turned on, as this device last heard.
    pub on: bool,
    /// The device answered: without it `used` and `free` are unknown and `owners` is only
    /// what this device knows of its own upload.
    pub reachable: bool,
    /// It answered, but runs an older Octo, which deletes what it stores when storage is turned
    /// off.
    pub old_version: bool,
    /// Bytes the stored files take there, and bytes free on that disk.
    #[ts(type = "number | null")]
    pub used: Option<u64>,
    #[ts(type = "number | null")]
    pub free: Option<u64>,
    pub owners: Vec<StorageOwner>,
}

/// A line of the Public list.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PublicEntry {
    pub path: String,
    pub kind: FileKind,
    #[ts(type = "number")]
    pub size: u64,
    /// Unix milliseconds.
    #[ts(type = "number")]
    pub modified: i64,
    /// Names the version shown; none for a folder and for a file this device still reads.
    pub version: Option<String>,
    pub here: bool,
    /// Ids of the devices that have the content.
    pub on: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PublicList {
    /// False while the folder of this device is away (an unplugged drive).
    pub available: bool,
    pub entries: Vec<PublicEntry>,
    /// Ids of the members with an older Octo, whose files come from their own list.
    pub older: Vec<String>,
}

/// Something deleted everywhere that can be restored; a folder is one row.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DeletedFile {
    pub path: String,
    pub kind: FileKind,
    pub files: u32,
    #[ts(type = "number")]
    pub size: u64,
    /// Unix milliseconds.
    #[ts(type = "number")]
    pub deleted_at: u64,
    /// Name of the device it was deleted on.
    pub device: String,
    /// Milliseconds until it is gone.
    #[ts(type = "number")]
    pub left: u64,
    /// The content is on a device that is on.
    pub available: bool,
    /// Else: names of the devices that have it.
    pub only_on: Vec<String>,
    pub versions: Vec<String>,
}

/// A version of a file, the current one first.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct FileVersion {
    pub version: String,
    #[ts(type = "number")]
    pub size: u64,
    /// Unix milliseconds.
    #[ts(type = "number")]
    pub made_at: u64,
    /// Name of the device it was made on.
    pub device: String,
    /// Milliseconds until it is gone; none for the current one.
    #[ts(type = "number | null")]
    pub left: Option<u64>,
    pub available: bool,
    pub only_on: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct RemovedCopies {
    /// Copies that stay, as no other device that is on has them.
    pub kept: u32,
}

/// The Public storage of a device.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct PublicStorageView {
    pub on: bool,
    /// It runs an older Octo, which cannot store Public.
    pub old_version: bool,
    /// Bytes free on its disk; unknown while it cannot be reached.
    #[ts(type = "number | null")]
    pub free: Option<u64>,
    /// Bytes it has, and bytes of everything a storage device keeps.
    #[ts(type = "number")]
    pub done: u64,
    #[ts(type = "number")]
    pub total: u64,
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
