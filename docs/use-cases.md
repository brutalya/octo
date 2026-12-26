# Potential use cases

Ideas, not a plan: nothing here is approved or scheduled. A case moves to an issue (and mockups, if it changes the UI) when it is taken up.

## 1. Smart home on a small board

A small Linux board at home (possibly an old 32-bit ARM one with 1 GB of RAM) runs Home Assistant (HA). The owner wants to reach and control the home through Octo.

### Wanted

1. On the PC, add the board by SSH and install Octo on it from there. No agents run on the board.
2. At least: the board gives its HA web page to the owner's other devices through Octo.
3. At most: tell an agent on the PC "turn on the lamp", and it does it with tools.
4. Watch and control by hand away from home, also while the PC is off.

### How it would work

```
phone ----------- relay (always on, e.g. a VPS) ----------- Octo node on the board --- HA 127.0.0.1:8123
PC with an agent ---'
```

The relay must not run on the PC, or 4 does not work. The PC is needed only for its agent.

An open web port is a TCP forward, as with `ssh -L`: on the PC, HA's page and its API are both at `http://127.0.0.1:<local port>`, so a script or an agent can call them as if HA ran there. HA still asks for its own access token.

### State

| Step | Today |
|---|---|
| Add the board by SSH | Works |
| HA page through the PC | Works by design while the PC is on ([devices.md](devices.md#web-ports)); not tried with HA |
| Install Octo from the PC | Planned in #191, for x86_64 and aarch64 only |
| `octo-server` on 32-bit ARM (armv7) | Never built or tried |
| HA page while the PC is off | Needs a node on the board. Web ports exist only for SSH servers, so the board would have to be added on itself as `127.0.0.1`; not tried |
| Agent on the PC controls HA | Possible with the CLI agent's own MCP servers or HA's API; not tried |
| The same from a Private thread | No: a local model has no tools in Octo yet |

### Gaps

- Headless `octo-server` for armv7, in the release and in the installer of #191.
- A node offers web ports of its own machine without SSH to itself.
- A port that stays open for an agent: today it closes with its tab, or when nobody asked for it in 5 minutes, and its local number may change.
- Tools for a local model, so that home data stays in Private.

### Safety

- Any program on the device can use an open port, so HA's token is what protects the home. The agent gets the token of a separate HA user without admin rights, never the owner's.
- Expose only chosen devices to the agent (lamps, sensors), not locks or the alarm. Actions are confirmed by default.
- With a cloud agent, the home data it reads leaves the device: Public threads only.

### Open questions

- Board model, `uname -m` and glibc version.
- 32-bit HA gets no updates: [support ended with 2025.12](https://home-assistant.io/blog/2025/05/22/deprecating-core-and-supervised-installation-methods-and-32-bit-systems/). Keep HA on the board, or move it to a 64-bit machine?
