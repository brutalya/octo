# Prototype 0

Goal: prove Rust core is viable. Chat with Claude Code and Antigravity CLI from a web UI, streamed, persisted in SQLite, cancellable.

## Layout
```
Cargo.toml              workspace
crates/octo-core        lib: config, storage, providers, process registry, policy
crates/octo-server      bin: axum HTTP on 127.0.0.1:7878, serves web/dist in release
web/                    Vite + React 19 + TS + Tailwind (base taken from old tasktree frontend)
tests/fixtures/         fake CLI scripts emitting recorded stream-json
```
Later `octo-core` is embedded directly in Tauri (no sidecar).

## Data
Data dir: `directories::ProjectDirs::from("", "", "octo")` data dir, overridable by `--data-dir`. DB: `octo.db`.

```sql
threads(id TEXT PK, title TEXT, provider TEXT, space TEXT CHECK(space IN('private','public')),
        external_session_id TEXT, created_at INTEGER, updated_at INTEGER)
messages(id TEXT PK, thread_id TEXT FK, role TEXT CHECK(role IN('user','assistant','error')),
         content TEXT, created_at INTEGER)
```
Migrations: embedded SQL, `PRAGMA user_version`.

## Providers
`enum ProviderKind { Claude, Antigravity }` (Ollama/OpenRouter next). Each provider:
- `detect() -> ProviderStatus { installed, version }` (binary in PATH; path configurable)
- `is_local() -> bool` (both CLIs: false)
- `run(prompt, external_session_id: Option) -> stream of AgentEvent`

```rust
enum AgentEvent { Session{id}, TextDelta{text}, Tool{name, summary}, Done, Error{message} }
```
- Claude: `claude -p --output-format stream-json --verbose --include-partial-messages` + `--session-id <uuid>` for new threads (we generate the uuid) or `--resume <id>`. Prompt on stdin.
- Antigravity: `agy -p --output-format stream-json` + `--conversation <id>` when resuming; session id taken from stream. Prompt on stdin (verify; if unsupported, document and use the least-bad alternative).
- Parsing is a pure function `parse_line(&str) -> Vec<AgentEvent>` per provider, unit-tested against recorded fixture lines in `tests/fixtures/`. Record fixtures from one real short call each.

## Policy
`fn check_provider(space, provider) -> Result<(), PolicyError>`: private + non-local => error. Enforced in `send_message` before spawn.

## HTTP API (JSON, prefix /api)
| Method | Path | Body / Result |
|---|---|---|
| GET | /providers | `[{kind, installed, version, is_local}]` |
| GET | /threads | `[Thread]` newest first |
| POST | /threads | `{provider, space}` -> `Thread` |
| DELETE | /threads/:id | 204 |
| GET | /threads/:id/messages | `[Message]` |
| POST | /threads/:id/messages | `{content}` -> `text/event-stream` of `AgentEvent` (JSON per `data:`), event names = variant in snake_case |
| POST | /threads/:id/cancel | 204 once the run is over and its partial reply is stored (10 s at most); kills the running process |
| GET | /threads/:id/run | `{running}`; the run outlives its stream, so a client that lost it polls here until it ends (404 for an unknown thread) |
| GET | /threads/:id/context | Claude threads only (400 otherwise): `{model, categories: [{name, tokens, percent}]}` from Claude Code's `/context` on the thread's session, run as `claude -p --resume <session> --no-session-persistence --output-format stream-json --verbose` with `/context` on stdin (nothing is written to the transcript; deferred tools are left out). Empty before the first turn or when the CLI gives no table; 409 while a turn runs. Through the tunnel it needs the `agents` permission. The web context panel shows it as a 20 x 5 grid (one cell per percent) with a legend |

Thread: `{id, title, provider, space, created_at, updated_at}`. Message: `{id, thread_id, role, content, created_at}`. Title = first 60 chars of first user message. On Done/Error the assistant (or error) message is persisted. One run per thread at a time (409 otherwise).
TS types generated with `ts-rs` into `web/src/api/types/`.

## Web UI
- Left: thread list, one New chat button opening a dialog: device (when there are several), installed providers, space choice (private/public).
- Center: message feed (markdown), input at bottom, stop button while streaming.
- Dark theme by default; reuse token/theme approach from old `frontend/src/index.css` + `tailwind.config.js` (drop vogue palette).
- Dev: Vite proxy `/api` -> `127.0.0.1:7878`.

## Done when
`cargo test` + `npm test` green; manual: create Claude thread, send, see streamed answer, reload page, history persists, follow-up message resumes same session, cancel kills process (no orphan in `ps`).

## Deviations
- Antigravity (`agy` 1.4.12): `-p` requires a value, so plain stdin does not work. We run `agy -p "" --input-format stream-json --output-format stream-json [--conversation <id>]` and write one NDJSON line `{"event":"user","message":{"content":"<prompt>"}}` to stdin. The prompt is still never in argv. Session id comes from the `init` event (`conversation_id`).
- agy in print mode reports `permission_mode: always-proceed` (tools are auto-approved); we do not pass any bypass flag, this is its default. Tool steps for agy are not yet recorded in fixtures; any non-text step is reported as `Tool{name: step_type}` when DONE.
- Claude session id is taken from the stream (`system/init`) for new and resumed threads; the generated `--session-id` uuid equals it. Stored on first `Session` event, so a failed first run does not poison `--resume`.
- Policy is enforced both in `create_thread` (POST /threads returns 403 for private + non-local) and in `send_message`.
- `Thread.external_session_id` is not serialized to the API/TS types.
- On cancel the partial assistant text is persisted; no `done` event is sent.
- ts-rs output dir is set in `.cargo/config.toml` (`TS_RS_EXPORT_DIR`); types are written to `web/src/api/types/` on `cargo test`.
- Extra server flags: `--addr`, `--web-dir` (default: the web UI inside the release binary, else `./web/dist` if it exists; an explicit path that is not a directory is a startup error). `scripts/dev.sh` runs server + vite, `--claude-bin`, `--agy-bin`.
- Approval mode (`auto` | `confirm`, default `confirm`) is stored per thread (migration 2) and set via `POST /threads {approval}` / `PATCH /threads/:id {approval?, model?, effort?}`: `model` present (also `null`, the CLI default) sets the model and its effort; `effort` without `model` is invalid (`effort needs a model`). Claude: `--permission-mode auto` (Claude auto mode: classifier-based auto approval) / `default`. agy: `auto` runs `-p` with `--settings '{"toolPermission":"always-proceed"}'`; `confirm` runs `agy acp` with Octo's own `toolPermission: strict` settings dir and asks in the UI (see `docs/approvals.md`). Note: bypassPermissions is not used because claude refuses it when run as root (unless `IS_SANDBOX=1`).
