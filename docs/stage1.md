# Stage 1 — local models, OpenRouter, spaces, files

## Providers
Add HTTP providers next to CLI ones. `ProviderKind { Claude, Antigravity, Ollama, OpenRouter }`.
- **Ollama** (`is_local = true`): native API `POST {base}/api/chat` stream NDJSON; models from `GET /api/tags`. Base default `http://127.0.0.1:11434`. Detect = tags reachable within 1s.
- **OpenRouter** (`is_local = false`): `POST https://openrouter.ai/api/v1/chat/completions` stream SSE; models from `GET /api/v1/models`. Installed = API key configured.
- HTTP providers are stateless: core sends full thread history (user/assistant messages) each turn. Token economy: cap history by configurable char budget (default 24k chars), oldest dropped first; pure fn, tested.
- Thread gets `model TEXT NULL` (migration). Required for HTTP providers; CLI providers use their own default unless set.
- `GET /providers/:kind/models` -> `[{id, name, efforts}]`; `efforts` are among `low|medium|high|xhigh|max`, empty when the model has none.
- Tests: parse functions on recorded/handwritten NDJSON & SSE samples; axum test spins a fake Ollama/OpenRouter server (wiremock-style via axum on random port).

## Settings
`settings.json` in data dir, file mode 0600, owned by `octo-core::config`. Fields: `ollama_url`, `openrouter_api_key`, `history_char_budget`. API: `GET /settings` (key masked: `"sk-...abcd"`), `PATCH /settings`. Key never returned in full, never logged.

## Spaces
- Policy unchanged: private => local providers only (Ollama, an OpenAI-compatible API); an HTTP provider is local only if its address is `localhost` or a local IP. Enforced at create, send, and attach.
- Public space dir: `<data>/public/` — plain files. CLI agents in public threads get it as working dir context (`claude --add-dir`, `agy --add-dir`).
- Private space dir: `<data>/private/` — encrypted at rest. XChaCha20-Poly1305 (`chacha20poly1305` crate), random 24-byte nonce per file, file = nonce||ciphertext. Key: 32 random bytes in `<data>/keys/private.key` (0600), created on first use. (Passphrase / OS keyring later.) File names inside private dir are encrypted too: store an encrypted index `index.bin` (JSON tree of `{id, path, size, created_at}`), blobs named by random id.
- Never decrypt to disk. Decrypt in memory only when serving to the UI or attaching to a local-model prompt.

## Files API
| Method | Path | Notes |
|---|---|---|
| GET | /files/:space | tree `[{path, kind: file|dir, size, modified}]` |
| POST | /files/:space?path=dir/ | multipart upload, streamed (no size cap; 507 `insufficient_space` when it does not fit) |
| GET | /files/:space/content?path= | download, streamed with `Content-Length` (decrypted for private) |
| GET | /files/:space/free | `{free}`: bytes a new file may take (free disk space less a 256 MiB margin) |
| POST | /files/:space/dir?path= | mkdir |
| PATCH | /files/:space?path= | `{new_path}` rename/move |
| DELETE | /files/:space?path= | file or empty dir |
Path validation: relative, no `..`, no absolute, normalized — pure fn with tests (traversal attempts).

## Attachments
`POST /threads/:id/messages` body `{content, attachments?: [{space, path}]}`. Attachment space must equal thread space (policy). Text files (utf-8, <=200 KB) are inlined into the prompt as fenced blocks with the path as header; images and PDFs: see `docs/stage6.md`; other types rejected with 415. Message stores attachment refs (`attachments TEXT JSON`).

## Web
- Right side panel, collapsible: file tree with two tabs `Private` / `Public` (VS Code-like: tree, drag-drop upload, click = preview). Public is one tree of every device's files, the same whichever device is open in the sidebar for chats; "here" is the device serving the UI (Get, Upload and Auto-sync act on it), the header is just `Public`. Private is one tree of the devices with Private access, with the same menus; "Move to Private" is for Public files only. Files only on other devices are dimmed and name them. Menus: New folder, Upload here, Get on <device> / Get all on <device>, Attach to chat, Rename, Move to folder, Move to Private (Public files), Previous versions, Remove from <device>, Delete everywhere and, on the root, Auto-sync and Recently deleted ([files.md](files.md)). Active tab follows the active thread's space by default.
- Files, other devices: a device is allowed (listed) or gone (unpaired / not in the node list: its entries and cache are dropped); reachability only decorates. While a device has not answered, its last known entries show dimmed with a small spinner (no error); get / open / rename / move / delete that need it show `<device> is offline` (`Connecting to <device>` meanwhile) instead of acting, and its fresh list then replaces the cached one (remote deletions disappear). For Public this is only about devices with an older Octo: the others follow by themselves, so an action never waits for them. A file on several devices is one row; actions use a holder that answered. After 3 misses in a row the panel shows `<device> is offline` with Reconnect, and `Connecting to <device>` while it is tried (the panel keeps retrying). Cache: only the Public index (path, kind, size, modified per device id) is kept in browser `localStorage` (`octo.files.cache`); the Private index is never persisted and lives in memory for the session.
- Attach: the paperclip opens the system file chooser; chosen (or dropped, pasted) files are uploaded to `Attachments/<YYYY-MM-DD> <chat title>` in the chat's space. Files already in the space: drag one from the tree into the input, or Attach to chat in the Files panel (checkboxes or menu), shown as one "N files from Files" chip. A chat takes any file of its space: the device it runs on fetches it first. Private files need a device with Private access. Chips above input.
- New chat button in the sidebar -> New chat dialog: Device picker (when there are several devices to choose from: this one, the open one and those that let this one run agents), assistant cards (installed providers), for Ollama and OpenRouter a searchable model list (each API from Settings is a card of its own, under its name, with its own model), space choice (Private disabled unless the provider is local), for CLI providers an "Ask before running commands" checkbox (off = approval `auto`).
- Settings: labelled Settings button at bottom of sidebar -> full-screen page with sections Models (Ollama URL + Check, OpenRouter key + Check, showing models count; OpenAI-compatible APIs and Add an API: name, address, key, model, with Test, Save, Remove) and Network (Join or Create a network when the device is in none; otherwise the network, this device, the members (a tap opens the device's page, where its permissions are set), Add device (the same dialog as in the sidebar), and a menu with Rename network, Relay and Leave network), then Files (the Public folder, how long versions and deleted files are kept, Private files) and, in a desktop release build that can look for updates, Updates ([updates.md](updates.md)).
- Device name: until the user has chosen one (`node_name` unset, stored on the node), every browser opens with a centered prompt, one field prefilled with `suggested_name` from `GET /api/settings` (host name; `Android device` / `This device` plus the short device id when the host name says nothing) and Save (Enter submits; 1-64 characters, no control characters, shown inline). The name is editable at the top of Settings, Network; Join, Create and Add device stay disabled while no name is chosen. A rename is sent to every member of the network (at once, or when its session opens).
- Thread list label: provider + model short name, muted; a chat on an API shows only its model.

## Deviations
- `ProviderKind` serializes as `"openrouter"` (not serde's default `open_router`), matching the DB value and the TS type.
- `GET /files/:space` returns a flat list ordered component-wise (a dir is followed by its children), not a nested tree; the client builds the tree. Entries carry `modified` (unix ms). The private `index.bin` additionally stores `kind` and `modified`.
- Private blobs are bound to their id as AEAD associated data (and `index.bin` to a fixed tag), so blobs cannot be swapped between files undetected. Key/dirs: `<data>/keys/private.key` is created on first private access, not at startup.
- Upload (`POST /files/:space?path=dir/`): each multipart file part is stored at `dir/<filename>`; the filename may itself contain `/` subpaths (validated). An existing file is overwritten (in Public the one before stays as an earlier version); rename onto an existing path is 409; deleting a non-empty dir is 409. Parent dirs are created implicitly. Each part is streamed to a temp file next to the target (fsynced, then renamed), so memory stays bounded and a cut upload leaves nothing. A request whose `Content-Length` would leave less than 256 MiB free is refused up front with 507 `{error, code: "insufficient_space", needed, free}`.
- Public store never follows or lists symlinks; any symlink component in a requested path is rejected.
- Downloads are served as `application/octet-stream` with `nosniff` and `CSP: sandbox` so user files cannot run script in the app origin.
- Attachments are inlined only into the turn that carries them; earlier turns are re-sent as their plain message text (token economy). The stored message keeps `attachments` refs, the `content` stays the user's text.
- CLI providers: `--model` is passed when the thread has a model. A thread may also store an effort (`threads.effort`, migration): Claude gets `--effort <level>`; agy has no effort flag, so the effort is appended to the model id (`<model>-<effort>`) and agy's default model takes no effort. `--add-dir <data>/public` is passed only for public threads (both CLIs accept it; verified via `--help`, not run against the real services). Private threads never use CLI providers.
- OpenRouter streams that close without `[DONE]` are completed with `done` only after a `finish_reason` was seen; otherwise (and for an interrupted connection) the result is `error`. HTTP streams are cut with `error` after 120 s without data, and a line over 8 MB is an error. Ollama `done:true` lines may carry text, which is emitted first.
- A run is released (thread no longer busy) before the SSE stream closes, so a client may send the next message right after `done`.
- Upstream failures of `GET /providers/:kind/models` are `502`. CLI kinds: Claude returns its aliases `opus`, `sonnet`, `haiku`, `fable`, each with all efforts; agy runs `agy models` and parses `<id>\t<name>` lines, folding ids ending in `-<effort>` into one model with those efforts (empty list if the command fails). A non-empty CLI list is cached for 10 minutes. `openrouter_base` is a `Config` field (tests point it at a fake server), not a user setting.
- Settings: keys shorter than 12 chars are masked as `...`. `PATCH` validates the whole body before applying; `openrouter_api_key: ""` clears the key.
- File I/O in handlers (and attachment reads) runs in `tokio::task::spawn_blocking`.
- Ollama counts as local only if `ollama_url` has a loopback host (127.0.0.0/8, `::1`, `localhost`) or a private/link-local IP literal (10/8, 172.16/12, 192.168/16, 169.254/16, fc00::/7, fe80::/10); any other host makes private threads refuse it (policy error at create and send). `ollama_url` and `relay_url` are parsed as URLs (scheme, host, no credentials).
- Stored enum values (space, provider, role, approval, origin) and a newer database `user_version` are errors, never defaulted.
- The user message is stored before the provider is spawned; if the start fails it is removed again. A cancel that arrives between registering a run and the spawn is applied right after the spawn.
