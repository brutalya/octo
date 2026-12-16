//! The master key of Private on the network (network v2): made from the recovery phrase on a
//! full device, held only by devices with full access to Private, sent to them over IK
//! sessions (`master_key` control message), forgotten when a device leaves Private or the
//! network. A later key wins (`Stored::newer_than`).
use super::*;
use octo_core::recovery::{MasterKey, Phrase, RecoveryError, Stored};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Msg {
    t: String,
    key: String,
    ts: u64,
    by: String,
}

impl From<RecoveryError> for NodeError {
    fn from(e: RecoveryError) -> Self {
        eprintln!("octo: master key: {e}");
        NodeError::Internal
    }
}

fn network_of(g: &Membership) -> String {
    g.network_id().iter().map(|b| format!("{b:02x}")).collect()
}

impl Shared {
    /// The master key this device holds. A guest holds none: a key still on its disk (it was
    /// taken out of Private) is deleted here, and so is one for a network it left.
    pub(super) fn master(&self) -> Result<Option<Stored>, RecoveryError> {
        let _l = self.master_lock.lock().unwrap_or_else(|e| e.into_inner());
        let (guest, network) = {
            let g = self.members.read().unwrap_or_else(|e| e.into_inner());
            (g.is_guest(), network_of(&g))
        };
        if guest {
            Stored::forget(&self.master_path)?;
            return Ok(None);
        }
        Stored::load(&self.master_path, &network)
    }

    /// The `master_key` message for `peer`, if this device holds the key and `peer` is in
    /// Private here.
    pub(super) fn master_message(&self, peer: &NodeId) -> Option<Vec<u8>> {
        if !self.in_private(peer) {
            return None;
        }
        let s = self.master().ok()??;
        serde_json::to_vec(&Msg {
            t: "master_key".into(),
            key: s.key.to_hex(),
            ts: s.ts,
            by: s.by,
        })
        .ok()
    }

    /// A `master_key` message from `from`: taken only from a device that may manage, only
    /// while this device is in Private, and only if newer than the key it holds.
    pub(super) fn on_master_message(&self, from: &NodeId, bytes: &[u8]) {
        let Ok(m) = serde_json::from_slice::<Msg>(bytes) else {
            return;
        };
        let Ok(key) = MasterKey::from_hex(&m.key) else {
            return;
        };
        let _l = self.master_lock.lock().unwrap_or_else(|e| e.into_inner());
        let network = {
            let g = self.members.read().unwrap_or_else(|e| e.into_inner());
            if g.is_guest() || !g.may(from, Action::Manage) {
                return;
            }
            network_of(&g)
        };
        let incoming = Stored::new(key, &network, m.ts, &m.by);
        if incoming.from_the_future(now_ms()) {
            return eprintln!("octo: master key from {from} refused: dated ahead of this clock");
        }
        let held = match Stored::load(&self.master_path, &network) {
            Ok(h) => h,
            Err(e) => return eprintln!("octo: master key: {e}"),
        };
        if held.is_none_or(|h| incoming.newer_than(&h))
            && let Err(e) = incoming.save(&self.master_path)
        {
            eprintln!("octo: master key: {e}");
        }
    }
}

/// What the API shows of the held key: its public id and who made it when.
#[derive(Serialize)]
pub struct MasterView {
    pub id: String,
    pub by: String,
    pub ts: u64,
}

impl Node {
    pub fn master(&self) -> Result<Option<MasterView>, NodeError> {
        Ok(self.sh.master()?.map(|s| MasterView {
            id: s.key.id(),
            by: s.by,
            ts: s.ts,
        }))
    }

    /// Makes the recovery phrase and master key of the network on this full device and sends
    /// the key to every device in Private. Returns the words (shown once, stored nowhere) and
    /// the key's id. A network that has a key keeps it.
    pub async fn new_phrase(&self) -> Result<(Vec<&'static str>, String), NodeError> {
        if self
            .sh
            .members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_guest()
        {
            return Err(NodeError::GuestDecides);
        }
        let phrase = Phrase::generate()?;
        let id = {
            let _l = self
                .sh
                .master_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let network = {
                let g = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
                if g.is_guest() {
                    return Err(NodeError::GuestDecides);
                }
                network_of(&g)
            };
            if Stored::load(&self.sh.master_path, &network)?.is_some() {
                return Err(NodeError::HasPhrase);
            }
            let s = Stored::new(
                phrase.master_key(),
                &network,
                now_ms(),
                &self.node_id().to_string(),
            );
            s.save(&self.sh.master_path)?;
            s.key.id()
        };
        let to: Vec<NodeId> = self.sh.membership().private_members().copied().collect();
        for p in to {
            self.send_master(p).await;
        }
        Ok((phrase.words(), id))
    }

    /// Sends the master key to `peer` if it is in Private; while it is offline, the next
    /// session open does.
    pub(super) async fn send_master(&self, peer: NodeId) {
        let _ = self.sh.cmd.send(Cmd::Master(peer)).await;
    }
}
