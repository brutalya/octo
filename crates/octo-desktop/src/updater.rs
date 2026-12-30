//! Updates of the desktop app with Tauri's updater: signed releases on GitHub. The steps and
//! what the user sees of them are `octo_server::updates`.
use octo_server::updates::{Release, Updater};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::utils::config::BundleType;
use tauri_plugin_updater::{Error, Update, Updater as Plugin, UpdaterExt};

/// The public key that updates are signed for. A build without it does not look for updates.
pub fn pubkey() -> Option<&'static str> {
    option_env!("OCTO_UPDATER_PUBKEY").filter(|k| !k.is_empty())
}

const CHECK: Duration = Duration::from_secs(30);

/// A short reason for the user.
fn reason(e: &Error) -> String {
    match e {
        Error::Reqwest(_) | Error::Network(_) => "no connection".into(),
        Error::ReleaseNotFound => "no answer from GitHub".into(),
        Error::Minisign(_)
        | Error::Base64(_)
        | Error::SignatureUtf8(_)
        | Error::SignedVersionMismatch { .. }
        | Error::MissingSignedVersion => "the download is damaged".into(),
        Error::AuthenticationFailed => "no permission".into(),
        e => e.to_string(),
    }
}

/// Whether this copy was installed in a way that the updater can replace.
fn can_install() -> bool {
    match tauri::utils::platform::bundle_type() {
        Some(BundleType::AppImage) => std::env::var_os("APPIMAGE").is_some(),
        Some(BundleType::Deb | BundleType::Nsis) => true,
        _ => false,
    }
}

fn build(app: &tauri::AppHandle) -> tauri_plugin_updater::Result<Plugin> {
    let latest = format!(
        "{}/latest/download/latest.json",
        octo_core::config::releases_page()
    );
    // The plugin's own hook hides the window and lets go of the single-instance lock before the
    // Windows installer starts: if that failed, Octo would go on without both. Windows itself
    // lets go of them when the process ends.
    let mut b = app.updater_builder().on_before_exit(|| {});
    // a trial build may have its own
    let own = app.config().plugins.0.get("updater");
    if own.is_none_or(|c| c.get("endpoints").is_none()) {
        b = b.endpoints(vec![latest.parse()?])?;
    }
    b.build()
}

#[derive(Default)]
struct Found {
    update: Option<Update>,
    package: Option<Vec<u8>>,
}

pub fn updater(app: &tauri::AppHandle) -> Updater {
    let found = Arc::new(Mutex::new(Found::default()));
    let (checked, loaded, ready) = (found.clone(), found.clone(), found);
    let (check_app, install_app) = (app.clone(), app.clone());
    Updater {
        check: Arc::new(move || {
            let (app, found) = (check_app.clone(), checked.clone());
            Box::pin(async move {
                let look = async { build(&app)?.check().await };
                let update = tokio::time::timeout(CHECK, look)
                    .await
                    .map_err(|_| "no connection".to_string())?
                    .map_err(|e| reason(&e))?;
                let release = update.as_ref().map(|u| Release {
                    version: u.version.clone(),
                    page: page(&u.version),
                });
                let mut found = found.lock().unwrap_or_else(|e| e.into_inner());
                *found = Found {
                    update,
                    package: None,
                };
                Ok(release)
            })
        }),
        download: Arc::new(move |progress| {
            let found = loaded.clone();
            Box::pin(async move {
                let update = found
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .update
                    .clone()
                    .ok_or("there is no update")?;
                let mut done = 0;
                let package = update
                    .download(
                        |n, total| {
                            done += n as u64;
                            progress(done, total);
                        },
                        || {},
                    )
                    .await
                    .map_err(|e| reason(&e))?;
                found.lock().unwrap_or_else(|e| e.into_inner()).package = Some(package);
                Ok(())
            })
        }),
        install: Arc::new(move || {
            let found = ready.clone();
            Box::pin(async move {
                let (update, package) = {
                    let mut f = found.lock().unwrap_or_else(|e| e.into_inner());
                    (f.update.clone(), f.package.take())
                };
                let (Some(update), Some(package)) = (update, package) else {
                    return Err("there is no update".into());
                };
                // It may wait for the user's password. On Windows it ends this process.
                tokio::task::spawn_blocking(move || update.install(package))
                    .await
                    .map_err(|e| e.to_string())?
                    .map_err(|e| reason(&e))
            })
        }),
        restart: Arc::new(move || install_app.request_restart()),
        can_install: can_install(),
    }
}

fn page(version: &str) -> String {
    format!("{}/tag/v{version}", octo_core::config::releases_page())
}
