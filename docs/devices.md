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

## SSH

- SSH runs in the node of the device that connects ("Connect from"), including the Android app. Another own device uses those hosts through `/api/nodes/{id}/ssh/...`.
- Remote use needs `Action::RemoteShell` in `octo-net::access`: the device itself, or a caller that manages others and has Private `full`.
- Host keys are trusted on first use after the user confirms the fingerprint; a changed key is refused until accepted explicitly.
- Key files are read by path, never copied. A saved password is sealed with the device at-rest key and never leaves the device.
- Octo never changes a server's SSH setup, users or firewall.
- Installing a node over SSH puts the headless `octo-server` in the user's home as a user service (or Docker), bound to `127.0.0.1`, and adds it to the network by relay pairing with the SAS check.

## Adding a device

"Add device" offers Relay (pairing code, as today), Same Wi-Fi (mDNS discovery, pairing still through the relay) and SSH.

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
| | #114 | Desktop app updater (same "Update to x.y.z" pattern) |
| 4. Later | #192 | Same Wi-Fi discovery |

Prerequisite for correct device lists: #150. Each SSH, pairing or install change goes through `/security-review`.
