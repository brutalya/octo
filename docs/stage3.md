# Stage 3 — desktop app (Tauri v2)

Goal: one installable app per OS; no sidecar, no Python, no second process.

## Shape
- New crate `crates/octo-desktop` (Tauri v2). It embeds `octo-core` + the axum router from `octo-server` (move router construction into a lib target `octo-server::app(config) -> Router`, the bin stays a thin wrapper).
- On launch: bind axum to `127.0.0.1:0` (random port) inside the Tauri tokio runtime; webview loads `http://127.0.0.1:<port>/` — same web build, same API, zero frontend forks.
- Security: per-launch random 32-byte token. Server requires header `Authorization: Bearer <token>` on `/api/*` when a token is configured (server bin: optional `--token`; desktop: always). Webview gets the token via an initialization script (`window.__OCTO_TOKEN__`); web client sends it if present. Test: 401 without token.
- Shutdown: on app exit, ProcessRegistry kills all children; axum graceful shutdown.
- Single instance (`tauri-plugin-single-instance`): second launch focuses the window.
- Window: one window, remembers size/position; no tray for now.
- Data dir: the Tauri app data dir (identifier `com.octo.app`); the server binary uses the `directories` path (`octo`).
- CSP: strict (`default-src 'self' http://127.0.0.1:*; ...`), no remote assets.
- Icons: the Octo icon set in `crates/octo-desktop/icons`.

## Build / release
- `cargo tauri dev` for local dev (serves the built `web/dist`, no Vite dev server).
- GitHub Actions `release.yml` on a push to `main` that changes `crates/octo-desktop/tauri.conf.json` or `Cargo.toml` (or manual dispatch): checks both versions match, creates draft release `v<version>` (skipped if the tag exists), builds desktop with tauri-action (windows-latest NSIS `.exe`, ubuntu-22.04 `.AppImage`/`.deb`) and Android (calls `android.yml`), and the static headless `octo-server` for Linux x86_64 and aarch64 with `.sha256` files (job `server`, web UI inside), then publishes the release as latest. A manual dispatch on an already released version still builds and checks the `octo-server` binaries and uploads nothing.
- Updater: `tauri-plugin-updater` is registered only when `OCTO_UPDATER_PUBKEY` is set at build time; no endpoint is configured and the app does not check for updates yet. Release builds produce signed updater artifacts and `latest.json` when the repo secret `TAURI_SIGNING_PRIVATE_KEY` and the variable `OCTO_UPDATER_PUBKEY` are set; the one-time `cargo tauri signer generate` step is in README. Build must not fail when the secret is absent (updater artifacts skipped).
- CI (`ci.yml`) runs by changed paths: `rust-linux` (fmt, `clippy --workspace --all-targets`, `clippy -p octo-server --features web-ui`, tests, and a node install over a real sshd and systemd: the ignored test in `crates/octo-server/tests/ssh_node.rs`) covers the desktop crate on Linux; `rust-windows` runs only `cargo test --workspace --exclude octo-desktop`. The desktop crate is compiled for Windows by `release.yml`.
