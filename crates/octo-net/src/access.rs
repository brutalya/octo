//! Who may do what on this device: one decision, [`authorize`], for every way in (tunnel
//! requests, share control and pulls, sync, transfers, membership decisions).

use crate::membership::Trust;
use serde::{Deserialize, Serialize};

/// A device's access to the Private space, set network-wide by a full device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivateAccess {
    /// No Private data at all.
    #[default]
    None,
    /// Holds sealed copies of Private without the keys to read them.
    Stores,
    /// Reads and changes Private.
    Full,
}

/// The properties of the device making a request, as this device knows them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
    pub private: PrivateAccess,
    /// Manages other devices; a managed device requests nothing from the others.
    pub manages: bool,
    /// Allowed by this device to run agents here.
    pub agents: bool,
}

/// What a request does on this device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    ReadPublic,
    ChangePublic,
    /// Runs or steers a local agent (CLI provider, approvals, import, working directory).
    RunAgent,
    ReadPrivate,
    ChangePrivate,
    /// Changes another device's access or management, or removes it from the network.
    Manage,
    /// Uses the SSH hosts of this device: a shell on the servers it reaches, with its keys.
    RemoteShell,
}

impl Caller {
    /// This device itself (its own UI): everything.
    pub const LOCAL: Caller = Caller {
        private: PrivateAccess::Full,
        manages: true,
        agents: true,
    };

    /// A member with today's network-wide `trust` and the local `agents` permission. Every
    /// member manages until the property exists.
    pub fn from_trust(trust: Trust, agents: bool) -> Caller {
        let private = match trust {
            Trust::Full => PrivateAccess::Full,
            Trust::Public => PrivateAccess::None,
        };
        Caller {
            private,
            manages: true,
            agents,
        }
    }
}

/// The single decision: may `caller` do `action` here?
pub fn authorize(caller: Caller, action: Action) -> bool {
    if !caller.manages {
        return false;
    }
    match action {
        Action::ReadPublic | Action::ChangePublic => true,
        Action::RunAgent => caller.agents,
        Action::ReadPrivate | Action::ChangePrivate | Action::Manage | Action::RemoteShell => {
            caller.private == PrivateAccess::Full
        }
    }
}
