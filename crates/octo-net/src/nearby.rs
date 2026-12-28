//! Devices on the same local network, found over mDNS. Only finding each other and handing over
//! a pairing code happens here; the pairing itself goes through the relay, and both users still
//! compare its numbers.
//!
//! A device that wants to be added announces `_octo._tcp`: its name, its Octo version and a
//! public key made for this announcement. A device of a network looks for those and answers with
//! `_octo-offer._tcp`: whom it is for and a pairing code sealed to that key (Noise `N`), so
//! others on the network cannot read it. Neither listens on a port, and neither tells its node
//! id or network. Everything received comes from anyone on the network and is not trusted.
use crate::error::{NetError, Result};
use crate::membership::valid_display_name;
use crate::pairing::PairingCode;
use data_encoding::{BASE64URL_NOPAD, HEXLOWER};
use mdns_sd::{Receiver, ResolvedService, ServiceDaemon, ServiceEvent, ServiceInfo};
use snow::Builder;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

/// The port of mDNS.
pub const MDNS_PORT: u16 = 5353;
/// Most devices listed: anyone on the network can announce any number.
pub const MAX_FOUND: usize = 32;

const CARDS: &str = "_octo._tcp.local.";
const OFFERS: &str = "_octo-offer._tcp.local.";
const N_PARAMS: &str = "Noise_N_25519_ChaChaPoly_BLAKE2s";
const PROLOGUE: &[u8] = b"octo-nearby-v1";
const FORMAT: &str = "1";
/// Longest pairing code taken, in bytes.
const MAX_CODE: usize = 1024;
/// A TXT string holds 255 bytes, its key included.
const PIECE: usize = 200;
const MAX_VERSION: usize = 32;
/// Offers for this device looked at in one announcement; more are somebody's noise.
const MAX_OFFERS: usize = 16;

/// A device that wants to be added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Its key for this announcement, in hex.
    pub id: String,
    pub name: String,
    pub version: String,
}

fn mdns(e: mdns_sd::Error) -> NetError {
    NetError::Io(std::io::Error::other(e.to_string()))
}

/// The mDNS service of one search or announcement; what it registered is taken back on drop.
struct Service {
    daemon: ServiceDaemon,
    registered: Mutex<Option<String>>,
}

impl Service {
    fn start(port: u16) -> Result<Self> {
        Ok(Self {
            daemon: ServiceDaemon::new_with_port(port).map_err(mdns)?,
            registered: Mutex::new(None),
        })
    }

    /// Registers `txt` in place of what was registered before.
    fn register(&self, kind: &str, txt: &[(String, String)]) -> Result<()> {
        // Random: the machine's host name is not told.
        let mut id = [0u8; 8];
        rand::fill(&mut id);
        let name = format!("octo-{}", HEXLOWER.encode(&id));
        // Nothing listens: port 9 (discard) is only there because the record needs one.
        let mut info = ServiceInfo::new(kind, &name, &format!("{name}.local."), "", 9, txt)
            .map_err(mdns)?
            .enable_addr_auto();
        info.set_requires_probe(false);
        let full = info.get_fullname().to_owned();
        self.withdraw();
        self.daemon.register(info).map_err(mdns)?;
        *lock(&self.registered) = Some(full);
        Ok(())
    }

    fn withdraw(&self) {
        if let Some(name) = lock(&self.registered).take() {
            let _ = self.daemon.unregister(&name);
        }
    }

    fn browse(&self, kind: &str) -> Result<Receiver<ServiceEvent>> {
        self.daemon.browse(kind).map_err(mdns)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.withdraw();
        let _ = self.daemon.shutdown();
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Aborts its task on drop.
struct Task(JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// This device looks for devices to add, until dropped.
pub struct Looking {
    service: Service,
    /// By the full name of the service.
    found: Arc<Mutex<HashMap<String, Found>>>,
    _task: Task,
}

impl Looking {
    /// Needs a tokio runtime.
    pub fn start(port: u16) -> Result<Self> {
        let service = Service::start(port)?;
        let events = service.browse(CARDS)?;
        let found = Arc::new(Mutex::new(HashMap::new()));
        let list = found.clone();
        let task = Task(tokio::spawn(async move {
            while let Ok(e) = events.recv_async().await {
                let mut list = lock(&list);
                match e {
                    ServiceEvent::ServiceResolved(s) => {
                        if let Some(card) = read_card(&s) {
                            keep(&mut list, s.get_fullname(), card);
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, name) => {
                        list.remove(&name);
                    }
                    _ => {}
                }
            }
        }));
        Ok(Self {
            service,
            found,
            _task: task,
        })
    }

    /// The devices there now, by name.
    pub fn found(&self) -> Vec<Found> {
        let mut all: Vec<Found> = lock(&self.found).values().cloned().collect();
        all.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        all.dedup_by(|a, b| a.id == b.id);
        all
    }

    /// Hands `code` to device `id`, in place of an earlier offer. False: it is not there.
    pub fn offer(&self, id: &str, code: &PairingCode) -> Result<bool> {
        if !lock(&self.found).values().any(|f| f.id == id) {
            return Ok(false);
        }
        let key = read_key(id).ok_or(NetError::Malformed)?;
        self.service.register(OFFERS, &offer_txt(&key, code)?)?;
        Ok(true)
    }

    /// Takes the offer back.
    pub fn withdraw(&self) {
        self.service.withdraw();
    }
}

/// Lists `card`, or replaces what the same service said before; a full list takes no more.
fn keep(list: &mut HashMap<String, Found>, service: &str, card: Found) {
    if list.len() < MAX_FOUND || list.contains_key(service) {
        list.insert(service.to_owned(), card);
    }
}

/// This device can be found and added, until dropped.
pub struct Announced {
    _service: Service,
    events: Receiver<ServiceEvent>,
    secret: Zeroizing<Vec<u8>>,
    id: String,
    seen: HashSet<String>,
}

impl Announced {
    pub fn start(port: u16, name: &str, version: &str) -> Result<Self> {
        let pair = Builder::new(N_PARAMS.parse()?).generate_keypair()?;
        let id = HEXLOWER.encode(&pair.public);
        let service = Service::start(port)?;
        let events = service.browse(OFFERS)?;
        service.register(CARDS, &card_txt(&id, name, version))?;
        Ok(Self {
            _service: service,
            events,
            secret: Zeroizing::new(pair.private),
            id,
            seen: HashSet::new(),
        })
    }

    /// The next pairing code offered to this device; `None` once the search ended. Who sent it
    /// is not known: only the numbers both users compare tell.
    pub async fn offered(&mut self) -> Option<PairingCode> {
        while let Ok(e) = self.events.recv_async().await {
            let ServiceEvent::ServiceResolved(s) = e else {
                continue;
            };
            if s.get_property_val_str("to") != Some(&self.id)
                || self.seen.len() >= MAX_OFFERS
                || !self.seen.insert(s.get_fullname().to_owned())
            {
                continue;
            }
            if let Some(code) = read_offer(&s, &self.secret) {
                return Some(code);
            }
        }
        None
    }
}

fn card_txt(id: &str, name: &str, version: &str) -> Vec<(String, String)> {
    let mut name = name.to_owned();
    name.truncate(name.floor_char_boundary(PIECE));
    [("v", FORMAT), ("k", id), ("n", &name), ("o", version)]
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .into()
}

fn read_card(s: &ResolvedService) -> Option<Found> {
    let get = |k| s.get_property_val_str(k);
    let (id, name, version) = (get("k")?, get("n")?.trim(), get("o")?);
    let plain = version.len() <= MAX_VERSION && version.chars().all(|c| c.is_ascii_graphic());
    if get("v")? != FORMAT || name.is_empty() || !valid_display_name(name) || !plain {
        return None;
    }
    read_key(id)?;
    Some(Found {
        id: id.to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
    })
}

fn read_key(id: &str) -> Option<[u8; 32]> {
    HEXLOWER.decode(id.as_bytes()).ok()?.try_into().ok()
}

fn offer_txt(key: &[u8; 32], code: &PairingCode) -> Result<Vec<(String, String)>> {
    let sealed = BASE64URL_NOPAD.encode(&seal(key, code)?);
    let mut txt = vec![
        ("v".to_owned(), FORMAT.to_owned()),
        ("to".to_owned(), HEXLOWER.encode(key)),
    ];
    let mut rest = sealed.as_str();
    while !rest.is_empty() {
        let (piece, more) = rest.split_at(rest.len().min(PIECE));
        txt.push((format!("c{}", txt.len() - 2), piece.to_owned()));
        rest = more;
    }
    Ok(txt)
}

fn read_offer(s: &ResolvedService, secret: &[u8]) -> Option<PairingCode> {
    if s.get_property_val_str("v")? != FORMAT {
        return None;
    }
    let sealed: String = (0..)
        .map_while(|i| s.get_property_val_str(&format!("c{i}")))
        .collect();
    open(secret, &BASE64URL_NOPAD.decode(sealed.as_bytes()).ok()?)
}

fn seal(key: &[u8; 32], code: &PairingCode) -> Result<Vec<u8>> {
    let code = Zeroizing::new(code.to_string());
    if code.len() > MAX_CODE {
        return Err(NetError::TooLarge);
    }
    let mut out = vec![0u8; MAX_CODE + 64];
    let n = Builder::new(N_PARAMS.parse()?)
        .prologue(PROLOGUE)?
        .remote_public_key(key)?
        .build_initiator()?
        .write_message(code.as_bytes(), &mut out)?;
    out.truncate(n);
    Ok(out)
}

fn open(secret: &[u8], sealed: &[u8]) -> Option<PairingCode> {
    if sealed.len() > MAX_CODE + 64 {
        return None;
    }
    let mut out = Zeroizing::new(vec![0u8; sealed.len()]);
    let n = Builder::new(N_PARAMS.parse().ok()?)
        .prologue(PROLOGUE)
        .ok()?
        .local_private_key(secret)
        .ok()?
        .build_responder()
        .ok()?
        .read_message(sealed, &mut out)
        .ok()?;
    PairingCode::parse(std::str::from_utf8(&out[..n]).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(kind: &str, txt: &[(String, String)]) -> ResolvedService {
        ServiceInfo::new(kind, "x", "x.local.", "127.0.0.1", 9, txt)
            .unwrap()
            .as_resolved_service()
    }

    fn with(txt: &[(String, String)], key: &str, v: &str) -> Vec<(String, String)> {
        let mut t = txt.to_vec();
        t.iter_mut().find(|(k, _)| k == key).unwrap().1 = v.to_owned();
        t
    }

    #[test]
    fn a_card_that_is_not_well_formed_is_skipped() {
        let id = "ab".repeat(32);
        let good = card_txt(&id, "pc-2", "0.2.29");
        assert_eq!(read_card(&service(CARDS, &good)).unwrap().name, "pc-2");
        for (k, v) in [
            ("v", "2"),
            ("k", "abcd"),
            ("n", " "),
            ("n", "a\nb"),
            ("o", "0.2.29 now"),
            ("o", &"9".repeat(33)),
        ] {
            assert!(
                read_card(&service(CARDS, &with(&good, k, v))).is_none(),
                "{k}={v}"
            );
        }
        assert!(read_card(&service(CARDS, &good[..3])).is_none());
    }

    #[test]
    fn a_full_list_takes_no_more_devices() {
        let card = |n: usize| Found {
            id: format!("{n:064x}"),
            name: format!("d{n}"),
            version: "1".into(),
        };
        let mut list = HashMap::new();
        for n in 0..MAX_FOUND + 5 {
            keep(&mut list, &n.to_string(), card(n));
        }
        assert_eq!(list.len(), MAX_FOUND);
        keep(&mut list, "0", card(99));
        assert_eq!(list["0"].name, "d99");
    }

    #[test]
    fn a_long_name_is_cut_at_a_character() {
        let txt = card_txt(&"ab".repeat(32), &"\u{416}".repeat(150), "1");
        assert_eq!(txt[2].1.chars().count(), 100);
    }

    #[test]
    fn only_the_device_asked_for_reads_the_code() {
        let make = || {
            Builder::new(N_PARAMS.parse().unwrap())
                .generate_keypair()
                .unwrap()
        };
        let (b, other) = (make(), make());
        let text = format!("wss://relay.example.com#{}", "a".repeat(52));
        let code = PairingCode::parse(&text).unwrap();
        let txt = offer_txt(&b.public.clone().try_into().unwrap(), &code).unwrap();
        assert!(txt.iter().all(|(_, v)| !v.contains("relay")));
        let s = service(OFFERS, &txt);
        assert_eq!(read_offer(&s, &b.private).unwrap().to_string(), text);
        assert!(read_offer(&s, &other.private).is_none());
        assert!(read_offer(&service(OFFERS, &with(&txt, "c0", "AAAA")), &b.private).is_none());
    }
}
