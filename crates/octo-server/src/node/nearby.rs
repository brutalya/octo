//! Devices on the same local network (`octo_net::nearby`), only while the UI asks: a device in
//! no network can be found and takes the code it is offered, one in a network looks for those.
use super::pairing_flow::join_with;
use super::*;
use octo_core::nodes::{NearbyDevice, NearbyView};
use octo_net::nearby::{Announced, Looking};

/// How often the task looks whether the UI still asks and the offer is still wanted.
const CHECK_EVERY: Duration = Duration::from_millis(500);

pub(super) struct Nearby {
    role: Role,
    until: Instant,
    task: AbortHandle,
}

enum Role {
    /// Visible under this name; its task holds the announcement.
    Announcing(String),
    Looking(Arc<Looking>),
}

impl Drop for Nearby {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Shared {
    fn nearby(&self) -> std::sync::MutexGuard<'_, Option<Nearby>> {
        self.nearby.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends it when nobody asked in time. True: it ended.
    fn nearby_over(&self) -> bool {
        let mut slot = self.nearby();
        if slot.as_ref().is_some_and(|n| Instant::now() < n.until) {
            return false;
        }
        *slot = None;
        true
    }
}

impl Node {
    /// Looks for devices, or makes this one visible when it is in no network, for
    /// `nearby_keep` from now on.
    pub fn nearby(&self) -> Result<NearbyView, NodeError> {
        let net = self.network();
        if net.guest {
            return Err(NodeError::Guest);
        }
        let name = (!net.joined).then(|| self.sh.name());
        let mut slot = self.sh.nearby();
        let same = match (slot.as_ref().map(|n| &n.role), &name) {
            (Some(Role::Announcing(was)), Some(name)) => was == name,
            (Some(Role::Looking(_)), None) => true,
            _ => false,
        };
        if !same {
            // The old one ends first.
            *slot = None;
            *slot = Some(match &name {
                Some(name) => self.announce(name)?,
                None => self.look()?,
            });
        }
        let Some(n) = slot.as_mut() else {
            return Err(NodeError::Internal);
        };
        n.until = Instant::now() + self.sh.opts.nearby_keep;
        let devices = match &n.role {
            Role::Announcing(_) => Vec::new(),
            Role::Looking(l) => l
                .found()
                .into_iter()
                .map(|f| NearbyDevice {
                    id: f.id,
                    name: f.name,
                    version: f.version,
                })
                .collect(),
        };
        Ok(NearbyView {
            visible_as: name,
            devices,
        })
    }

    /// Invites (or takes the code that is out) and offers the code to device `id`.
    pub async fn add_nearby(&self, id: &str) -> Result<PairingInvite, NodeError> {
        let looking = match self.sh.nearby().as_ref().map(|n| &n.role) {
            Some(Role::Looking(l)) => l.clone(),
            _ => return Err(NodeError::UnknownNode),
        };
        if !looking.found().iter().any(|f| f.id == id) {
            return Err(NodeError::UnknownNode);
        }
        let invite = self.invite().await?;
        let code = PairingCode::parse(&invite.code).map_err(|_| NodeError::BadCode)?;
        if !looking.offer(id, &code)? {
            return Err(NodeError::UnknownNode);
        }
        Ok(invite)
    }

    fn look(&self) -> Result<Nearby, NodeError> {
        let looking = Arc::new(Looking::start(self.sh.opts.mdns_port)?);
        let (weak, l) = (Arc::downgrade(&self.sh), looking.clone());
        let task = self.sh.spawn(async move {
            loop {
                tokio::time::sleep(CHECK_EVERY).await;
                let Some(sh) = weak.upgrade() else { return };
                // A code that was used, cancelled or ran out is not offered any longer.
                if sh.pair().invite.is_none() {
                    l.withdraw();
                }
                if sh.nearby_over() {
                    return;
                }
            }
        });
        Ok(Nearby {
            role: Role::Looking(looking),
            until: Instant::now(),
            task,
        })
    }

    fn announce(&self, name: &str) -> Result<Nearby, NodeError> {
        let version = crate::version();
        let mut me = Announced::start(self.sh.opts.mdns_port, name, version)?;
        let weak = Arc::downgrade(&self.sh);
        let task = self.sh.spawn(async move {
            loop {
                let offer = tokio::time::timeout(CHECK_EVERY, me.offered()).await;
                let Some(sh) = weak.upgrade() else { return };
                if sh.nearby_over() {
                    return;
                }
                match offer {
                    // One pairing at a time: an offer during another one is dropped.
                    Ok(Some(code)) if sh.net().relay_url.is_none() => {
                        if let Err(e) = join_with(&sh, code, &sh.name()) {
                            eprintln!("octo: an offer from the local network: {e}");
                        }
                    }
                    Ok(None) => return,
                    Ok(Some(_)) | Err(_) => {}
                }
            }
        });
        Ok(Nearby {
            role: Role::Announcing(name.to_owned()),
            until: Instant::now(),
            task,
        })
    }
}
