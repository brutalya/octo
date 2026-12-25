//! "Open with" on Android: our small Kotlin `OpenPlugin` (android/OpenPlugin.kt) hands one file
//! to an app of the user's choice. Desktop has no such action yet.

use octo_server::OpenWith;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{Manager, Wry};

struct Opener(PluginHandle<Wry>);

pub(crate) fn plugin() -> TauriPlugin<Wry> {
    Builder::new("octo-open")
        .setup(|app, api| {
            let h = api.register_android_plugin("com.octo.app", "OpenPlugin")?;
            app.manage(Opener(h));
            Ok(())
        })
        .build()
}

/// `None` when the device has no cache folder to put a decrypted copy in.
pub(crate) fn native(handle: &tauri::AppHandle) -> Option<OpenWith> {
    // the folder OpenPlugin.kt clears and octo_open_paths.xml names
    let dir = handle.path().app_cache_dir().ok()?.join("open");
    // left by an app that ended before the user came back to it
    if let Err(e) = octo_core::files::drop_plain_copies(&dir) {
        eprintln!("octo: cannot remove the copy of a file: {e}");
    }
    let app = handle.clone();
    Some(OpenWith {
        dir,
        show: Arc::new(move |path: &Path, choose: bool| {
            let h = app
                .try_state::<Opener>()
                .ok_or("opening files in other apps is not available")?
                .0
                .clone();
            let arg = json!({ "path": path.to_string_lossy(), "choose": choose });
            h.run_mobile_plugin::<()>("open", arg)
                .map_err(|e| e.to_string())
        }),
    })
}
