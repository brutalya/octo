# Stage 5 — Android (thin client first)

Goal: the phone is a full Octo node (own identity, pairing, relay link, private files with sync) that controls agents on PC/VPS. No CLI providers on the phone.

## Shape
- Same Tauri v2 app (`crates/octo-desktop`) built for Android (`cargo tauri android`). Core + axum on `127.0.0.1:0` with per-launch token, exactly as desktop.
- Providers on Android: none of the CLIs (detection already returns not-installed; `which` finds nothing). Ollama/OpenRouter stay available if configured. Nothing special-cased by `cfg(target_os)` except what the build needs.
- Data dir: Tauri app data dir (`app.path().app_data_dir()`), passed explicitly to core (no `directories` lookup on Android).
- Single-instance and updater plugins: desktop only (`#[cfg(desktop)]`).
- Lifecycle: app in background may be killed — the node reconnects on resume. The exception is incoming file transfers (see Transfers in the background).
- Remote is the main mode: when members exist, the last opened device (remembered in localStorage) is opened again.

## Web: phone layout (< 768 px)
- One column. Sidebar (Pinned and Devices groups, settings) becomes a full-screen menu opened by the menu button and closed with a cross; files panel becomes a full-screen sheet. Back (Android back button) closes what is open, one layer per press (popover, dialog, preview, settings, sheet, menu), then returns through the chats and device pages shown before; chats and devices that are gone are skipped, and from the start screen it leaves the app. A dismissed menu or sheet returns focus to its button. One place owns the history entries: `web/src/lib/back.ts`.
- Composer sticks to the bottom, respects safe-area insets and the on-screen keyboard (`visualViewport`).
- Touch targets ≥ 40 px. No hover-only actions (context actions via long-press or a visible `…` button).
- File upload from the phone: `<input type=file>` (camera/voice recorder via system picker), same Files API.
- Tests first (vitest): drawer opens/closes, thread select closes the drawer, files sheet, layout switch by width (mock `matchMedia`).

## Build
- Built only in CI (no Android SDK on dev machines needed): `android.yml` on manual dispatch or called by `release.yml` with `release_tag`: setup-java 17, Android SDK/NDK via `android-actions/setup-android`, `rustup target add aarch64-linux-android`, `cargo tauri android build --apk --target aarch64`. Debug APK signed with the fixed keystore from the repo secret `ANDROID_DEBUG_KEYSTORE_BASE64` (see README), uploaded to that release (manual runs: run artifact).
- README: how to install the APK (download artifact, allow unknown sources).

## Deviations
- `gen/android` is not committed (the whole `crates/octo-desktop/gen/` is gitignored); `android.yml` runs `cargo tauri android init --ci` before building, then copies `crates/octo-desktop/android/MainActivity.kt` over the generated one (insets: status bar, navigation bar, cutout, keyboard) and replaces the generated launcher icons with `crates/octo-desktop/android/res`.
- The APK is built with `--debug`, signed with the fixed debug keystore so updates install over each other; the debug manifest also permits cleartext HTTP to the loopback server. Release signing is a later step.
- Entry point lives in the lib (`octo_desktop::run`, crate types `staticlib`/`cdylib`/`rlib`); `main.rs` only calls it. Desktop-only plugins (single-instance, updater, window-state) are target-gated dependencies, and capabilities are split into `default.json` (desktop) and `mobile.json`.
- The UI is served from Tauri's embedded assets (`frontendDist`) on all desktop/mobile builds via `asset_resolver()`, through `octo_server::WebAssets::Embedded`; the `web` resource bundling was removed. The server binary keeps `WebAssets::Dir`.
- Cleartext: the webview loads `http://127.0.0.1:<port>`; Android release builds block cleartext by default, so the APK stays a `--debug` build until a network-security config allowing loopback is added.
- The desktop/phone app starts the node service (`Node::start`) and builds its router with the node attached, exactly like the server binary, so pairing, sync and the tunnel work there. The webview navigates only to `http://127.0.0.1:<port>` of the embedded server, pages of web ports open in a tab (some platforms ask the guard about frames too) and `about:blank` / `about:srcdoc` (`on_navigation`). Other web links open in the system browser via `tauri-plugin-opener` as new-window requests (`target=_blank`, `on_new_window`) or as links followed in Octo itself, which `ExternalLink` marks with a `#octo-outside` ending removed before the browser gets it; other navigations are blocked. The injected token script sets `window.__OCTO_TOKEN__` only when `location.origin` equals the server origin.
- `android.yml` runs on manual dispatch and as part of every release (version bump on `main`); not on every push or PR, to save CI minutes.

## Transfers in the background
- While files are on their way to the phone, `TransferService` (a `dataSync` foreground service with a wake lock) keeps the app at work with the screen off. Rust (`src/transfers.rs`) watches the node's transfers and decides what the notification says; `TransferPlugin.kt` shows it. No transfer, no service.
- The notification has the file, the progress and Cancel. A run that ends while the app is not on the screen leaves one that says so; Retry on a failed one opens the app and starts it again.
- Names of Private files are left out while the phone is locked, and always in the notification of the result.
- The notification permission is asked for once, with the first transfer. Refused, files still arrive.
- Limits: Android 15+ allows 6 h a day in the background (counted anew once the app is opened); swiping the app away from the recent apps ends it with its transfers; the list is in memory, so nothing goes on after a restart.

## Open with
- A file on the phone opens in another app: from its menu (Android asks which app every time), or by a tap when Octo has no preview for it (not an image, not UTF-8 text; the first 8 KB tell). An APK opens the installer; Android asks once to let Octo install apps.
- `POST /api/settings/files/open-with` `{space, path, share?: {id, fid}, choose}`; like every settings route it is never tunneled. `src/open_with.rs` calls `OpenPlugin.kt`, which grants the app read access to that one file through a `FileProvider` that is not exported.
- Public: the file itself, in the app's folder or in one chosen in Settings > Files.
- Private (and shared) files: only with "Open in other apps" on (Settings > Files, setting `open_private`, off by default, this device only); the server refuses it otherwise. The app gets a decrypted copy in Octo's own cache folder, which other apps cannot list. It is removed when the user is back in Octo, before the next one is made, and when Octo starts. What the other app keeps is out of Octo's hands.
