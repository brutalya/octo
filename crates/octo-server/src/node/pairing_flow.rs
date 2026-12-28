//! Pairing: the `Node` API (invite, join, decide) and the host and joiner flows.
use super::*;

impl Node {
    // ------------------------------------------------------------ pairing

    fn release(&self, gen_: u64) {
        self.sh.finish_pair(gen_);
    }

    pub(super) fn relay_url(&self) -> Result<String, NodeError> {
        self.sh.net().relay_url.ok_or(NodeError::NoRelay)
    }

    /// Starts an invite, or returns the running one (Settings may be reopened meanwhile).
    pub async fn invite(&self) -> Result<PairingInvite, NodeError> {
        if let Some(i) = self.running_invite() {
            return Ok(i);
        }
        if self.sh.membership().is_guest() {
            return Err(NodeError::Guest);
        }
        let url = self.relay_url()?;
        let gen_ = self.sh.reserve(Pair::Starting)?;
        let mut host = match PairHost::start(&url, &self.sh.key, &self.sh.name(), PAIR_TTL).await {
            Ok(h) => h,
            Err(e) => {
                self.release(gen_);
                return Err(e.into());
            }
        };
        let code = host.code().to_string();
        let sh = self.sh.clone();
        // Inviting is set before the task can run: a task that ends at once returns to Idle and
        // nothing afterwards may overwrite that.
        let invite = PairingInvite {
            code,
            expires_at: now_secs() + PAIR_TTL.as_secs(),
        };
        {
            let mut p = self.sh.pair();
            if p.gen_ == gen_ {
                p.st = Pair::Inviting;
                p.invite = Some(invite.clone());
            }
        }
        let task = tokio::spawn(async move {
            host_flow(&sh, gen_, &mut host).await;
            sh.finish_pair(gen_);
        });
        self.sh.store_abort(gen_, &task);
        Ok(invite)
    }

    /// The invite whose code is still waiting to be used.
    fn running_invite(&self) -> Option<PairingInvite> {
        let p = self.sh.pair();
        match p.st {
            Pair::Inviting => p.invite.clone(),
            _ => None,
        }
    }

    pub fn pairing_state(&self) -> PairingState {
        let p = self.sh.pair();
        let stage = match p.st {
            Pair::Idle => PairingStage::Idle,
            Pair::Starting | Pair::Inviting => PairingStage::Inviting,
            Pair::Joining => PairingStage::Joining,
            Pair::Pending { .. } => PairingStage::Confirm,
            Pair::Finishing => PairingStage::Finishing,
        };
        PairingState {
            stage,
            invite: p.invite.clone(),
            error: p.error.clone(),
        }
    }

    /// Ends the running invite or join (its code stops working). Idle: nothing to do.
    pub fn cancel_pairing(&self) {
        self.sh.cancel_pairing();
    }

    pub fn join(&self, code: &str, name: &str) -> Result<(), NodeError> {
        let code = PairingCode::parse(code).map_err(|_| NodeError::BadCode)?;
        join_with(&self.sh, code, name)
    }

    pub fn pending(&self) -> Option<PairingPending> {
        match &self.sh.pair().st {
            Pair::Pending {
                sas,
                peer_name,
                peer_id,
                ..
            } => Some(PairingPending {
                sas: sas.clone(),
                peer_name: self.distinct_peer_name(peer_name, peer_id),
            }),
            _ => None,
        }
    }

    /// The number of the running pairing and the device it is with.
    pub(crate) fn pending_with(&self) -> Option<(String, String)> {
        match &self.sh.pair().st {
            Pair::Pending { sas, peer_id, .. } => Some((sas.clone(), peer_id.to_string())),
            _ => None,
        }
    }

    /// The other device's name on the numbers card, with its short id when this device or a
    /// member (other than itself) has the same name.
    fn distinct_peer_name(&self, name: &str, id: &NodeId) -> String {
        let m = self.sh.membership();
        let others = m
            .members()
            .iter()
            .filter(|x| x.node_id != *id)
            .map(|x| x.name.clone())
            .chain([self.sh.name()]);
        let mut all: Vec<(String, String)> = vec![(id.to_string(), name.to_owned())];
        all.extend(others.map(|n| (String::new(), n)));
        distinct_names(&mut all);
        all.swap_remove(0).1
    }

    /// `trust_private` is the host user's choice for the new device (ignored on the joiner);
    /// `allow_agents` is each side's choice for the other device.
    pub fn decide(
        &self,
        accept: bool,
        trust_private: bool,
        allow_agents: bool,
    ) -> Result<(), NodeError> {
        self.decide_in(&mut self.sh.pair(), accept, trust_private, allow_agents)
    }

    /// Accepts device `peer` with `number`, as compared; another one pending by now is not. It
    /// may not run agents here.
    pub(crate) fn agree(
        &self,
        number: &str,
        peer: &str,
        trust_private: bool,
    ) -> Result<(), NodeError> {
        let mut p = self.sh.pair();
        match &p.st {
            Pair::Pending { sas, peer_id, .. } if sas == number && peer_id.to_string() == peer => {
                self.decide_in(&mut p, true, trust_private, false)
            }
            _ => Err(NodeError::NoPending),
        }
    }

    fn decide_in(
        &self,
        p: &mut PairSlot,
        accept: bool,
        trust_private: bool,
        allow_agents: bool,
    ) -> Result<(), NodeError> {
        let Pair::Pending { decide, .. } = &mut p.st else {
            return Err(NodeError::NoPending);
        };
        let tx = decide.take().ok_or(NodeError::NoPending)?;
        p.st = Pair::Finishing;
        let trust = if trust_private {
            Trust::Full
        } else {
            Trust::Public
        };
        tx.send((accept, trust, allow_agents))
            .map_err(|_| NodeError::NoPending)
    }
}

impl Shared {
    fn reserve(&self, st: Pair) -> Result<u64, NodeError> {
        let mut p = self.pair();
        if !matches!(p.st, Pair::Idle) {
            return Err(NodeError::Busy);
        }
        p.gen_ += 1;
        p.st = st;
        p.error = None;
        Ok(p.gen_)
    }

    /// Remembers how to cancel the pairing task, unless it already finished.
    fn store_abort(&self, gen_: u64, task: &JoinHandle<()>) {
        let mut p = self.pair();
        if p.gen_ == gen_ && !matches!(p.st, Pair::Idle) {
            p.abort = Some(task.abort_handle());
        }
    }
}

/// Joins the network of `code`, introducing this device as `name` (blank: its own name).
pub(super) fn join_with(sh: &Arc<Shared>, code: PairingCode, name: &str) -> Result<(), NodeError> {
    // Adopting another network only works while this one has no members; refuse up front
    // instead of letting the host add a device that then never joins.
    if !sh.membership().members().is_empty() {
        return Err(NodeError::InNetwork);
    }
    let name: String = name.trim().chars().take(64).collect();
    let name = if name.is_empty() { sh.name() } else { name };
    let gen_ = sh.reserve(Pair::Joining)?;
    let task_sh = sh.clone();
    let task = tokio::spawn(async move {
        join_flow(&task_sh, gen_, code, name).await;
        task_sh.finish_pair(gen_);
    });
    sh.store_abort(gen_, &task);
    Ok(())
}

// ---------------------------------------------------------------- pairing flows

fn set_pending(
    sh: &Shared,
    gen_: u64,
    sas: &str,
    peer_name: &str,
    peer_id: NodeId,
    waker: LinkWaker,
) -> oneshot::Receiver<Decision> {
    let (tx, rx) = oneshot::channel();
    let mut p = sh.pair();
    if p.gen_ == gen_ {
        p.st = Pair::Pending {
            sas: sas.to_owned(),
            peer_name: peer_name.to_owned(),
            peer_id,
            decide: Some(tx),
        };
        p.waker = Some(waker);
    }
    rx
}

async fn host_flow(sh: &Arc<Shared>, gen_: u64, host: &mut PairHost) {
    let mut pending = match host.wait_peer().await {
        Ok(p) => p,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    pending.set_network_name(sh.hub.settings().network_name);
    pending.set_grace(sh.opts.pair_grace);
    let mut rx = set_pending(
        sh,
        gen_,
        pending.sas(),
        pending.peer_name(),
        pending.peer_node_id(),
        pending.waker(),
    );
    // While the user decides, the joiner may reject or vanish: that ends the card at once.
    let decision = tokio::select! {
        d = &mut rx => d.ok(),
        e = pending.watch() => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    let Some((true, trust, agents)) = decision else {
        pending.reject().await;
        return;
    };
    // The exchange waits on the network, so it runs on a detached copy; the result is merged
    // into the live membership under its lock (trust changes made meanwhile are not lost).
    // `accept` returns only once the joiner acknowledged that it saved the network.
    let scratch = sh.membership().detached();
    let mut member = match pending.accept(trust, &scratch).await {
        Ok(m) => m,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    member.agents = agents;
    let (before, change) = {
        let mut g = sh.members.write().unwrap_or_else(|e| e.into_inner());
        let before: Vec<NodeId> = g
            .members()
            .iter()
            .map(|x| x.node_id)
            .filter(|id| *id != member.node_id)
            .collect();
        if let Err(e) = g.put(member.clone()) {
            eprintln!("octo: pairing: saving the new member failed: {e}");
            drop(g);
            return sh.fail_pair(gen_, "Could not save the new device".into());
        }
        // The decision that added it: a device removed earlier comes back on every member.
        let change = g
            .record_local(
                sh.key.node_id(),
                &member.node_id,
                member.trust().into(),
                now_ms(),
            )
            .unwrap_or_else(|e| {
                eprintln!("octo: pairing: recording the new member failed: {e}");
                None
            });
        (before, change)
    };
    let _ = sh.cmd.send(Cmd::Reconfigure).await;
    let Ok(msg) = pairing::announcement_with(&member, change.as_ref()) else {
        return;
    };
    for id in before {
        let _ = sh.cmd.send(Cmd::Control(id, msg.clone())).await;
    }
}

async fn join_flow(sh: &Arc<Shared>, gen_: u64, code: PairingCode, name: String) {
    let mut jp = match pairing::join(&code, &sh.key, &name, PAIR_TTL).await {
        Ok(p) => p,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    jp.set_grace(sh.opts.pair_grace);
    let mut rx = set_pending(
        sh,
        gen_,
        jp.sas(),
        jp.host_name(),
        code.token.host,
        jp.waker(),
    );
    let decision = tokio::select! {
        d = &mut rx => d.ok(),
        e = jp.watch() => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    let Some((true, _, agents)) = decision else {
        jp.reject().await;
        return;
    };
    let mut scratch = sh.membership().detached();
    let welcomed = match jp.accept(&mut scratch).await {
        Ok(w) => w,
        Err(e) => return sh.fail_pair(gen_, pairing::describe(&e)),
    };
    let network_name = welcomed.network_name().map(str::to_owned);
    let adopted = {
        let mut g = sh.members.write().unwrap_or_else(|e| e.into_inner());
        match g.adopt_from(&scratch) {
            Ok(true) => {
                if let Err(e) = g.set_agents(&code.token.host, agents) {
                    eprintln!("octo: pairing: saving the agents permission failed: {e}");
                }
                Ok(())
            }
            Ok(false) => Err(pairing::IN_NETWORK.to_owned()),
            Err(e) => {
                eprintln!("octo: pairing: saving the network failed: {e}");
                Err("Could not save the network".to_owned())
            }
        }
    };
    if let Err(msg) = adopted {
        welcomed.abort().await;
        return sh.fail_pair(gen_, msg);
    }
    // The host stores this device only on the ack; one that cannot go out leaves the host
    // without it, so undo the adoption instead of keeping a one-sided network.
    if let Err(e) = welcomed.ack().await {
        let mut g = sh.members.write().unwrap_or_else(|e| e.into_inner());
        if let Err(e) = g.reset() {
            eprintln!("octo: pairing: undoing the network failed: {e}");
        }
        drop(g);
        return sh.fail_pair(gen_, pairing::describe(&e));
    }
    // The network lives on the relay of the code (its URL carries the relay key): keep it, or
    // the new members stay unreachable until the relay is typed in. The host's name for the
    // network comes with it (none: the UI shows the relay host).
    let relay_changed = sh.net().relay_url.as_deref() != Some(code.relay_url.as_str());
    let patch = octo_core::settings::SettingsPatch {
        relay_url: relay_changed.then(|| code.relay_url.clone()),
        network_name: Some(network_name.unwrap_or_default()),
        ..Default::default()
    };
    if let Err(e) = sh.hub.update_settings(patch) {
        eprintln!("octo: pairing: saving the relay failed: {e}");
    }
    let _ = sh.cmd.send(Cmd::Reconfigure).await;
}
