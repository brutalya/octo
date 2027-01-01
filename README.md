# Octo

AI interaction hub: Claude Code / agy CLI, Ollama, OpenRouter, any OpenAI-compatible API. Private / Public spaces.

## Download

[Latest release](../../releases/latest):

| Platform | File |
|---|---|
| Windows | `Octo_<version>_x64-setup.exe` |
| Linux | `.AppImage`, `.deb` |
| Android (arm64) | `octo-<version>-arm64-debug.apk` |
| Linux server, web UI in the browser (x86_64, aarch64) | `octo-server-linux-<arch>` and its `.sha256` ([deploy](docs/deploy.md#headless-binary)) |
| Server / relay | Docker images `ghcr.io/<owner>/<repo>-node`, `-relay` ([deploy](docs/deploy.md)) |

Android: copy the APK to the phone, allow installing from unknown sources for your file manager/browser, open it. It is a debug build signed with one fixed key, so a new APK installs over the old one and keeps its data (APKs before 0.2.8 had a random key each: uninstall those once).

## Prerequisites (from source)

- Rust (rustup): https://rustup.rs
- Node 22+
- Optional: Claude Code (`claude`), `agy` CLI, Ollama. The CLIs are found in PATH or `~/.local/bin`; otherwise pass `--claude-bin` / `--agy-bin` to `octo-server`.
- Optional: OpenAI-compatible APIs (llama.cpp, LM Studio, vLLM, Ollama's `/v1`, cloud ones), added in Settings > Models: name, address, key, model. The model gets the chat and nothing else, plus what is turned on under Tools in the chat: Products, records in the folder `Products` of the chat's space, with Ask, Auto or Off for each action. Private chats may use one only at `localhost` or a local IP address; Octo goes there without a proxy and follows no redirects. What such a server passes on by itself Octo cannot see.

## Run (dev)

Linux / macOS:

    scripts/dev.sh

Windows (PowerShell):

    scripts\dev.ps1

Starts the server (127.0.0.1:7878) and Vite (http://localhost:5173).

## Production-like (headless server with web UI)

    cd web && npm ci && npm run build
    cd .. && cargo run --release -p octo-server

Open http://127.0.0.1:7878. `web/dist` is built locally and is not in git. Flags: [docs/deploy.md](docs/deploy.md#flags). File sizes are limited only by free disk space: [docs/deploy.md](docs/deploy.md#limits).

## Checks

    cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
    cd web && npm run lint && npm test && npm run build

Some tests use shell fake CLIs and run on unix only.

Multi-device checks (pairing, presence, access, files, UI on reload) follow `docs/testplan.md` on a local sandbox: `scripts/sandbox.sh up <dir> [nodes] [base_port]` starts a private relay and N nodes on loopback with the fake agent CLI.

## Workflow

- `main` is production. Every change (feature, fix, issue) gets its own branch from `main` (`feat/...`, `fix/...`, `docs/...`, `ci/...`), is checked there and merged through a pull request. No direct pushes to `main`.
- CI (`ci.yml`) runs only what a change touches: Rust jobs (Linux: fmt, clippy, tests; Windows: tests) for `crates/`, `Cargo.*`, `.cargo/`; web jobs for `web/`. Docs-only changes run no tests. `ci-ok` is the single status to require.
- Docker images (`docker.yml`) are rebuilt on merges to `main` that change code or deploy files.

## Releases

Bump the version in `crates/octo-desktop/tauri.conf.json` and `crates/octo-desktop/Cargo.toml` in a pull request. When it is merged, `release.yml` tags `v<version>` and publishes a release with the Windows, Linux and Android builds and the headless `octo-server` for Linux. Merges without a version change publish nothing.

The desktop app updates itself from the latest release (see `docs/updates.md`). Updater signing key (one time; without it releases build without updater artifacts and the app does not look for updates). Installed apps accept only updates signed with the key they were built with, so never lose or replace it:

```
cargo tauri signer generate -w ~/.tauri/octo.key
```

Add the private key as repo secret `TAURI_SIGNING_PRIVATE_KEY` (and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` if set), and the public key as repo variable `OCTO_UPDATER_PUBKEY`.

## Desktop (build locally)

Tauri v2 app (`crates/octo-desktop`): embeds the server on a random loopback port with a per-launch token. A bundle also contains `octo-holder`, which keeps the agents at work while the app is updated (`docs/holder.md`).

Linux also needs `libwebkit2gtk-4.1-dev libgtk-3-dev libayatana-appindicator3-dev librsvg2-dev libssl-dev build-essential pkg-config`:

```
cargo install tauri-cli --version "^2" --locked
(cd web && npm ci && npm run build)   # the app embeds web/dist; rebuild after web changes
cd crates/octo-desktop
cargo tauri dev      # opens the window
./bundle-holder.sh && cargo tauri build --config bundle.conf.json    # installer in target/release/bundle
```

## Android (build)

Built only in CI; no Android SDK is needed locally. The `gen/android` project is not committed, CI generates it with `cargo tauri android init` and then replaces its `MainActivity.kt` with `crates/octo-desktop/android/MainActivity.kt` (pads the WebView by the system bars and keyboard; Android 15+ draws apps edge to edge) and its launcher icons with `crates/octo-desktop/android/res`, and adds `crates/octo-desktop/android/FolderPlugin.kt` (folder picker for Settings > Files, called from `src/folders.rs`) with the `MANAGE_EXTERNAL_STORAGE` and `WRITE_EXTERNAL_STORAGE` (Android 10 and below) permissions, and `TransferPlugin.kt` with `TransferService.kt` (file transfers in the background, called from `src/transfers.rs`) with the foreground service, notification and wake lock permissions, and `OpenPlugin.kt` (Open with, called from `src/open_with.rs`) with its `FileProvider` and the `REQUEST_INSTALL_PACKAGES` permission. `android.yml` can also be run by hand (Actions → Android → Run workflow); the APK is then a run artifact. Signing: the repo secret `ANDROID_DEBUG_KEYSTORE_BASE64` (base64 of a PKCS12 keystore, alias `androiddebugkey`, store and key password `android`) is passed to Gradle as the injected signing config (`gen/android/gradle.properties`), and CI checks the APK is signed with it; releases fail without it. Keep a copy of the keystore offline: losing or changing it means one uninstall, which wipes the app's data on the phone.

## Deploy

Docker relay/node behind Nginx Proxy Manager, systemd alternative: [docs/deploy.md](docs/deploy.md).

Quick start (relay):

    docker login ghcr.io
    cp deploy/relay/docker-compose.yml . && $EDITOR docker-compose.yml   # set image and domain; AUTO_UPDATE on or off
    docker compose up -d
    # NPM: host relay.example.com -> octo-relay:7443, Websockets ON, SSL
    curl https://relay.example.com/healthz
    docker compose logs octo-relay | grep "relay code"
    # paste the code into Octo: Settings, Network, Create a network (first device)
    # other devices: Add device on the first one, Join a network on the new one

## Security

- The relay sees: node IPs, `network_id` (a hash, not a key), node ids, frame sizes and timing. It does not see: content (Noise IK end to end), keys, names, request streams.
- The relay holds no keys; a malicious relay can only cut the connection. Put it behind a TLS proxy (`wss://`) to protect metadata.
- The deployed relay is private: only nodes with its secret (`?key=` in the relay URL) can connect, so strangers cannot use it to link their own devices. The secret is not an Octo network key; pairing still needs a one-time code and SAS confirmation.
- Keys: `network_key` (membership and routing, held by every node) and the master key of Private (from the recovery phrase, held by devices with Private access), which seals Private on storage devices.
- Private access of a device is on or off (Settings, Network): without it a device gets public data only; with it (`full`) it may read private threads and `/files/private`, shares the one Private list; a full device that manages others can also use this device's SSH servers and their terminals, see [docs/devices.md](docs/devices.md). A new device has no access by default; the host gives it with the "Mine" switch when confirming the SAS. Trust is network-wide: a change or removal on one full device applies on every full device, and a removed device is told.
- Private storage (on the device's page) is apart from access: the device holds all Private files, sealed; without access it has no key and sees no names. Changing access or turning storage off deletes nothing stored; "Delete stored files..." does, and names what only that device has. See [docs/files.md](docs/files.md).
- Policy is enforced on the target node before the request is handled; the thread list is filtered for `public`, private threads, files and attachments return 403.
- Files: Public and Private are one list each, for all devices of the network and for all devices with Private access. A device has the content or gets it on request, straight from a device that has it, with progress and cancel in the panel; the browser relays nothing. A change makes a new version and the earlier one is kept for a period (30 days by default); only Delete everywhere deletes. With auto-sync on (`PATCH /api/settings {public_sync: true}` or `{private_sync: true}`, off by default, per device) a device gets every file of that space by itself, but those removed from it; while files do not fit on the disk, the list says so. The rules: [docs/files.md](docs/files.md).
- Public folder: `<data>/public` by default. Settings > Files moves it to `<folder>/octo/public` in a folder you pick (desktop: native picker; Android: system folder picker, needs "all files access"; browser: a path on the server). Refused: relative paths, links, system folders, Octo's data folder, folders nested with the current Public folder, unwritable folders. "Leave files" switches at once and leaves the old files where they are; "Move files" moves them first (rename, or copy, fsync, hash check and delete across disks; name clashes become `name (2)`; links are not followed), then switches and points threads that worked inside the old folder at the same place in the new one (a Claude thread's session is copied to its new project folder so it can resume). While files move, Public uploads, transfers into Public, new folders, renames, deletes, new turns in Public threads and Public auto-sync are refused with "Public folder is moving" (409); auto-sync resumes with its next round. The setting (`files_root` in `settings.json`) switches only after every file is moved: an interrupted or failed move stays on the old folder, files already moved stay in the new one, and choosing that folder again moves the rest. If the chosen folder is missing at start (an unplugged disk), Octo uses `<data>/public` until it is back and creates nothing; if it goes missing while Octo runs, Public files answer "Public folder is not available" (409) and auto-sync stops until it is back. Private files always stay encrypted in the data folder.
- A device whose access is taken, or that is removed, gets no more of Private. Files it already holds stay with it.
