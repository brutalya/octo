//! The master key of Private on the network (network v2): made from the recovery phrase on a
//! full device, held only by devices with full access to Private, sent to them over IK
//! sessions (`master_key` control message), forgotten when a device leaves Private or the
//! network. A later key wins (`Stored::newer_than`).
//!
//! The public half of the recovery key (from the phrase itself, not from the master key; it
//! travels with the master key) goes to every member (`recovery_key`
//! control message), guests and stores devices too: any of them can check a device that
//! proves the phrase. It follows the master key's decision (`ts`, `by`). Both carry the
//! recovery key's `net_sig` naming this network; a key without a valid one is not taken.
use super::*;
use octo_core::recovery::{MasterSeed, Phrase, RecoveryError, Stored};
use octo_net::admission::{net_message, verify_net};
use octo_net::membership::Recovery;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Msg {
    t: String,
    /// The master seed: the receiver derives the master key from it and `recovery`, so the
    /// two always belong together.
    seed: String,
    /// Public recovery key of the phrase the master key came from.
    recovery: String,
    /// The recovery key's signature naming this network.
    net_sig: String,
    ts: u64,
    by: String,
}

impl From<RecoveryError> for NodeError {
    fn from(e: RecoveryError) -> Self {
        eprintln!("octo: master key: {e}");
        NodeError::Internal
    }
}

#[derive(Serialize, Deserialize)]
struct RecoveryMsg {
    t: String,
    key: String,
    net_sig: String,
    ts: u64,
    by: NodeId,
}

pub(super) fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{b:02x}")).collect()
}

pub(super) fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != 2 * N || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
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
            seed: s.seed.to_hex(),
            recovery: hex(&s.recovery),
            net_sig: hex(&s.net_sig),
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
        let (Ok(seed), Some(recovery), Some(net_sig)) = (
            MasterSeed::from_hex(&m.seed),
            unhex(&m.recovery),
            unhex(&m.net_sig),
        ) else {
            return;
        };
        // One spelling of the maker, so the master key and its recovery key order alike.
        let Ok(by) = NodeId::parse(&m.by) else {
            return;
        };
        let _l = self.master_lock.lock().unwrap_or_else(|e| e.into_inner());
        let network = {
            let g = self.members.read().unwrap_or_else(|e| e.into_inner());
            // A key that does not name this network is not its key (nor would its recovery
            // key be taken from it).
            if g.is_guest()
                || !g.may(from, Action::Manage)
                || !verify_net(&recovery, &g.network_id(), &net_sig)
            {
                return;
            }
            network_of(&g)
        };
        let incoming = Stored::new(seed, recovery, net_sig, &network, m.ts, &by.to_string());
        if incoming.from_the_future(now_ms()) {
            return eprintln!("octo: master key from {from} refused: dated ahead of this clock");
        }
        let held = match Stored::load(&self.master_path, &network) {
            Ok(h) => h,
            Err(e) => return eprintln!("octo: master key: {e}"),
        };
        if !held.is_none_or(|h| incoming.newer_than(&h)) {
            return;
        }
        if let Err(e) = incoming.save(&self.master_path) {
            return eprintln!("octo: master key: {e}");
        }
        drop(_l);
        if self.sync_recovery() {
            self.announce_recovery();
        }
        self.stores.wake.notify_one();
    }

    /// Records the recovery key of the master key this device holds: that key decides, over
    /// whatever a member sent. Under the master key lock and the membership lock together, so
    /// a network left meanwhile never gets the old network's key. Returns whether it changed.
    pub(super) fn sync_recovery(&self) -> bool {
        let _l = self.master_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = self.members.write().unwrap_or_else(|e| e.into_inner());
        if g.is_guest() {
            return false;
        }
        let held = match Stored::load(&self.master_path, &network_of(&g)) {
            Ok(Some(s)) => s,
            Ok(None) => return false,
            Err(e) => {
                eprintln!("octo: master key: {e}");
                return false;
            }
        };
        let Ok(by) = NodeId::parse(&held.by) else {
            return false;
        };
        let r = Recovery {
            key: held.recovery,
            net_sig: held.net_sig,
            ts: held.ts,
            by,
        };
        g.apply_recovery(None, r).unwrap_or_else(|e| {
            eprintln!("octo: recovery key: {e}");
            false
        })
    }

    /// Sends the recovery key to every member (offline ones get it on the next session open).
    pub(super) fn announce_recovery(&self) {
        let to: Vec<NodeId> = self
            .membership()
            .members()
            .iter()
            .map(|m| m.node_id)
            .collect();
        for p in to {
            let _ = self.cmd.try_send(Cmd::Recovery(p));
        }
    }

    /// The `recovery_key` message, if this device knows the key and is not a guest (a guest
    /// decides nothing, so nobody takes the key from it).
    pub(super) fn recovery_message(&self) -> Option<Vec<u8>> {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        if g.is_guest() {
            return None;
        }
        let r = g.recovery()?;
        serde_json::to_vec(&RecoveryMsg {
            t: "recovery_key".into(),
            key: hex(&r.key),
            net_sig: hex(&r.net_sig),
            ts: r.ts,
            by: r.by,
        })
        .ok()
    }

    /// A `recovery_key` message from `from`: taken from a member that may manage, on every
    /// device that holds no master key (its own key decides there), when not dated ahead of
    /// this clock and later than the key on record.
    pub(super) fn on_recovery_message(&self, from: &NodeId, bytes: &[u8]) {
        let Ok(m) = serde_json::from_slice::<RecoveryMsg>(bytes) else {
            return;
        };
        let (Some(key), Some(net_sig)) = (unhex(&m.key), unhex(&m.net_sig)) else {
            return;
        };
        if m.ts > now_ms().saturating_add(octo_net::membership::MAX_AHEAD_MS) {
            return eprintln!("octo: recovery key from {from} refused: dated ahead of this clock");
        }
        let r = Recovery {
            key,
            net_sig,
            ts: m.ts,
            by: m.by,
        };
        let _l = self.master_lock.lock().unwrap_or_else(|e| e.into_inner());
        let mut g = self.members.write().unwrap_or_else(|e| e.into_inner());
        if !g.is_guest() && !matches!(Stored::load(&self.master_path, &network_of(&g)), Ok(None)) {
            return;
        }
        if let Err(e) = g.apply_recovery(Some(from), r) {
            eprintln!("octo: recovery key: {e}");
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
    /// The network's public recovery key (hex), if this device knows it.
    pub fn recovery_key(&self) -> Option<String> {
        self.sh.membership().recovery().map(|r| hex(&r.key))
    }

    /// Who made the network's recovery phrase and when, as every member knows it; also on a
    /// device the master key has not reached.
    pub fn phrase_made(&self) -> Option<serde_json::Value> {
        self.sh
            .membership()
            .recovery()
            .map(|r| serde_json::json!({ "by": r.by.to_string(), "ts": r.ts }))
    }

    pub fn master(&self) -> Result<Option<MasterView>, NodeError> {
        Ok(self.sh.master()?.map(|s| MasterView {
            id: s.key.id(),
            by: s.by,
            ts: s.ts,
        }))
    }

    /// New words for the network's recovery phrase, to be written down. Nothing is saved:
    /// `save_phrase` takes them back (only the words shown last), so a lost answer or a second
    /// click never leaves a phrase nobody wrote down. Kept in memory until then.
    pub fn draft_phrase(&self) -> Result<Vec<&'static str>, NodeError> {
        self.not_guest()?;
        let phrase = Phrase::generate()?;
        let words = phrase.words();
        *self.sh.draft.lock().unwrap_or_else(|e| e.into_inner()) = Some(phrase);
        Ok(words)
    }

    /// Makes the recovery phrase and master key of the network from the words `draft_phrase`
    /// showed last, on this full device, and sends the key to every device in Private; returns
    /// the key's id. A network that has a key keeps it, unless `replace`: then the new master
    /// key is dated after the one held, so every member takes it over the old one, and with it
    /// a new recovery key; the old words open nothing made from then on (a removed device that
    /// held the old key cannot recover with it) and Private is sealed again under the new key for storage devices.
    /// Words whose key is already held answer its id again (an answer that was lost).
    pub async fn save_phrase(&self, words: &str, replace: bool) -> Result<String, NodeError> {
        self.not_guest()?;
        let phrase = Phrase::parse(words).map_err(|_| NodeError::BadPhrase)?;
        let shown = self
            .sh
            .draft
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|d| d.words() == phrase.words());
        let id = self.make_phrase(phrase, replace, shown).await?;
        let mut d = self.sh.draft.lock().unwrap_or_else(|e| e.into_inner());
        if d.as_ref().is_some_and(|d| d.master_key().id() == id) {
            *d = None;
        }
        Ok(id)
    }

    fn not_guest(&self) -> Result<(), NodeError> {
        if self
            .sh
            .members
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_guest()
        {
            return Err(NodeError::GuestDecides);
        }
        Ok(())
    }

    async fn make_phrase(
        &self,
        phrase: Phrase,
        replace: bool,
        shown: bool,
    ) -> Result<String, NodeError> {
        let id = {
            let _l = self
                .sh
                .master_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let (network, net_sig, on_record) = {
                let g = self.sh.members.read().unwrap_or_else(|e| e.into_inner());
                if g.is_guest() {
                    return Err(NodeError::GuestDecides);
                }
                let sig = phrase.recovery().sign(&net_message(&g.network_id()));
                (network_of(&g), sig, g.recovery().is_some())
            };
            // Dated after the key held (a clock behind its maker's, or two in the same
            // millisecond), or the other members would keep the old one.
            let held = Stored::load(&self.sh.master_path, &network)?;
            // The key of these words is the one held: an answer that was lost.
            if let Some(h) = held
                .as_ref()
                .filter(|h| h.key.id() == phrase.master_key().id())
            {
                return Ok(h.key.id());
            }
            if !shown {
                return Err(NodeError::NotDrafted);
            }
            let ts = match (held, replace) {
                (Some(_), false) => return Err(NodeError::HasPhrase),
                // The network has a phrase whose key has not reached this device (yet): a new
                // one here would void the words written down, on every member.
                (None, false) if on_record => return Err(NodeError::HasPhrase),
                (None, true) => return Err(NodeError::NoPhrase),
                (Some(held), true) => now_ms().max(held.ts.saturating_add(1)),
                (None, false) => now_ms(),
            };
            let s = Stored::new(
                phrase.master_seed(),
                phrase.recovery().public(),
                net_sig,
                &network,
                ts,
                &self.node_id().to_string(),
            );
            s.save(&self.sh.master_path)?;
            s.key.id()
        };
        if self.sh.sync_recovery() {
            self.sh.announce_recovery();
        }
        // Storage devices get Private sealed under this key now, not a round later.
        self.sh.stores.wake.notify_one();
        // Devices in Private take the key, stores their certificate under it.
        let to: Vec<NodeId> = self
            .sh
            .membership()
            .members()
            .iter()
            .filter(|m| m.in_private() || m.stores)
            .map(|m| m.node_id)
            .collect();
        for p in to {
            self.send_master(p).await;
        }
        Ok(id)
    }

    /// Sends the master key to `peer` if it is in Private; while it is offline, the next
    /// session open does.
    pub(super) async fn send_master(&self, peer: NodeId) {
        let _ = self.sh.cmd.send(Cmd::Master(peer)).await;
    }
}
