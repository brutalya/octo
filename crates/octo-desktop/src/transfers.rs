//! What Android's notifications say about the file transfers to this device. While one runs, a
//! foreground service (android/TransferService.kt) keeps the app at work in the background.

use octo_core::storage::Space;
use octo_server::node::{TransferState, TransferView};

/// A run of transfers: from the first one that starts until none is left.
#[derive(Default)]
pub struct Batch(Vec<String>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub title: String,
    pub text: String,
    pub percent: Option<u8>,
    pub several: bool,
    /// What a locked screen shows of Private files instead: no names.
    pub locked: Option<(String, String)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ended {
    pub title: String,
    pub text: String,
    /// The failed transfers, to try again; empty = all is here.
    pub retry: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Step {
    pub running: Option<Running>,
    /// How a run that is over went (nothing about cancelled ones).
    pub ended: Vec<Ended>,
}

fn active(t: &TransferView) -> bool {
    matches!(t.state, TransferState::Queued | TransferState::Running)
}

fn private(t: &TransferView) -> bool {
    t.space == Space::Private || t.to_space == Space::Private
}

fn name(t: &TransferView) -> &str {
    t.to_path.rsplit('/').next().unwrap_or_default()
}

const UNITS: [(&str, u64); 3] = [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)];

/// `124 / 300 MB`, `12.4 / 61.0 MB`: one unit, picked by the total (as in the web UI).
fn pair(done: u64, total: u64) -> String {
    let (unit, by) = UNITS
        .into_iter()
        .find(|(_, by)| total >= *by)
        .unwrap_or(UNITS[2]);
    let (done, total) = (done as f64 / by as f64, total as f64 / by as f64);
    let digits = if total >= 100.0 { 0 } else { 1 };
    format!("{done:.digits$} / {total:.digits$} {unit}")
}

fn size(n: u64) -> String {
    pair(n, n).split(" / ").nth(1).unwrap_or_default().into()
}

impl Batch {
    /// Takes the current list and tells what to show.
    pub fn step(&mut self, list: &[TransferView]) -> Step {
        for t in list.iter().filter(|t| active(t)) {
            if !self.0.contains(&t.id) {
                self.0.push(t.id.clone());
            }
        }
        let of: Vec<&TransferView> = list.iter().filter(|t| self.0.contains(&t.id)).collect();
        let current = of
            .iter()
            .find(|t| t.state == TransferState::Running)
            .or_else(|| of.iter().find(|t| active(t)));
        if let Some(t) = current {
            return Step {
                running: Some(self.running(t, &of)),
                ended: vec![],
            };
        }
        let step = Step {
            running: None,
            ended: ended(&of),
        };
        self.0.clear();
        step
    }

    fn running(&self, t: &TransferView, of: &[&TransferView]) -> Running {
        let several = self.0.len() > 1;
        let total: u64 = of.iter().map(|t| t.total).sum();
        let done: u64 = of
            .iter()
            .map(|t| match t.state {
                TransferState::Done => t.total,
                _ => t.bytes_done,
            })
            .sum();
        let percent = (total > 0).then(|| (done.min(total) * 100 / total) as u8);
        let left = of.iter().filter(|t| active(t)).count();
        let nth = self.0.len() - left + 1;
        let files = format!("Getting {nth} of {} files", self.0.len());
        let moved = if total > 0 {
            pair(done, total)
        } else {
            "waiting".into()
        };
        let (title, text) = if several {
            (files.clone(), format!("{} · {moved}", name(t)))
        } else {
            (
                format!("Getting {}", name(t)),
                format!("{moved} · from {}", t.from_name),
            )
        };
        let locked = of.iter().any(|t| private(t)).then(|| {
            let title = if several {
                files
            } else {
                "Getting a file".into()
            };
            (title, percent.map_or(String::new(), |p| format!("{p}%")))
        });
        Running {
            title,
            text,
            percent,
            several,
            locked,
        }
    }
}

/// A result stays on the screen, locked or not, so it never names a Private file.
fn ended(of: &[&TransferView]) -> Vec<Ended> {
    let named = |t: &TransferView| {
        if private(t) {
            "a Private file".to_string()
        } else {
            name(t).to_string()
        }
    };
    let pick = |s: TransferState| of.iter().copied().filter(move |t| t.state == s);
    let done: Vec<_> = pick(TransferState::Done).collect();
    let failed: Vec<_> = pick(TransferState::Failed).collect();
    let mut out = vec![];
    match done[..] {
        [] => {}
        [t] => {
            let what = named(t);
            let what = what
                .strip_prefix("a ")
                .filter(|_| private(t))
                .map_or(what.clone(), |w| format!("A {w}"));
            out.push(Ended {
                title: format!("{what} is on this phone"),
                text: format!("{} · from {}", size(t.total), t.from_name),
                retry: vec![],
            });
        }
        _ => out.push(Ended {
            title: format!("{} files are on this phone", done.len()),
            text: size(done.iter().map(|t| t.total).sum()),
            retry: vec![],
        }),
    }
    if let Some(t) = failed.first() {
        let why = t.reason.as_deref().unwrap_or("unknown error");
        let (title, text) = if failed.len() > 1 {
            (
                format!("Could not get {} files", failed.len()),
                why.to_string(),
            )
        } else if t.bytes_done > 0 {
            (
                format!("Could not get {}", named(t)),
                format!("Stopped at {}: {why}", pair(t.bytes_done, t.total)),
            )
        } else {
            (format!("Could not get {}", named(t)), why.to_string())
        };
        out.push(Ended {
            title,
            text,
            retry: failed.iter().map(|t| t.id.clone()).collect(),
        });
    }
    out
}

#[cfg(target_os = "android")]
pub(crate) use android::{plugin, watch};

#[cfg(target_os = "android")]
mod android {
    use super::{Batch, Step, active};
    use octo_server::node::{Node, TransferState};
    use serde::Deserialize;
    use serde_json::json;
    use std::sync::Arc;
    use std::time::Duration;
    use tauri::ipc::{Channel, InvokeResponseBody};
    use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
    use tauri::{AppHandle, Manager, Wry};

    /// How often a running transfer's notification is brought up to date.
    const EVERY: Duration = Duration::from_secs(1);

    struct Notices(PluginHandle<Wry>);

    /// A button of a notification.
    #[derive(Deserialize)]
    #[serde(tag = "action", rename_all = "lowercase")]
    enum Pressed {
        Cancel,
        Retry { ids: Vec<String> },
    }

    pub(crate) fn plugin() -> TauriPlugin<Wry> {
        Builder::new("octo-transfers")
            .setup(|app, api| {
                let h = api.register_android_plugin("com.octo.app", "TransferPlugin")?;
                app.manage(Notices(h));
                Ok(())
            })
            .build()
    }

    /// Shows the node's transfers for as long as the app runs; idle while there are none.
    pub(crate) fn watch(app: &AppHandle, node: Arc<Node>) {
        let Some(h) = app.try_state::<Notices>().map(|n| n.0.clone()) else {
            return;
        };
        let (app, pressed_node) = (app.clone(), node.clone());
        let buttons: Channel<serde_json::Value> = Channel::new(move |body: InvokeResponseBody| {
            if let Ok(p) = body.deserialize::<Pressed>() {
                pressed(&app, &pressed_node, p);
            }
            Ok(())
        });
        tauri::async_runtime::spawn(async move {
            call(&h, "listen", json!({ "buttons": buttons })).await;
            let mut changes = node.transfer_changes();
            let mut batch = Batch::default();
            loop {
                let Step { running, ended } = batch.step(&node.peek_transfers());
                let busy = running.is_some();
                if let Some(r) = running {
                    let (locked_title, locked_text) = r.locked.unzip();
                    let arg = json!({
                        "title": r.title,
                        "text": r.text,
                        "percent": r.percent,
                        "several": r.several,
                        "lockedTitle": locked_title,
                        "lockedText": locked_text,
                    });
                    call(&h, "running", arg).await;
                } else {
                    let ended: Vec<_> = ended
                        .iter()
                        .map(|e| json!({ "title": e.title, "text": e.text, "retry": e.retry }))
                        .collect();
                    call(&h, "idle", json!({ "ended": ended })).await;
                }
                if busy {
                    let _ = tokio::time::timeout(EVERY, changes.changed()).await;
                } else if changes.changed().await.is_err() {
                    return;
                }
            }
        });
    }

    async fn call(h: &PluginHandle<Wry>, command: &str, arg: serde_json::Value) {
        if let Err(e) = h.run_mobile_plugin_async::<()>(command, arg).await {
            eprintln!("octo: transfer notification ({command}): {e}");
        }
    }

    fn pressed(app: &AppHandle, node: &Node, p: Pressed) {
        let list = node.peek_transfers();
        match p {
            Pressed::Cancel => {
                for t in list.iter().filter(|t| active(t)) {
                    let _ = node.cancel_transfer(&t.id);
                }
            }
            // The page knows what else belongs to the transfer (Move to Private), so it retries.
            Pressed::Retry { ids } => {
                let ids: Vec<_> = list
                    .iter()
                    .filter(|t| t.state == TransferState::Failed && ids.contains(&t.id))
                    .map(|t| &t.id)
                    .collect();
                let Some(w) = app.get_webview_window("main") else {
                    return;
                };
                let detail = json!(ids);
                let _ = w.eval(format!(
                    "window.dispatchEvent(new CustomEvent('octo-retry', {{ detail: {detail} }}))"
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    fn t(id: &str, path: &str, state: TransferState, done: u64, total: u64) -> TransferView {
        TransferView {
            id: id.into(),
            space: Space::Public,
            path: path.into(),
            to_space: Space::Public,
            to_path: path.into(),
            from: "x".into(),
            from_name: "laptop".into(),
            bytes_done: done * MB,
            total: total * MB,
            state,
            reason: (state == TransferState::Failed).then(|| "laptop went offline".into()),
        }
    }

    use TransferState::{Cancelled, Done, Failed, Queued, Running as Moving};

    #[test]
    fn one_file_on_its_way_then_here() {
        let mut b = Batch::default();
        assert_eq!(b.step(&[]), Step::default());
        let r = b.step(&[t("t1", "trips/holiday.mp4", Moving, 124, 300)]);
        assert_eq!(
            r.running.unwrap(),
            Running {
                title: "Getting holiday.mp4".into(),
                text: "124 / 300 MB · from laptop".into(),
                percent: Some(41),
                several: false,
                locked: None,
            }
        );
        let end = [t("t1", "trips/holiday.mp4", Done, 300, 300)];
        assert_eq!(
            b.step(&end).ended,
            [Ended {
                title: "holiday.mp4 is on this phone".into(),
                text: "300 MB · from laptop".into(),
                retry: vec![],
            }]
        );
        assert_eq!(b.step(&end), Step::default(), "told once");
    }

    #[test]
    fn several_files_count_as_one_run() {
        let mut b = Batch::default();
        let list = |a, bb, c| {
            [
                t("t1", "a.bin", a, 100, 100),
                t("t2", "b.bin", bb, 50, 200),
                t("t3", "c.bin", c, 0, 100),
            ]
        };
        b.step(&list(Moving, Queued, Queued));
        let r = b.step(&list(Done, Moving, Queued)).running.unwrap();
        assert_eq!(r.title, "Getting 2 of 3 files");
        assert_eq!(r.text, "b.bin · 150 / 400 MB");
        assert!(r.several);
        // The first one is gone from the list by now.
        let r = b.step(&list(Done, Moving, Queued)[1..]).running.unwrap();
        assert_eq!(r.title, "Getting 2 of 3 files");
        let e = b.step(&list(Done, Failed, Done)).ended;
        assert_eq!(e[0].title, "2 files are on this phone");
        assert_eq!(e[0].text, "200 MB");
        assert_eq!(e[1].title, "Could not get b.bin");
        assert_eq!(e[1].text, "Stopped at 50 / 200 MB: laptop went offline");
        assert_eq!(e[1].retry, ["t2"]);
    }

    #[test]
    fn a_private_file_is_not_named_where_a_locked_screen_shows_it() {
        let mut b = Batch::default();
        let mut f = t("t1", "taxes.pdf", Moving, 5, 10);
        f.to_space = Space::Private;
        let r = b.step(std::slice::from_ref(&f)).running.unwrap();
        assert_eq!(r.locked, Some(("Getting a file".into(), "50%".into())));
        f.state = Done;
        let e = b.step(std::slice::from_ref(&f)).ended;
        assert_eq!(e[0].title, "A Private file is on this phone");
        f.state = Moving;
        b.step(std::slice::from_ref(&f));
        f.state = Failed;
        let e = b.step(&[f]).ended;
        assert_eq!(e[0].title, "Could not get a Private file");
    }

    #[test]
    fn a_cancelled_one_says_nothing_and_an_unknown_size_shows_no_progress() {
        let mut b = Batch::default();
        let r = b.step(&[t("t1", "a.bin", Queued, 0, 0)]).running.unwrap();
        assert_eq!(
            (r.percent, r.text.as_str()),
            (None, "waiting · from laptop")
        );
        assert!(
            b.step(&[t("t1", "a.bin", Cancelled, 0, 0)])
                .ended
                .is_empty()
        );
    }

    #[test]
    fn sizes_read_as_in_the_web_ui() {
        assert_eq!(pair(13 * MB, 61 * MB), "13.0 / 61.0 MB");
        assert_eq!(size(3 << 30), "3.0 GB");
        assert_eq!(size(512), "0.5 KB");
    }
}
