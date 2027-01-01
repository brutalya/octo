# Devices: one page per device, windows, SSH

Plan for the next stage. UI approved by the owner on 2026-12-20; mockups in [mockups/devices/](mockups/devices/).

## Model

- A device is anything Octo can reach: a member of the network (through the relay), a server reached by SSH, or both.
- Each device has a page with tabs. Which tabs exist depends on what the device can do:

  | Device | Tabs |
  |---|---|
  | Octo node in the network | Overview, Chats |
  | Octo node with SSH access | Overview, Chats, Terminal N, Web ports |
  | SSH only (no Octo) | Overview, Terminal N, Web ports |

- Overview holds the device's name, the Octo card (node version, update, install, relay), Connection (relay, SSH, host key) and Web ports. Private storage has its own card. Access (Private access, run agents, remove) is in Settings > Network, see [files.md](files.md).
- Every tab is a window: a chat, a terminal or a web port. A window can be pinned to the global Pinned group or to its device. An expanded device in the sidebar shows only its pinned windows.
- Sidebar: foldable groups, Pinned then Devices. Global chat search stays on top.
- Phone: left (menu) and right (Files) drawers are full screen; the same header button opens and closes each.

## Pins

- A pin is `{device_id, kind: chat | terminal | port, ref, title, label?, place: pinned | device}`; `ref` is the thread id, `<server id>/<terminal name>` or `<server id>/<port>` (`device_id` of the last two is the device that connects to the server), `title` the window's title when pinned (shown while its device is offline), `label` the user's name for the pin.
- A chat row's menu offers "Pin to Pinned" and "Pin to <device>"; a pin's menu (its button, right click, or a long press on the phone) offers Unpin, "Pin to <device> instead" / "Pin to Pinned instead" and Rename.
- Pins live in this device's `settings.json` (`pins`), read and replaced with `GET` / `PUT /api/windows/pins` (the whole list; at most 200; titles and labels are made one line and cut to 200 characters). `GET` and `PUT` answer with an `ETag`; a `PUT` with `If-Match` is refused with 409 if the list changed since (another window saved), and the UI then reloads it and makes its change again. The UI saves nothing before it has loaded the list. The route is local only: not reachable through the tunnel. Pins of a device that is no longer this one or a member are dropped on the next read or write. Pins kept by the browser before (`localStorage` `octo.pins`) move to the device once, under their device. Syncing pins between own devices is a follow-up.
- A pinned chat opens the thread; a pinned terminal its open tab, or a new shell of that name; a pinned port its tab. Both show under the device their server is.

## SSH

- SSH runs in the node of the device that connects ("Connect from"), including the Android app. Another own device uses those hosts through `/api/nodes/{id}/ssh/...`.
- Remote use needs `Action::RemoteShell` in `octo-net::access`: the device itself, or a caller that manages others and has Private `full`.
- Host keys are trusted on first use after the user confirms the fingerprint; a changed key is refused until accepted explicitly.
- Key files are read by path, never copied. A saved password is sealed with the device at-rest key and never leaves the device.
- Octo never changes a server's SSH setup, users or firewall.
- Installing a node over SSH puts the headless `octo-server` in the user's home as a user service, bound to `127.0.0.1`, and adds it to the network by relay pairing with the SAS check.

### Octo node on a server

The device that connects installs, updates and removes the node (`octo-ssh/src/install.sh`, sent to `sh` over SSH). These routes are local only, also for a full member: with them a device could bring a server of its own into the network and give it Private.

| Route | |
|---|---|
| `POST /api/ssh/hosts/{id}/node` | `{secret?}`; `{state: "ok", system, node}` or `{state: "failed", check}`. `node.state`: `none` (`version`, `linger`: what an installation does there), `impossible` (`why`), `stopped`, `running` (`version`, `update`, `network`: `none`, `here`, `other`) |
| `POST /api/ssh/hosts/{id}/node/run` | `{secret?, action}`; `action.kind`: `install` (`name`, `private`, `linger`), `update`, `restart` (also starts), `add`, `move` (`name`, `private`), `uninstall`. One run per server at a time |
| `GET /api/ssh/hosts/{id}/node/run?from=` | `{steps, at, log, next, cancellable, end}`; `log` from line `from` on; `end` is `null` while it goes on, else `done`, `cancelled` or `failed` (`undone`: the changes were taken back) |
| `POST /api/ssh/hosts/{id}/node/run/cancel` | 204, or 409 when it is too late |
| `POST /api/ssh/hosts/{id}/node/log` | The end of the service's log |
| `POST /api/ssh/hosts/{id}/node/page` | `{port, token}` of the node's own page, for a web port tab |

- Needs on the server: Linux x86_64 or aarch64, `systemd --user`, `curl` or `wget`, `sha256sum`. No root.
- Files: `~/.local/bin/octo-server`, `~/.local/share/octo-node` (data and token), `~/.config/systemd/user/octo-node.service`; `~/.cache/octo-install` only during a run.
- The version is the one of the installing device. It gets the checksum itself and the server downloads the file; another checksum is refused.
- `linger`: the user's services run without a session, so after a reboot (`loginctl enable-linger`). It is turned on only when the user agreed to it, and stays on after removal, as other services may need it.
- What a run changes is noted in `~/.cache/octo-install` first. A run that fails or is cancelled before the devices agree on the pairing number is taken back from there, over a new connection if need be, and only that run. After that point the node stays installed. A failed or cancelled "Move to this network" is not fully taken back: once the node has left its old network, it stays without one (`undone: false`). What a run that was cut off for good left half done is taken back by the next one, except data.
- The token and the pairing code are only given to the service itself: the script checks that its process holds the port.
- A pairing code that is out and that nobody used stops being valid when the node is added; a pairing in progress makes the run fail.
- The numbers of the pairing are compared by the installing device: its own, and the one the node shows over SSH.
- Which device a server is comes from the pairing or from the user, never from what the server says: removing a node removes only that device from the network.
- The installing device may run agents on the server; the server may not run agents on it.
- Removing takes the node out of the network and deletes the program and the service. Its data stays on the server.

In the UI: the card "Octo node" on the page of a server that this device itself connects to, also when it is a network device. It says what is on the server and offers the next thing to do (Install, Start, Update, Add or Move to this network). "Open page" shows the node's own web UI in a port tab, signed in; the token is kept in memory only, so "Open in browser" is not offered there (it would stay in the browser's history). Every load by the tab asks the server for the token again, which gives it only while the node itself holds the port. The menu has Restart, Show log, Check for updates and Remove node. The plan with the Private level (Stores copies unless changed) comes before anything runs. The progress window can be closed: the run goes on and "Show" opens it again, also after a reload. A password that is not saved is asked for once per page and kept in memory only. Removing a device from the network offers to uninstall its node too.

### Relay on a server

The device that connects also installs, updates and removes a relay there (`octo-ssh/src/relay.sh` on top of `install.sh`). Local only, like the node. The node and the relay on one server are independent: each has its own program, service and version.

| Route | |
|---|---|
| `POST /api/ssh/hosts/{id}/relay` | `{secret?}`; `{state: "ok", relay}` or `{state: "failed", check}`. `relay.state`: `none` (`version`, `docker`, `https`: Octo can set it up, `proxy`: one that runs in Docker, `service`: `null` when not possible, else whether `linger` is needed), `impossible` (`why`), `ours` (`version`, `update`, `domain`, `running`, `used`: by this device's network, `docker`, `https`, `proxy`, `network`: the Docker network it is in), `by_hand` (`version`, `update`) |
| `POST /api/ssh/hosts/{id}/node/run` | The same runs, the run's `relay` is what it does with the relay, `null` for the node; `action.kind` `relay_install` (`domain`, `docker`, `https`, `linger`), `relay_update`, `relay_restart` (also starts), `relay_remove` |
| `POST .../relay/check` | `{state: "checked", answers, error}`: whether this device gets through to it at `wss://<domain>/relay` with its key |
| `POST .../relay/code` | `{state: "code", code}`, key included; asked for only when the user copies or uses it |
| `POST .../relay/log` | The end of its log, with keys left out |

- Docker: offered with Docker Compose that the user may use, on x86_64 (the image has no other). Octo writes `~/octo-relay/docker-compose.yml` with the version of the installing device; the key is in a volume. The first line marks the file as Octo's; a folder or a file without it is not touched. There is no updater: the relay changes only by "Update".
- HTTPS in front of it: a proxy that runs in Docker and holds port 443 is found, and the relay joins its network (forward to `http://octo-relay:7443`). Without one the relay listens on `127.0.0.1:7443`. When ports 80 and 443 are free Octo can start Caddy next to the relay, which gets the certificate.
- Service: `~/.local/share/octo-relay` (program and key), `octo-relay.service` of the user, on `127.0.0.1:7443`. It needs what a node needs and a web server of the user for HTTPS.
- A failed or cancelled run is taken back; `~/.cache/octo-relay-install` notes what it changed. A failed update brings the version before back. The key and the settings survive an update.
- A relay set up by hand (a container of the relay image, or an `octo-server --relay-only` process) is shown and not changed. The version is known only for a container: a program found running is never run to ask it.
- Removing deletes the relay and its key: the relay code stops working for good.
- The version is read over SSH. The relay itself tells it to nobody.

In the UI: the card "Relay" under "Octo node". After an installation the window checks the address: it says what to set in the proxy while nothing answers, and gives the relay code when something does.

### SSH hosts: store and API

Crate `octo-ssh` (client: `russh`). Hosts are kept in `<data>/ssh.json` (0600) of the device that connects. A saved password is sealed with the at-rest key (`keys/private.key`) and bound to the entry's id, user, host and port, so it opens for no other server. Changing the host or port drops the trusted key and the saved password; changing the user drops the saved password.

| Route | What |
|---|---|
| `GET /api/ssh/hosts` | `[{id, name, user, host, port, auth, host_key, device_id}]`; `device_id` names the network device this server is, `null` for one known by SSH only; `auth` is `{kind: "key", path}` or `{kind: "password", saved}`. A password is never returned |
| `POST /api/ssh/hosts` | `{name?, user, host, port = 22, auth, host_key?, device_id?}`, 201. `host_key`: the fingerprint the user confirmed. `auth`: `{kind: "key", path}` (absolute or `~/...`) or `{kind: "password", password?}` (saved only when given) |
| `PATCH`, `DELETE /api/ssh/hosts/{id}` | Changes the given fields; removes the host |
| `POST /api/ssh/check` | The body of `POST /api/ssh/hosts` and `secret?`: checks a server before it is added, nothing is kept; answers as below |
| `POST /api/ssh/hosts/{id}/check` | `{secret?}`: password or key passphrase for this attempt. Connects once, 200 with `state` (below) |
| `POST /api/ssh/hosts/{id}/trust-key` | `{fingerprint, replaces?}`. Replacing a trusted key needs the old fingerprint in `replaces`, else 409 |
| `GET /api/ssh/suggestions` | Hosts of `~/.ssh/config` (`Host`, `HostName`, `User`, `Port`, `IdentityFile`; patterns, `Match` and `Include` are skipped). `other_key`: an `IdentityFile` is set that Octo cannot use (a relative path, or a token such as `%h`) |
| `GET /api/ssh/keys` | `[{path, kind}]`: private keys in `~/.ssh` that Octo can sign in with (`ed25519`, `ecdsa`, `rsa`; `kind` is `null` when only the passphrase would tell). `id_ed25519`, `id_ecdsa`, `id_rsa` first, then by name. Never contents; other files are not named |

`state` of a check: `ok` (with `os`, `arch`, `octo_installed`, `octo_running`, `octo_version`), `unknown_key` (`fingerprint`), `changed_key` (`trusted`, `fingerprint`), `needs_password`, `needs_passphrase` (`wrong`), `key_unreadable`, `auth_failed`, `unreachable` (`error`). The host key is checked before anything about the user is sent. A check takes at most 20 s, at most 8 run at a time, and its connection closes with it.

Limits: `octo_version` is `null` for a node of 0.2.28 or older (it has no `--version`); keyboard-interactive and two-step sign-in, SSH agents and jump hosts are not supported. A device with `RemoteShell` can make this one connect to any address and try any key file path (it learns only whether the key worked), and sees the names of the private keys in `~/.ssh`.

### Terminals

A terminal is a shell (`xterm-256color`) over an SSH connection of its own, owned by the device that connects.

| Route | What |
|---|---|
| `POST /api/ssh/hosts/{id}/terminals` | `{cols, rows, name?, secret?}`; `{state: "open", id, host_id, name, ended}` or `{state: "failed", check}` with the outcome of a check. 409 with 8 open on the host or 32 in all |
| `GET /api/ssh/terminals` | Open and just ended ones, in the order they were opened |
| `PATCH`, `DELETE /api/ssh/terminals/{id}` | `{name}`; closes |
| `GET /api/ssh/terminals/{id}/output?from=N&reader=NAME&resume=BOOL` | Event stream: `start` `{seen}` (bytes that readers got before), `output` `{at, data}` (`at`: bytes written before, `data`: base64), then `ended` `{reason: "exited", code}` / `{reason: "lost"}`, or `taken` when another reader took over |
| `POST .../input`, `POST .../size` | `{data}` (text; send one request after another), `{cols, rows}`. 404 once it has ended |
| `POST .../keep` | Still wanted, though nobody reads it (a hidden tab) |

One reader at a time: a new one takes over, but with `resume` (after a lost link) only if no reader of another `reader` name came since; else it gets `taken`. While it lags, the server is held back, so nothing is lost; without a reader the newest 256 KB are kept (in memory only, never on disk) and `from` goes on where the reader was. A terminal is closed by `DELETE`, when its host is removed or gets another user or address (also while it is opening: 409), when the server misses three keepalives (15 s apart), after 10 minutes without a reader, input, resize or `keep`, and when the node stops. Any device with `RemoteShell` can read and use the terminals of this one.

In the UI every terminal is a tab of its device's page, also one opened from another device. Only the tab on screen reads (a browser allows few open connections per address); a hidden one goes on where it was, and is kept open while the app runs. A second window that shows it takes it over ("Use here" takes it back). After a lost link the tab reconnects by itself; after the end, Reconnect starts a new shell. The emulator (`@xterm/xterm`) is bundled and loaded with the first terminal. Ctrl+Shift+C copies, Ctrl+Shift+V pastes. On a phone a key row has Esc, Tab, Ctrl, Alt, arrows, `|`, `~`, `/`; text cannot be selected by touch.

### Web ports

A web port tab shows a page that a server serves to itself. As with `ssh -L`, the device you look at listens on its own `127.0.0.1` and what connects there reaches the port on the server; it is a port of its own and not a path of Octo, so pages with absolute addresses work. Only the server's loopback address is reached (`127.0.0.1`, else `::1`), never another machine. All ports of a server share one SSH connection, which closes 3 minutes after its last use.

On the device that connects to the server (`RemoteShell` for others):

| Route | What |
|---|---|
| `POST /api/ssh/hosts/{id}/ports` | `{secret?}`; `{state: "ok", ports: [{port, process}]}` or `{state: "failed", check}`. Listening ports from `ss`, `netstat` or `lsof`, without well-known services that are no web pages (SSH, mail, databases); `process` is `null` when the server does not tell |
| `POST /api/ssh/hosts/{id}/ports/{port}` | `{secret?}`; `state` is `ok`, `refused` (nothing answers), `forbidden` (the server allows no forwarding) or `failed` (`check`) |
| `POST .../{port}/keep` | The connection is still wanted. 404 when there is none |

On the device you look at. Local only: not reachable through the tunnel, so no device opens listeners on another one:

| Route | What |
|---|---|
| `POST /api/windows/ports` | `{device_id?, host_id, port, secret?, local?}`; `device_id` is the device that connects, absent for this one; `local` the number to have again. `{state: "open", id, local, embeds}` or a `state` as above. A port that is open already is given again. 409 with 32 open |
| `POST /api/windows/ports/{id}/check` | `{secret?}`; asks the server again, signing in if needed. Answers as above |
| `POST /api/windows/ports/{id}/keep` | The tab is still open. 404 once it was closed |
| `DELETE /api/windows/ports/{id}` | Closes it and every connection on it |

- `local` is the server's own port number when that is free here (and at least 1024), else any. `embeds` is false when the page's headers forbid frames (`X-Frame-Options`, `frame-ancestors`): then the tab offers only "Open in browser".
- A port closes with its tab, when nobody asked for it in 5 minutes, and when the node stops.
- Through another device each connection is one raw stream of the encrypted tunnel (`CONNECT /api/ssh/hosts/{id}/ports/{port}`, served by the node itself). It ends within 15 seconds after that device takes the access back, and nothing passes in between.
- While a port is open, other programs on the same device (on a phone: other apps) can use its address too; the network cannot. The app's own sign-in, if it has one, still applies. Browsers keep cookies per host and not per port, so pages opened this way share them with each other and with local pages on `127.0.0.1`.
- The tab is a sandboxed frame: the page cannot replace Octo or reach its token, and a node without a token refuses changes asked for by a page of another origin, other ports included (403). Octo cannot see where links in the page lead, so the address is empty after one is followed, and Reload loads the last address entered. Back is off when another tab or Octo went somewhere since, and whenever it is not certain that a step stays in the page (a link followed right after one step back). In the app a page's links to other sites open only when they ask for a new window (in the Android app not even then: use "Open in browser"), and frames of other sites stay empty on Linux and macOS. The page stays loaded while the device's page is open.
- Ports open only on the device Octo runs on: in a browser on another machine `127.0.0.1` is that machine. Octo tells by the address it is opened at, so a node reached at `localhost` through `ssh -L` or a published Docker port is taken for this device and the tab shows the wrong port, or nothing. Pages over HTTPS on the server are not supported.

## Adding a device

"Add device" offers QR code and SSH. The QR code is the pairing code (relay address and one-time token); "Copy code" gives the same as text for a device without a camera. A new device scans it (phones and tablets; the picture never leaves the device) or takes it pasted, then both users compare the numbers. A device is known by its key: the code of the network it is in already is refused and adds nothing twice.

Planned (#192): the same code also holds the address on the local network, so devices at home connect directly and use the relay elsewhere.

SSH: suggestions from `~/.ssh/config`, name, address (`user@host[:port]`), key file or password, and "Connect from" (this device, or an online one that gives this device full access). When that device has keys in `~/.ssh`, the form starts on Key with the first of them; the list next to the path has the others. In the desktop app "Choose file" opens the native file dialog for a key of this device (`POST /api/settings/files/pick-key`, local only). A path can always be typed. Check connects once without keeping anything: a new host key is confirmed first, then a missing password or key passphrase is asked for. The result (system, whether Octo is there) can then be added. A password is saved only with "Remember", on the device that connects; a passphrase never is. The dialog does not install Octo: it adds the server ("Add as SSH only") and opens its page. Install is there, on the "Octo node" card, only when this device is the one that connects.

A server that is no network device is listed in the sidebar as "SSH only", with a page of its own ("Octo node" when this device connects; Connection with Edit; Web ports; Remove). It has no online dot: nothing is connected to it. A network device gets SSH access on its page ("Add SSH access"), which links the host to it by `device_id`; when that device leaves the network, the host shows as "SSH only". Edit tries a changed key or address before saving; a changed host key is shown next to the saved one and trusted only by choice. The list of servers is not stored in the browser.

## Direct connections

Devices on the same local network connect to each other over TCP and use the relay elsewhere. The session between them stays the same one: only the way its encrypted frames take changes.

- A computer listens on port 7879 (another free one when it is taken) while it is in a network with other devices; a phone only connects. A headless node does neither unless started with `--lan-addr` or turned on.
- Only callers with a private IPv4 address are let in, and only members get an answer: Noise `IK`, prologue `octo-direct-v1` and the network id. Anyone else sees the connection close without a byte; a recorded handshake of a member brings no link up.
- Devices tell each other port and addresses over the session (`{"t": "lan", port, addrs}`), so they meet once through the relay first. The addresses are kept in `<data>/lan.json`. After a new address is assigned while the relay cannot be reached, the devices do not find each other until the relay works again.
- Only private addresses are ever tried, and in automatic mode only those of a network this device is in. A device that said it takes no connections is still tried at its last address once a minute. Tries are 2 to 60 s apart, and at once when the app is back in front or the network changes.
- Going over to the direct way interrupts nothing: frames that overtake others are put in order. When it breaks (nothing heard for 7 s) the session starts over through the relay, as after any lost link.
- The way can be chosen per device: automatic, Wi-Fi only or relay only. The choice is this device's own. With "relay only" the other device follows, as it gets no direct connection; with "Wi-Fi only" the relay is not used for that device after one last encrypted message with this device's address, so it is offline when the direct way does not work. One device on "Wi-Fi only" and the other on "relay only" do not reach each other.

| Route (local only) | |
|---|---|
| `GET /api/nodes` | `link` of each device: `over` (`auto`, `wifi`, `relay`), `in_use`, `wifi`, `wifi_problem` (`off_here`, `off_there`, `unknown`, `elsewhere`, `no_answer`), `address` |
| `PATCH /api/nodes/{id}/connect-over` | `{over}` |
| `GET /api/lan` | `{on, port, error}`; `PATCH /api/settings` `{lan}` turns it on or off |

## Tasks, in order

| Stage | Issue | What |
|---|---|---|
| 1. Layout on today's data | #184 | Sidebar Devices group, device page (Overview, Chats) |
| | #185 | Windows and pinning |
| | #186 | Phone full-screen drawers, device page on the phone |
| 2. SSH | #187 | Host store and client in the node, `RemoteShell` |
| | #190 | Add device dialog (Relay, SSH) |
| | #188 | Terminal tabs |
| | #189 | Web port tabs |
| 3. Node over SSH | #191 | Install, update, remove the node; headless release binaries |
| 3. Relay over SSH | #220 | Install, update, remove a relay: Docker or a service |
| | #114 | Updates of the desktop app (`updates.md`) and of headless devices |
| 4. Same Wi-Fi | #192 | QR code; direct connection on the local network, relay elsewhere |

Prerequisite for correct device lists: #150. Each SSH, pairing or install change goes through `/security-review`.
