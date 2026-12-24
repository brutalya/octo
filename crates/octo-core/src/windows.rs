//! Pinned windows: a chat, a terminal or a web port of a device, kept at hand in the
//! sidebar's Pinned group or under its device. Stored in this device's settings only.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Most pins a device keeps.
pub const MAX_PINS: usize = 200;
const MAX_REF: usize = 256;
const MAX_TITLE: usize = 200;
const MAX_DEVICE_ID: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum WindowKind {
    Chat,
    Terminal,
    Port,
}

/// Where a pin shows: the global Pinned group, or under its device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(rename_all = "snake_case")]
pub enum PinPlace {
    Pinned,
    Device,
}

/// A pinned window. `ref` is the thread id, `<server id>/<terminal name>` or
/// `<server id>/<port>`; `device_id` of the last two is the device that connects to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct Window {
    pub device_id: String,
    pub kind: WindowKind,
    #[serde(rename = "ref")]
    pub reference: String,
    /// The window's own title when it was last seen (shown while its device is offline).
    pub title: String,
    /// The user's name for the pin; absent: the window's own title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub label: Option<String>,
    pub place: PinPlace,
}

impl Window {
    fn same(&self, o: &Window) -> bool {
        self.device_id == o.device_id && self.kind == o.kind && self.reference == o.reference
    }
}

fn plain(s: &str, max: usize) -> bool {
    s.chars().count() <= max && !s.chars().any(char::is_control)
}

/// One line of display text: control characters and runs of white space become one space,
/// cut to `max` characters (a chat title can be the first lines of its first message).
fn one_line(s: &str, max: usize) -> String {
    let spaced: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    spaced
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_string()
}

/// A short tag of the list, for `ETag` / `If-Match`: a save from a stale copy is refused.
pub fn tag(pins: &[Window]) -> String {
    use blake2::{Blake2s256, Digest};
    let mut h = Blake2s256::new();
    h.update(serde_json::to_vec(pins).unwrap_or_default());
    let d = h.finalize();
    let hex: String = d.iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

fn is_port_ref(r: &str) -> bool {
    r.split_once('/')
        .is_some_and(|(host, port)| !host.is_empty() && port.parse::<u16>().is_ok_and(|p| p > 0))
}

/// Checks a whole pin list as the UI sends it: titles and labels made one line, an empty label dropped, a
/// window pinned twice kept once (first place wins), order kept.
pub fn normalize(pins: Vec<Window>) -> Result<Vec<Window>, &'static str> {
    if pins.len() > MAX_PINS {
        return Err("too many pins");
    }
    let mut out: Vec<Window> = Vec::with_capacity(pins.len());
    for mut w in pins {
        if w.device_id.is_empty()
            || w.device_id.len() > MAX_DEVICE_ID
            || !w.device_id.chars().all(|c| c.is_ascii_alphanumeric())
        {
            return Err("pin device_id is not a device id");
        }
        if w.reference.is_empty() || !plain(&w.reference, MAX_REF) {
            return Err("pin ref is empty, too long or has control characters");
        }
        if w.kind == WindowKind::Port && !is_port_ref(&w.reference) {
            return Err("pin ref of a port must be a server id and a port number");
        }
        w.title = one_line(&w.title, MAX_TITLE);
        w.label = w
            .label
            .map(|l| one_line(&l, MAX_TITLE))
            .filter(|l| !l.is_empty());
        if !out.iter().any(|o| o.same(&w)) {
            out.push(w);
        }
    }
    Ok(out)
}

/// Drops the pins of devices that are no longer known (left the network).
pub fn prune(pins: &[Window], known: &[String]) -> Vec<Window> {
    pins.iter()
        .filter(|w| known.contains(&w.device_id))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(device: &str, kind: WindowKind, r: &str, place: PinPlace) -> Window {
        Window {
            device_id: device.into(),
            kind,
            reference: r.into(),
            title: format!("t {r}"),
            label: None,
            place,
        }
    }

    #[test]
    fn keeps_order_and_drops_a_second_pin_of_the_same_window() {
        let pins = vec![
            w("a1", WindowKind::Chat, "x", PinPlace::Device),
            w("b2", WindowKind::Port, "h1/3000", PinPlace::Pinned),
            w("a1", WindowKind::Chat, "x", PinPlace::Pinned),
            w("a1", WindowKind::Terminal, "x", PinPlace::Pinned),
        ];
        let out = normalize(pins).unwrap();
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].place, PinPlace::Device);
        assert_eq!(out[1].reference, "h1/3000");
        assert_eq!(out[2].kind, WindowKind::Terminal);
    }

    #[test]
    fn trims_titles_and_drops_an_empty_label() {
        let mut a = w("a1", WindowKind::Chat, "x", PinPlace::Pinned);
        a.title = "  Deploy  ".into();
        a.label = Some("   ".into());
        let mut b = w("a1", WindowKind::Chat, "y", PinPlace::Pinned);
        b.label = Some(" Notes ".into());
        let out = normalize(vec![a, b]).unwrap();
        assert_eq!(out[0].title, "Deploy");
        assert_eq!(out[0].label, None);
        assert_eq!(out[1].label.as_deref(), Some("Notes"));
    }

    #[test]
    fn refuses_bad_pins() {
        let bad = [
            w("", WindowKind::Chat, "x", PinPlace::Pinned),
            w("a/b", WindowKind::Chat, "x", PinPlace::Pinned),
            w("a1", WindowKind::Chat, "", PinPlace::Pinned),
            w("a1", WindowKind::Chat, "a\nb", PinPlace::Pinned),
            w("a1", WindowKind::Port, "h1/http", PinPlace::Pinned),
            w("a1", WindowKind::Port, "h1/0", PinPlace::Pinned),
            w("a1", WindowKind::Port, "h1/70000", PinPlace::Pinned),
            w("a1", WindowKind::Port, "3000", PinPlace::Pinned),
            w("a1", WindowKind::Port, "/3000", PinPlace::Pinned),
        ];
        for b in bad {
            assert!(normalize(vec![b.clone()]).is_err(), "{b:?}");
        }
        let many = (0..=MAX_PINS)
            .map(|i| w("a1", WindowKind::Chat, &i.to_string(), PinPlace::Pinned))
            .collect();
        assert!(normalize(many).is_err());
    }

    #[test]
    fn cleans_titles_and_labels_instead_of_refusing_them() {
        let mut a = w("a1", WindowKind::Chat, "x", PinPlace::Pinned);
        a.title = " fix this\r\nerror:\tboom ".into();
        a.label = Some(format!("{}\n", "y".repeat(MAX_TITLE + 5)));
        let out = normalize(vec![a]).unwrap();
        assert_eq!(out[0].title, "fix this error: boom");
        assert_eq!(
            out[0].label.as_deref(),
            Some("y".repeat(MAX_TITLE).as_str())
        );
    }

    #[test]
    fn the_tag_follows_the_list() {
        let a = vec![w("a1", WindowKind::Chat, "x", PinPlace::Pinned)];
        let b = vec![w("a1", WindowKind::Chat, "x", PinPlace::Device)];
        assert_eq!(tag(&a), tag(&a.clone()));
        assert_ne!(tag(&a), tag(&b));
        assert_ne!(tag(&a), tag(&[]));
    }

    #[test]
    fn prune_keeps_only_known_devices() {
        let pins = vec![
            w("a1", WindowKind::Chat, "x", PinPlace::Device),
            w("gone", WindowKind::Chat, "y", PinPlace::Pinned),
            w("b2", WindowKind::Port, "h1/8080", PinPlace::Pinned),
        ];
        let out = prune(&pins, &["a1".into(), "b2".into()]);
        assert_eq!(out.len(), 2);
        assert!(out.iter().all(|p| p.device_id != "gone"));
    }

    #[test]
    fn json_uses_ref_and_omits_an_absent_label() {
        let v =
            serde_json::to_value(w("a1", WindowKind::Port, "h1/3000", PinPlace::Device)).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"device_id": "a1", "kind": "port", "ref": "h1/3000", "title": "t h1/3000", "place": "device"})
        );
    }
}
