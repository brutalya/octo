# Agents outlive Octo

An update, a restart or a crash of Octo does not stop the agents of its chats. Used by `octo-server` and the desktop app.

## How
- Each run of a CLI agent (Claude Code, Antigravity) gets a process of its own, the holder (`octo-server hold <run folder>`; for the desktop app the program `octo-holder <run folder>`; crate `octo-holder`; the protocol and Octo's side are `octo-core::held`). It owns the agent through a `ProcessRegistry`, in its own session.
- `<data dir>/runs/<id>/` (0700, files 0600): `run.json` (what Octo needs to take the run over; the run is over once it is gone), `holder.json` (port and key), `log.jsonl` (what the agent said, what it was told, how it ended). The folder is removed when the reply is stored.
- Octo and the holder talk JSON lines over loopback TCP. Both prove that they know the key; the key itself is never sent. A new connection replaces the one before.
- Claude's permission questions go to an address of the holder, which passes them on to the API of the connected Octo. A question that is open while Octo is replaced is asked again of the next Octo. Antigravity asks over its stdin and stdout: the next Octo goes through the log again, without repeating what was written or answered.
- The command line, the first input and the answers reach the holder over its stdin and the connection, never through its arguments.

## The desktop app
`octo-holder` is in the bundle, next to the app. At start the app copies it to `<data dir>/holder/octo-agents-<hash>` and uses the copy: Windows cannot replace a running program, and the files of an AppImage are gone when it is closed. Copies of other versions are removed when they are not in use. A build without `octo-holder` next to it (`cargo tauri dev`) ends its agents with the app; `cargo build -p octo-holder` puts it there.

## When Octo ends
- `Hub::hand_over`: lets the agents go on and starts no new runs. Refused while a reply from Ollama, OpenRouter or another API comes, since only this Octo can receive it. `Hub::take_back` undoes it.
- `Hub::take_over`: at start, before the API answers. Finds the runs of the last Octo, also those that ended meanwhile.
- `Hub::end` (Ctrl-C, SIGTERM, the desktop app is closed): stops the agents and stores what they said.
- Octo killed: the agents go on, the next start takes them over.

## When the agent ends
- On its own, or when the chat is stopped (SIGTERM, 2 s, SIGKILL for its process group).
- After an hour without any Octo, or with its holder on SIGTERM. The chat then shows "The agent stopped before it finished." with a button to go on; the same when the holder is gone.

## Limits
- systemd and Docker end every process of a service or container, holders included. A node installed over SSH therefore still stops its agents when its service restarts.
- Windows: a running holder keeps the program's file in use, so `octo-server.exe` cannot be replaced until the agents have ended.
- A holder keeps running the version that started it: fields and variants of the protocol are only added.
