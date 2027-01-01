# Updates of the desktop app

Settings > Updates, on Windows and Linux builds of a release. The word "Update" next to Settings in the sidebar tells of a new version.

## Steps
1. Check: at start and every 6 hours (5 minutes after a check that failed), or by hand. Reads `latest.json` of the latest GitHub release of the repository that built the app. Nothing is downloaded before the user starts the update.
2. Download, with a check of the signature. Can be cancelled.
3. Wait, only while a reply from Ollama, OpenRouter or another API comes (no other Octo could receive it) or a node or relay is being set up on a server. Can be cancelled. Open terminals of servers are not waited for: the question before the update names them.
4. The agents at work are handed over (`Hub::hand_over`, see `holder.md`), the update is installed and Octo opens again. If the installation fails, the running Octo takes the agents back and says why. If Octo is closed before the installation is done (the .deb asks for a password), the agents end with it.

| Copy | How it is installed |
|---|---|
| Windows installer | The installer runs with a progress bar only |
| AppImage | The file is replaced; it must be writable |
| .deb | Asks for the administrator's password |
| Other | Cannot update itself; only links to the release |

## Code
- `octo-server/src/updates.rs`: the steps, their state and the routes; what a step does is given by the program (`Updater`).
- `octo-desktop/src/updater.rs`: the steps with `tauri-plugin-updater`. Only in a build with `OCTO_UPDATER_PUBKEY`.
- `requireSignedVersion`: the signature also covers the version, so an old release cannot be offered as a new one.

## API
Local only: not reachable through the tunnel.

| Route | |
|---|---|
| `GET /api/update` | `{version, agents, terminals, update}`; `null` when this Octo does not update itself. `update.state`: `checking`, `current`, `available`, `downloading`, `waiting`, `installing`, `failed` |
| `POST /api/update/check` | Looks now; answers like `GET` |
| `POST /api/update/start` | 409 when there is nothing to install or an update is under way |
| `POST /api/update/cancel` | Ends a download or the wait |
