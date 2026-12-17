//! Recovery over the relay on the server (network v2). Devices that hold the master key or store
//! Private answer for the phrase on its recovery address ([`Listener`]); full devices that hold
//! the master key certify themselves and give the stores their certificates (`member_cert`
//! control message); an admission taken here goes to every member (`admission`), since a
//! member does not take a device's raise of itself from the decision log; and a fresh device
//! gets back in with the words ([`Node::recover`]).
use super::master::{hex, unhex};
use super::*;
use octo_core::recovery::{Phrase, Stored};
use octo_net::access::PrivateAccess;
use octo_net::admission::{Admission, cert_message, net_message};
use octo_net::recovery::{Listener, recover_net_id, seek};
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering;

/// How often a listener checks whether what it answers with changed (a new phrase, a
/// certificate, a new relay, this device made public).
const LISTEN_CHECK: Duration = Duration::from_secs(1);

#[derive(Serialize, Deserialize)]
struct CertMsg {
    t: String,
    cert: String,
}

#[derive(Serialize, Deserialize)]
struct AdmissionMsg {
    t: String,
    admission: Admission,
}

/// What a listener answers with; when any of it changes, it starts over.
#[derive(Clone, PartialEq)]
struct ListenCfg {
    url: String,
    recovery: [u8; 32],
    net_sig: [u8; 64],
    cert: [u8; 64],
    name: String,
    network_name: Option<String>,
}

fn admission_message(a: &Admission) -> Option<Vec<u8>> {
    serde_json::to_vec(&AdmissionMsg {
        t: "admission".into(),
        admission: a.clone(),
    })
    .ok()
}

impl Shared {
    /// The certificate of `pubkey` in this network, if this device holds the master key.
    fn issue_cert(&self, pubkey: &[u8; 32]) -> Option<[u8; 64]> {
        let s = self.master().ok()??;
        let net = self.membership().network_id();
        Some(s.key.cert_signer().sign(&cert_message(&net, pubkey)))
    }

    /// The `member_cert` message for `peer`, if this device holds the master key and `peer`
    /// stores Private (a full device certifies itself with the master key it holds).
    pub(super) fn cert_message(&self, peer: &NodeId) -> Option<Vec<u8>> {
        let pubkey = {
            let g = self.members.read().unwrap_or_else(|e| e.into_inner());
            let m = g.get(peer)?;
            if m.private != PrivateAccess::Stores {
                return None;
            }
            m.pubkey
        };
        let cert = self.issue_cert(&pubkey)?;
        serde_json::to_vec(&CertMsg {
            t: "member_cert".into(),
            cert: hex(&cert),
        })
        .ok()
    }

    /// A `member_cert` message from `from`: this device's certificate, taken from a member
    /// that may manage.
    pub(super) fn on_cert_message(&self, from: &NodeId, bytes: &[u8]) {
        let Ok(m) = serde_json::from_slice::<CertMsg>(bytes) else {
            return;
        };
        let Some(cert) = unhex(&m.cert) else {
            return;
        };
        let mut g = self.members.write().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = g.set_cert(from, cert) {
            eprintln!("octo: member certificate: {e}");
        }
    }

    /// The admissions taken here that still decide their device, as `admission` messages.
    pub(super) fn admission_messages(&self) -> Vec<Vec<u8>> {
        let g = self.members.read().unwrap_or_else(|e| e.into_inner());
        g.admissions()
            .into_iter()
            .filter_map(admission_message)
            .collect()
    }

    /// An `admission` message from member `from`: taken like one heard on the recovery
    /// address (the phrase decides, not the member that passes it on), then passed on.
    pub(super) fn on_admission_message(&self, from: &NodeId, bytes: &[u8]) {
        let Ok(m) = serde_json::from_slice::<AdmissionMsg>(bytes) else {
            return;
        };
        let taken = {
            let mut g = self.members.write().unwrap_or_else(|e| e.into_inner());
            g.admit(&m.admission, now_ms()).unwrap_or_else(|e| {
                eprintln!("octo: admission: {e}");
                false
            })
        };
        if taken {
            self.admitted(&m.admission, Some(from));
        }
    }

    /// An admission was taken here: every other member hears it, and the master key and
    /// recovery key go to the device.
    fn admitted(&self, a: &Admission, heard_from: Option<&NodeId>) {
        let id = NodeId::from_pubkey(&a.pubkey);
        let Some(msg) = admission_message(a) else {
            return;
        };
        let to: Vec<NodeId> = self
            .membership()
            .members()
            .iter()
            .map(|m| m.node_id)
            .filter(|p| *p != id && Some(p) != heard_from)
            .collect();
        for p in to {
            let _ = self.cmd.try_send(Cmd::Control(p, msg.clone()));
        }
        let _ = self.cmd.try_send(Cmd::Master(id));
        let _ = self.cmd.try_send(Cmd::Recovery(id));
    }

    /// What this device answers for the phrase with, if it does: a member that is not public,
    /// on a relay, that knows the recovery key and has a certificate (its own from the master
    /// key it holds, or one a full device gave it).
    fn listen_cfg(&self) -> Option<ListenCfg> {
        let url = self.net().relay_url?;
        let (recovery, given) = {
            let g = self.members.read().unwrap_or_else(|e| e.into_inner());
            let public = g
                .own_state()
                .is_some_and(|c| c.state == MemberState::Public);
            if g.members().is_empty() || public {
                return None;
            }
            (g.recovery()?.clone(), g.cert().copied())
        };
        let cert = self.issue_cert(&self.key.public()).or(given)?;
        Some(ListenCfg {
            url,
            recovery: recovery.key,
            net_sig: recovery.net_sig,
            cert,
            name: self.name(),
            network_name: self.hub.settings().network_name.filter(|n| !n.is_empty()),
        })
    }
}

/// Answers for the network's recovery phrase while this device may ([`Shared::listen_cfg`]).
pub(super) async fn listen_loop(sh: Arc<Shared>) {
    loop {
        let Some(cfg) = sh.listen_cfg() else {
            sh.listens.store(false, Ordering::Relaxed);
            tokio::time::sleep(LISTEN_CHECK).await;
            continue;
        };
        let mut relay = RelayHandle::connect(RelayClientConfig {
            url: cfg.url.clone(),
            key: sh.key.clone(),
            network_id: recover_net_id(&cfg.recovery),
            backoff_base: Duration::from_millis(250),
            backoff_max: Duration::from_secs(10),
            listen: true,
        });
        let mut l = Listener::new(sh.key.clone(), cfg.cert, cfg.net_sig, &cfg.name);
        l.set_network_name(cfg.network_name.clone());
        let mut check = tokio::time::interval(LISTEN_CHECK);
        check.reset();
        loop {
            tokio::select! {
                ev = relay.recv() => {
                    let Some(ev) = ev else {
                        tokio::time::sleep(LISTEN_CHECK).await;
                        break;
                    };
                    sh.listens.store(relay.is_online(), Ordering::Relaxed);
                    let Event::Frame { from, payload } = ev else {
                        continue;
                    };
                    let heard = {
                        let mut g = sh.members.write().unwrap_or_else(|e| e.into_inner());
                        l.recv(&mut g, from, &payload, now_ms())
                    };
                    if let Some(a) = &heard.admitted {
                        sh.admitted(a, None);
                    }
                    if let Some(f) = heard.reply {
                        let _ = relay.send(from, f).await;
                    }
                }
                _ = check.tick() => {
                    sh.listens.store(relay.is_online(), Ordering::Relaxed);
                    if sh.listen_cfg().as_ref() != Some(&cfg) {
                        break;
                    }
                }
            }
        }
        sh.listens.store(false, Ordering::Relaxed);
    }
}

/// Clears the "recovering" flag when a recovery ends, however it ends.
struct Recovering<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for Recovering<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Node {
    /// Whether this device answers for the network's recovery phrase.
    pub fn listens(&self) -> bool {
        self.sh.listens.load(Ordering::Relaxed)
    }

    /// Gets this device, not in a network, back into the network of the recovery phrase
    /// `words` through a member listening on `relay_url`: it is let in as full and managing,
    /// holds the master key the words give, and keeps the relay.
    /// Returns the member it came in through (as a guest; it may still restore from it).
    pub async fn recover(
        &self,
        relay_url: &str,
        words: &str,
        name: &str,
    ) -> Result<NodeId, NodeError> {
        if !self.sh.membership().members().is_empty() {
            return Err(NodeError::InNetwork);
        }
        let url = relay_url.trim();
        if !(url.starts_with("ws://") || url.starts_with("wss://")) {
            return Err(NodeError::BadRelay);
        }
        let phrase = Phrase::parse(words).map_err(|_| NodeError::BadPhrase)?;
        let name: String = name.trim().chars().take(64).collect();
        // No name given: the device's own, or the suggestion the UI would prefill.
        let name = if name.is_empty() {
            let s = self.sh.hub.settings();
            s.node_name.unwrap_or(s.suggested_name)
        } else {
            name
        };
        if self.sh.recovering.swap(true, Ordering::Relaxed) {
            return Err(NodeError::RecoveryBusy);
        }
        let _flag = Recovering(&self.sh.recovering);
        let signer = phrase.recovery();
        let recovery = signer.public();
        let cert_key = phrase.master_key().cert_signer().public();
        let me = self.sh.key.public();
        let admission = |net: &[u8; 32]| {
            let ts = now_ms();
            Admission {
                pubkey: me,
                name: name.clone(),
                ts,
                sig: signer.sign(&Admission::message(net, &me, &name, ts)),
            }
        };
        let found = seek(
            url,
            &self.sh.key,
            &recovery,
            &cert_key,
            admission,
            self.sh.opts.recover_wait,
        )
        .await
        .map_err(|e| match e {
            NetError::Timeout => NodeError::NoAnswer,
            NetError::Pairing(_) => NodeError::Refused,
            e => NodeError::Net(e),
        })?;
        let net = found.network_id();
        let via = found.listener;
        let (made_ts, made_by) = found.phrase_made;
        // The relay first: a device in the network without it could reach nobody. The name
        // goes in too, or the next announcement would replace the one the admission carried.
        let patch = octo_core::settings::SettingsPatch {
            relay_url: Some(url.to_owned()),
            network_name: found.network_name.clone(),
            node_name: Some(name.clone()),
            ..Default::default()
        };
        self.sh.hub.update_settings(patch).map_err(|e| match e {
            octo_core::CoreError::Settings(octo_core::settings::SettingsError::BadRelayUrl) => {
                NodeError::BadRelay
            }
            e => NodeError::Net(NetError::Relay(e.to_string())),
        })?;
        {
            let _l = self
                .sh
                .master_lock
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            // The words give the master key, dated as the phrase in force was made: the key
            // members hold is the same one, and an older one (a member that missed a new
            // phrase) does not outrank it. Saved before the network is taken (under the lock,
            // so nothing reads it meanwhile), so the device is never in without it.
            let held = Stored::new(
                phrase.master_seed(),
                recovery,
                signer.sign(&net_message(&net)),
                &hex(&net),
                made_ts,
                &made_by.to_string(),
            );
            held.save(&self.sh.master_path)?;
            let mut g = self.sh.members.write().unwrap_or_else(|e| e.into_inner());
            let taken = if g.members().is_empty() {
                found.adopt(&mut g).map_err(NodeError::from)
            } else {
                Err(NodeError::InNetwork)
            };
            if let Err(e) = taken {
                drop(g);
                if let Err(f) = Stored::forget(&self.sh.master_path) {
                    eprintln!("octo: master key: {f}");
                }
                return Err(e);
            }
        }
        // Its recovery key before any member's word on it.
        self.sh.sync_recovery();
        let _ = self.sh.cmd.send(Cmd::Reconfigure).await;
        self.sh.vault_wake.notify_one();
        Ok(via)
    }
}
