//! The native folder picker and file manager behind Settings > Files.
//!
//! Desktop: the dialog plugin's folder picker and the opener plugin. Android: our small Kotlin
//! `FolderPlugin` (android/FolderPlugin.kt) picks a folder through the system document tree,
//! whose `content://` URI is turned back into a real path; Octo needs "all files access" to use
//! that path directly.

use octo_server::NativeFolders;
use std::path::PathBuf;

const SAF_TREE: &str = "content://com.android.externalstorage.documents/tree/";

/// The real path of a folder picked with Android's document tree picker
/// (`content://com.android.externalstorage.documents/tree/primary%3AFoo` ->
/// `/storage/emulated/0/Foo`). Only the device's own storage has real paths.
pub fn saf_tree_path(uri: &str) -> Result<PathBuf, String> {
    let other = || {
        "Pick a folder on the device storage; folders of other apps or cloud drives cannot hold Octo's files"
            .to_string()
    };
    let rest = uri.strip_prefix(SAF_TREE).ok_or_else(other)?;
    let id = rest.split('/').next().unwrap_or_default();
    let id = percent_decode(id).ok_or_else(other)?;
    let (volume, rel) = id.split_once(':').ok_or_else(other)?;
    let mut path = match volume {
        "primary" => PathBuf::from("/storage/emulated/0"),
        "home" => PathBuf::from("/storage/emulated/0/Documents"),
        v if !v.is_empty() && v.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') => {
            PathBuf::from("/storage").join(v)
        }
        _ => return Err(other()),
    };
    for part in rel.split('/').filter(|p| !p.is_empty()) {
        if part == "." || part == ".." {
            return Err(other());
        }
        path.push(part);
    }
    Ok(path)
}

fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

#[cfg(desktop)]
pub(crate) fn native(handle: &tauri::AppHandle) -> NativeFolders {
    use std::sync::Arc;
    use tauri::Manager;
    use tauri_plugin_dialog::DialogExt;
    use tauri_plugin_opener::OpenerExt;
    let picker = handle.clone();
    let keys = handle.clone();
    let opener = handle.clone();
    NativeFolders {
        pick: Some(Arc::new(move || {
            picker
                .dialog()
                .file()
                .blocking_pick_folder()
                .map(|p| p.into_path())
                .transpose()
                .map_err(|e| e.to_string())
        })),
        pick_key: Some(Arc::new(move || {
            let mut dialog = keys.dialog().file();
            // Often hidden, so hard to get to in the dialog.
            if let Some(dir) = keys.path().home_dir().ok().map(|h| h.join(".ssh"))
                && dir.is_dir()
            {
                dialog = dialog.set_directory(dir);
            }
            dialog
                .blocking_pick_file()
                .map(|p| p.into_path())
                .transpose()
                .map_err(|e| e.to_string())
        })),
        open: Some(Arc::new(move |dir: &std::path::Path| {
            opener
                .opener()
                .open_path(dir.to_string_lossy(), None::<&str>)
                .map_err(|e| e.to_string())
        })),
        open_with: None,
    }
}

#[cfg(target_os = "android")]
pub(crate) use android::{native, plugin};

#[cfg(all(mobile, not(target_os = "android")))]
pub(crate) fn native(_: &tauri::AppHandle) -> NativeFolders {
    NativeFolders::default()
}

#[cfg(target_os = "android")]
mod android {
    use super::saf_tree_path;
    use octo_server::NativeFolders;
    use serde::Deserialize;
    use std::sync::Arc;
    use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
    use tauri::{Manager, Wry};

    struct Folder(PluginHandle<Wry>);

    #[derive(Deserialize)]
    struct Access {
        granted: bool,
    }

    #[derive(Deserialize)]
    struct Picked {
        uri: Option<String>,
    }

    pub(crate) fn plugin() -> TauriPlugin<Wry> {
        Builder::new("octo-folder")
            .setup(|app, api| {
                let h = api.register_android_plugin("com.octo.app", "FolderPlugin")?;
                app.manage(Folder(h));
                Ok(())
            })
            .build()
    }

    /// Runs off the main thread (the server calls it on the blocking pool).
    fn pick(app: &tauri::AppHandle) -> Result<Option<std::path::PathBuf>, String> {
        let h = app
            .try_state::<Folder>()
            .ok_or("the folder picker is not available")?
            .0
            .clone();
        let access: Access = h
            .run_mobile_plugin("storageAccess", ())
            .map_err(|e| e.to_string())?;
        if !access.granted {
            h.run_mobile_plugin::<()>("openAccessSettings", ())
                .map_err(|e| e.to_string())?;
            return Err("Octo needs access to all files to keep Public files in a folder you choose; allow it, then press Change again".into());
        }
        let picked: Picked = h
            .run_mobile_plugin("pickFolder", ())
            .map_err(|e| e.to_string())?;
        picked.uri.map(|u| saf_tree_path(&u)).transpose()
    }

    pub(crate) fn native(handle: &tauri::AppHandle) -> NativeFolders {
        let app = handle.clone();
        NativeFolders {
            pick: Some(Arc::new(move || pick(&app))),
            // the system picker gives no path of a file
            pick_key: None,
            // no file manager can be pointed at a folder reliably
            open: None,
            open_with: crate::open_with::native(handle),
        }
    }
}
