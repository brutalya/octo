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

- Overview holds the device's properties (name, Private level, manages others), the Octo card (node version, update, install, relay), Connection (relay, SSH, host key) and Web ports. Per-device controls move here from Settings > Network; Settings keeps network-wide items.
- Every tab is a window: a chat, a terminal or a web port. A window can be pinned to the global Pinned group or to its device. An expanded device in the sidebar shows only its pinned windows.
- Sidebar: foldable groups, Pinned then Devices. Global chat search stays on top.
- Phone: left (menu) and right (Files) drawers are full screen; the same header button opens and closes each.

## Pins

- A pin is `{device_id, kind: chat | terminal | port, ref, title, label?, place: pinned | device}`; `ref` is the thread id, terminal name or port number, `title` the window's title when pinned (shown while its device is offline), `label` the user's name for the pin.
- A chat row's menu offers "Pin to Pinned" and "Pin to <device>"; a pin's menu (its button, right click, or a long press on the phone) offers Unpin, "Pin to <device> instead" / "Pin to Pinned instead" and Rename.
- Pins live in this device's `settings.json` (`pins`), read and replaced with `GET` / `PUT /api/windows/pins` (the whole list; at most 200; titles and labels are made one line and cut to 200 characters). `GET` and `PUT` answer with an `ETag`; a `PUT` with `If-Match` is refused with 409 if the list changed since (another window saved), and the UI then reloads it and makes its change again. The UI saves nothing before it has loaded the list. The route is local only: not reachable through the tunnel. Pins of a device that is no longer this one or a member are dropped on the next read or write. Pins kept by the browser before (`localStorage` `octo.pins`) move to the device once, under their device. Syncing pins between own devices is a follow-up.
- A pinned chat opens the thread; a pinned terminal or port opens its device page until those tabs exist.

## SSH

- SSH runs in the node of the device that connects ("Connect from"), including the Android app. Another own device uses those hosts through `/api/nodes/{id}/ssh/...`.
- Remote use needs `Action::RemoteShell` in `octo-net::access`: the device itself, or a caller that manages others and has Private `full`.
- Host keys are trusted on first use after the user confirms the fingerprint; a changed key is refused until accepted explicitly.
- Key files are read by path, never copied. A saved password is sealed with the device at-rest key and never leaves the device.
- Octo never changes a server's SSH setup, users or firewall.
- Installing a node over SSH puts the headless `octo-server` in the user's home as a user service (or Docker), bound to `127.0.0.1`, and adds it to the network by pairing with the number check (below).

## Adding a device

Redesign of 2026-12-21 (mockups H, P, Q). Wi-Fi and relay are one flow; the carrier is chosen under the hood.

- Only a main device (Private `full` and `manages`) adds devices. Other devices have no "Add device", and `POST /api/pairing/invite` answers 403 there.
- "Add device" has two tabs: Octo and SSH. Octo shows a one-time code as a QR and as a text key with Copy; it is valid 5 min and admits one device. The QR and the key are the same string: version, a 16-byte fingerprint of the host's static key, the 16-byte pairing secret, the relay URL (if the network has one) and the host's LAN addresses (if its LAN listener is on). The key is for copy and paste, not for typing.
- The new device: "Join a network" offers "Scan QR code" (Android, `tauri-plugin-barcode-scanner`) and a key field (every platform). "New network" makes this device the first main device; the relay address is optional.
- The new device tries every LAN address in the code and the relay at the same time; the first handshake that completes wins and the others are dropped. The handshake is the same Noise `XX` with the secret in the prologue on both carriers, so the carrier does not change what is proven.
- Number check: after the handshake the new device shows 6 digits (from the handshake hash, as today) and "Enter this number on <host>". The user types them on the main device, which alone decides: a match admits the device with the Mine and agents switches as today; a wrong number asks again, and the third wrong number ends the pairing and burns the code. Either side can Cancel. The new device has no confirm step.
- Known weakness to fix in this redesign: the side that sends the last handshake message can grind its payload to hit a chosen 20-bit number, so the number protects only against someone who also has the code. The new pairing adds a commitment so that neither side can pick the number; the scheme goes through `/security-review`.

## Wi-Fi (LAN) transport

- All traffic between two members goes directly over the LAN when they see each other, and through the relay otherwise; the switch is automatic. It is the same Noise `IK` session layer over another carrier (TCP), so the end-to-end protection is unchanged. New streams take the LAN when it is up; a stream that is running stays on its carrier.
- A node with the LAN listener on accepts TCP on a configured port on its LAN interfaces. The listener speaks only Octo frames (pairing `XX` with a valid code, member `IK`); anything else, and a static key that is not a member, is dropped, with a per-address rate limit. The HTTP API stays on `127.0.0.1`.
- Members find each other with mDNS (`_octo._tcp`). The record carries the port and an opaque tag, BLAKE2s("octo-lan-v1" || network key || hour), never the network id or the device name; a member that sees its network's tag connects and proves membership with `IK`.
- The listener is on by default in the desktop and Android apps and off in the headless server; it is a setting in Settings > Network.
- A network may have no relay: its members then meet only on the LAN. A main device can add or change the relay later in Settings > Network; the new address and key go to every member in an announcement that is accepted only from a `full` member.

## Tasks, in order

| Stage | Issue | What |
|---|---|---|
| 1. Layout on today's data | #184 | Sidebar Devices group, device page (Overview, Chats) |
| | #185 | Windows and pinning |
| | #186 | Phone full-screen drawers, device page on the phone |
| 2. SSH | #187 | Host store and client in the node, `RemoteShell` |
| | #190 | Add device: one code (QR and key), number entered on the main device, only main devices add, SSH tab |
| | #188 | Terminal tabs |
| | #189 | Web port tabs |
| 3. Node over SSH | #191 | Install, update, remove the node; headless release binaries |
| | #114 | Desktop app updater (same "Update to x.y.z" pattern) |
| 4. Later | #192 | Wi-Fi transport: LAN listener, mDNS, network without a relay |

Prerequisite for correct device lists: #150. Each SSH, pairing or install change goes through `/security-review`.
