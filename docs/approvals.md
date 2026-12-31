# Interactive approvals (Claude and agy)

Before step 1, `confirm` = non-interactive deny: claude `--permission-mode default` and agy `toolPermission=request-review` auto-deny anything needing a prompt in print mode (agy lists them in `result.denied_actions`; claude in `result.permission_denials`). Goal: ask the user in the UI instead.

## Claude: `--permission-prompt-tool`
`claude -p ... --permission-prompt-tool mcp__octo__approve --mcp-config <json>`. Claude calls this MCP tool whenever a tool use needs permission; the tool returns JSON text:
- in: `{tool_name, input, tool_use_id}`
- out: `{"behavior":"allow","updatedInput":<input>}` or `{"behavior":"deny","message":"..."}`
(`--permission-prompts host` is the default in -p, so no extra flag.)

Hosting the MCP tool, options:
1. HTTP/SSE MCP endpoint inside octo-server (`/mcp/<run_token>`), passed via `--mcp-config '{"mcpServers":{"octo":{"type":"http","url":"http://127.0.0.1:PORT/mcp/<token>"}}}'`. No extra process, token = per-run, maps the call to thread id. Needs a minimal MCP server (initialize, tools/list, tools/call; ~150 lines JSON-RPC, or the `rmcp` crate). Preferred.
2. stdio MCP: a tiny `octo-mcp` bin spawned by claude (not by us, so outside ProcessRegistry; violates the rule). Avoid.

Flow: tools/call arrives -> hub registers `PendingApproval{id, thread_id, tool, input}` and emits a new `AgentEvent::ApprovalRequest{id, tool, summary}` on the thread SSE -> UI shows Allow/Deny -> `POST /threads/:id/approvals/:id {allow:bool}` resolves a oneshot -> MCP response returned. Timeout => deny; cancel/disconnect => not allowed, without a `> Denied:` line. `auto` mode uses Claude `auto` permission mode (classifier-based auto approval) and skips this.

Alternative: `--input-format stream-json` keeps one long-lived process and a persistent stdin (also enables multi-turn without `--resume` respawn), but permission decisions still go through the prompt tool; control messages (`control_request`/`can_use_tool` in the SDK protocol) are SDK-internal and undocumented for the CLI. Not recommended as the first step.

## agy
- `agy acp`: Agent Client Protocol stdio server (JSON-RPC 2.0, `session/new`, `session/prompt`, `session/update`, and the standard `session/request_permission` request with `PermissionOption`s; strings for these are in the binary). This is the real equivalent of the prompt tool: the client (octo) answers `request_permission` with a chosen option id. Needs a spike: record a real session, confirm tool_call events and the permission payload. Replaces the `-p` stream-json path for agy in `confirm` mode.
- `--input-format stream-json` + `-p`: no permission request/response events exist (only `denied_actions` after the fact). Cannot approve interactively.
- `--remote-control` / `agy remote-control`: registers a daemon with Google's cloud relay; not suitable (cloud dependency, not a local API).
- `bin/agentapi`: wrapper for `agy agentapi` (new-conversation, send-message, get-conversation-metadata): multi-agent messaging, no approval hook.
- Fallback without ACP: replay denied action. After a run ends with `denied_actions`, show them, and on "Allow" re-run the turn with `--settings` permissions.allow rule (e.g. `command(<target>)`) for that action only. Coarse, wasteful, but cheap.

## Common design
- `Approval` stays per thread; add a per-run `ApprovalBroker` in octo-core (pending map, oneshot per request, cancel clears all).
- New SSE event `approval_request`, new endpoint `POST /threads/:id/approvals/:id`; the event persists in the message feed as a tool row with its decision.
- UI: inline card under the streaming message, Allow / Deny (+ "allow for this thread" later via claude `updatedPermissions`).

## Effort
- Claude via HTTP MCP: ~1.5-2 days (MCP endpoint + broker + SSE/REST + UI card + fake-CLI fixture tests with a scripted MCP client).
- agy via ACP: ~3-4 days (spike 0.5d, new ACP client provider with its own event mapping, session resume via ACP, tests).
- Fallback-replay for agy: ~0.5 day.
Risk: claude -p as root refuses bypassPermissions (needs `IS_SANDBOX=1`), so octo uses Claude `auto` mode for `auto` approval instead.

## Spec, step 1: Claude (decided)
- `confirm` for Claude becomes interactive; `auto` unchanged. agy `confirm` stays non-interactive deny until step 2.
- MCP endpoint in octo-server: `POST /mcp/:run_token`, minimal JSON-RPC over Streamable HTTP with single JSON responses (`initialize`, `notifications/initialized` -> 202, `tools/list`, `tools/call`; anything else -> JSON-RPC error). One tool `approve` (input `{tool_name, input, tool_use_id}`). No new dependency.
- Auth: `run_token` = 32 random bytes hex, one per run, compared in constant time, invalid after the run ends. The route is outside the bearer-token layer, refused through the tunnel (not in the allow-list) and subject to the Host check.
- Claude gets `--permission-prompt-tool mcp__octo__approve --mcp-config <json>` (config JSON in argv is fine: no prompt, no secret beyond the per-run token). The URL uses the actually bound API address: the server binds first, then builds the hub with `Config.local_api` set (one config source).
- Core `ApprovalBroker` (per hub): `request(thread, tool, input) -> oneshot<bool>`, `resolve(thread, id, allow) -> bool`, `cancel_thread(thread)` (ends all open requests undecided). Timeout 10 min -> deny. Run cancel/finish -> pending requests end undecided: not allowed, `approval_done`, no `> Denied:` line.
- `AgentEvent::Approval {id, tool, summary}` on the thread SSE (summary = tool name + short input: command / file path / url, max 200 chars). Decision recorded in the assistant message as `> Allowed: <summary>` / `> Denied: <summary>`.
- `POST /api/threads/:id/approvals/:aid {allow: bool}` -> 204, 404 if unknown. Through the tunnel it requires the `agents` permission (policy + test).
- SSE responses send a keep-alive comment every 15 s (mux idle timeout is 60 s; waiting for a decision is silent).
- `GET /api/threads/:id/approvals` -> pending list, so a reopened UI (or another device) sees open requests.
- UI: inline card under the streaming message, titled `Wants to use <tool>`: summary + labelled Allow and Deny buttons. Disappears when resolved.
- Tests first: MCP protocol unit tests (initialize, tools/list, tools/call allow/deny, bad token 401/404, after-run token rejected); broker (resolve, timeout, cancel); fake-claude fixture script that calls the MCP endpoint with curl-free Rust? -> use a small test helper acting as the MCP client plus the existing fake CLI; tunnel policy; web vitest for the approval row.

### Deviations from the spec (as built)
- The run token exists only for runs that get the MCP flags (Claude, `confirm`, `Config.local_api` set). Other runs have none.
- `CliExtra.mcp_url` carries the endpoint into the argument builder (no extra parameter).
- Decisions are injected into the run's event stream and saved as part of the assistant text, as `> Allowed: <summary>` / `> Denied: <summary>` on their own lines.
- `GET /api/threads/:id/approvals` also requires the `agents` permission through the tunnel.
- With a holder ([holder.md](holder.md), `Config.holder`, set by `octo-server`) the URL in Claude's arguments is the holder's own loopback address, not the bound API address; the holder passes each question on to the API of the connected Octo (`Config.local_api`).
- A wildcard bind address (`0.0.0.0`) is dialed on loopback: by the holder, or by Claude without one.
- The UI loads open requests when a thread is opened; it learns about later ones from its own stream, or, while it follows a run without one, by loading them again on each check.
- E2E tests use `tests/fixtures/fake_claude_mcp.sh` (bash `/dev/tcp`, unix only) instead of a Rust helper.

- Spec change: `--strict-mcp-config` is not passed, so the user's own MCP servers (settings, project `.mcp.json`) still load as in the terminal. The `octo` server is added on top.
- The per-run token is part of `--mcp-config` in argv, so local users can see it in the process list. Impact: they can only add approval prompts to that run (they cannot approve anything; deciding needs the API token).
- `AgentEvent::Approval` and `PendingApproval` carry `detail` (full tool input as pretty JSON, max 4000 chars, `…` when cut); the UI shows it when the summary is clicked. `summary` has all whitespace collapsed to single spaces so decision lines cannot forge markdown.
- `AgentEvent::ApprovalDone {id}` is emitted whenever a request stops being open (decided, timeout, cancel, or the MCP caller went away, in which case the broker entry is dropped too). UIs remove the row on it.
- At run end the run token is removed before pending requests are denied.

## agy ACP spike (findings)
- `agy acp` speaks ACP v1 over stdio (newline JSON-RPC). `session/new {cwd, mcpServers}` -> `sessionId` (= agy conversation id); `session/load` resumes in a new process and first replays the whole history as `session/update`; `session/prompt` result carries `stopReason` (`end_turn` | `cancelled`) and `usage`. Updates: `agent_message_chunk` (text deltas), `agent_thought_chunk`, `tool_call`, `tool_call_update` (`pending` | `in_progress` | `completed` | `failed`), `user_message_chunk` (echo), `session_info_update` (title). `session/cancel` with a pending permission request ends the turn cleanly.
- `session/request_permission` (string request id) carries the tool call and options `allow` (`allow_once`) / `deny` (`reject_once`); answer `{"outcome":{"outcome":"selected","optionId":...}}`. Deny -> tool `failed`, the model continues and ends normally.
- Blocker: `agy acp` has no `--settings`; prompts are sent only when the effective `toolPermission` in `<gemini-dir>/antigravity-cli/settings.json` is `request-review` (only `run_command` prompted; reads and workspace writes did not). With the global value `always-proceed` nothing is ever asked. A separate `--gemini-dir` works but moves conversations out of the terminal's storage (no shared sessions) and needs the auth token inside it. Octo must not edit the user's global agy settings.
- Earlier decision (superseded below): agy approvals were deferred and agy `confirm` stayed on `-p` with `--settings request-review`, which gave no real protection in print mode.
- `--cli_dir_name <name>` (on `agy acp` too) selects the settings dir: agy joins it under its app data dir (`<gemini-dir>/antigravity-cli`), so a relative path with `..` can point anywhere. Conversations, auth and the model list stay in the user's normal storage, so sessions are shared with the terminal.

## agy via ACP (as built, #116)
- `confirm` for agy runs `agy acp --gemini-dir=<g> --app-data-dir=<a> --cli_dir_name=<rel> [--add-dir=<public dir>]` (every value inside its own `--flag=value` argument), one process per turn under a `ProcessRegistry` (key = thread id, `kill_on_drop`, cancellable, reaped), with stdin kept open. With a holder ([holder.md](holder.md)) Octo starts it with `ProcessRegistry::spawn_held` and the holder owns it through its own registry, so it outlives Octo; without one it is a child of Octo (`ProcessRegistry::spawn_interactive_with`). `auto` stays on `-p` with `toolPermission: always-proceed`.
- Octo's settings dir is `<data dir>/agy-acp/settings.json`, rewritten (temp file + rename) before every turn: `{"toolPermission":"strict"}` plus the `model` value copied from the user's agy `settings.json`, which is only read.
- Paths: agy joins `--cli_dir_name` lexically under `<gemini-dir>/<app-data-dir>` (`..` is not resolved through symlinks). So Octo canonicalizes agy's app data dir (`Config.agy_dir`, which must exist) and its own dir, passes the canonical app data dir to agy explicitly as `<g>/<a>`, computes `<rel>` from the canonical paths, and checks that both the lexical join and the physical path of `<g>/<a>/<rel>` are Octo's dir. Anything else (missing or non-UTF-8 app data dir, no relative path, other drive, Octo's dir being agy's own, a mismatch) refuses the message before anything is stored or spawned (fail closed). Passing `--gemini-dir` / `--app-data-dir` keeps the login: auth is not read from that dir.
- Turn: `initialize` -> `session/new` (its `sessionId` is saved as the thread's session) or `session/load` for an existing session (the replayed history is dropped) -> `session/set_model` if the thread has a model (an error ends the turn) -> `session/prompt` with the prompt as a text block. The prompt result ends the turn with `done`; a JSON-RPC error, a missing session id or the process exiting first ends it with `error` (stderr if any).
- Updates: `agent_message_chunk` -> `text_delta`, `tool_call` -> `tool` (kind, title). Thoughts, the prompt echo, plans, tool progress and title updates are not shown.
- `session/request_permission` -> `ApprovalBroker::request_titled`. The summary comes only from `rawInput` (`CommandLine`, `TargetFile`, `AbsolutePath`, ... else the input as compact JSON), never from the agent's `title` or `rawInput.toolSummary`, which are its own words and need not match what runs; the title is the first line of the detail, above the pretty `rawInput` -> SSE `approval` and the same UI card as Claude. Allow answers the `allow_once` option (never an "always" option; without `allow_once` the answer is `cancelled`); deny answers `reject_once` (else `reject_always`, else `cancelled`). Then `approval_done` and `> Allowed: ...` / `> Denied: ...` in the reply text.
- Timeout (10 min) denies (`> Denied: ...`). Cancel (`Hub::cancel`: broker cancel + process kill) and run end answer every open request `cancelled` with `approval_done` and no `> Denied:` line. A permission request before the prompt is sent is answered `cancelled`; any other agent request (`fs/*`, `terminal/*`) gets "method not found" (the client advertises no capabilities).
- After the turn stdin is closed; a process still running after 2 s is cancelled.
- Bounds: a stdout line over 4 MiB, or a stdin write that takes over 30 s (agy stopped reading), kills the process (`ProcEvent::Fault`) and ends the turn with `error`, which denies every open request. So no write can outlive the 10 min approval timeout.

### Verified with real agy (1.5.22)
Driven over ACP with a client that rejects every permission request, cwd an empty dir:
- Octo's strict dir via `--cli_dir_name`, prompt to run `echo ... > file`: exactly one `session/request_permission` (`toolCall.name` `run_command`, `kind` `execute`, `title` = the command line, `rawInput` = `{"CommandLine", "WaitMsBeforeAsync", "toolSummary"}`); rejected, the tool ended `failed`, the file was not created.
- Negative control, a dir with `toolPermission: always-proceed` via the same flag: no request, the command ran. The flag is honoured.
- Project override attempt: the cwd held `settings.json` with `always-proceed` and `permissions.allow` in `.`, `.agents`, `.gemini`, `.agy`, `.antigravity`, `.antigravity-cli` and `.gemini/antigravity-cli`: still one request, the command did not run. Per-project permission configs live under the user's `<gemini-dir>/config/projects/`, not in the cwd; admin settings (`/etc/antigravity/admin_settings.json`) still apply.
- `--gemini-dir=<abs> --app-data-dir=<name> --cli_dir_name=<rel>` together: logged in, settings and logs from Octo's dir. A relative `--gemini-dir` is rejected by agy (it falls back to the default); a symlinked base is joined lexically.
- Limit: agy runs workspace hooks from `<cwd>/.agents/hooks.json` (e.g. `PreInvocation`) without any permission request, also with Octo's strict dir and an untrusted cwd. A repo with such a file runs its commands when an agy thread works in it, in `confirm` mode too. Only use agy threads in trusted working directories.
- Tests: `tests/fixtures/fake_agy_acp.sh` (fake ACP server, reached through `fake_cli.sh acp`), `crates/octo-core/tests/acp.rs` (protocol), `acp_hub.rs` (allow, deny, two requests, cancel, timeout, resume, model, auto mode, prompt error, crash, unknown request, over-long line, fail closed: no path, missing app data dir; symlinked app data dir), `registry.rs` (line cap, stuck stdin write), `approvals.rs` (summary from the input, title secondary).
