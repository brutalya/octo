# Multi-device test plan

Release acceptance for everything that involves more than one device: pairing, presence, access (Private, agents), Public files, and how the web UI behaves on reload and when a device is offline. Run on one machine with `scripts/sandbox.sh` (a private relay plus N nodes on loopback, each with its own data dir, HOME and the fake agent CLI). Never point it at a real node or relay.

```sh
scripts/sandbox.sh up /tmp/octo-sbx 3 7900   # relay :7900, nodes A :7901, B :7902, C :7903
. /tmp/octo-sbx/env                          # RELAY, URL_i, TOKEN_i
scripts/sandbox.sh restart /tmp/octo-sbx 2   # restart B, data kept
scripts/sandbox.sh stop /tmp/octo-sbx 0      # stop the relay
scripts/sandbox.sh down /tmp/octo-sbx
```

API calls need `Authorization: Bearer $TOKEN_i`; a call to another device goes through `/api/nodes/<id>/<path without /api>` (e.g. `/api/nodes/<B>/threads`). The web UI of node i is `$URL_i` (the token is injected as `window.__OCTO_TOKEN__` before load). Every case starts from a fresh sandbox unless it says "continues".

**Pass rule.** A case passes only if both sides agree. A pairing counts as done only when each node lists the other with the expected trust and agents, both see each other online, and the stored membership matches on both. One-sided state is a failure even if the side under test looks fine.

**Timing targets** (loopback, measured, not guessed):

| What | Target |
|---|---|
| `/api/nodes` response | < 50 ms, always, also with every peer offline |
| Peer online after both are paired | < 5 s |
| Peer shown offline after it stops | < 15 s |
| Peer online again after it restarts | < 10 s |
| Both online again after a relay restart | < 15 s |
| UI after reload: own chats and files visible | < 1 s |
| UI after reload: cached remote sections visible | < 1 s, no empty state in between |
| Public file added on A visible in B's Files | < 10 s after B's next refresh |

## 1. First pairing (A hosts, B joins)

A runs `POST /api/network/create {relay_url: $RELAY}` first.

| ID | Steps | Expected |
|---|---|---|
| P1 | A invite, B join, B confirm, A confirm (`trust_private`, `allow_agents`) | Both list each other; A: B `full`, agents per choice; B: A `full`; both online < 5 s; B stores relay URL and network name |
| P2 | As P1, A confirms first, then B | Same as P1 (order does not matter) |
| P3 | Compare `GET /api/pairing/pending` on both | Same 6-digit SAS on both; peer names are the display names, not node ids |
| P4 | A rejects | Neither side stores anything; B ends in an error state that the UI can show |
| P5 | B rejects | Neither side stores anything; A's invite ends |
| P6 | Nobody confirms within the TTL | Both back to idle, nothing stored |
| P7 | Reuse a code after a completed pairing | Join fails, clear error, nothing stored |
| P8 | Join with an expired code | Clear error, nothing stored |
| P9 | A cancels the invite, then B joins | Join fails, nothing stored |
| P10 | B is already in a network and joins A | Refused with "already paired"; A stores nothing |
| P11 | Fault: B stops right after both confirmed, before it stores the welcome | A must not keep B as a member (no one-sided pairing) |
| P12 | Fault: the relay stops between the two confirms | No one-sided state; both report a failure |
| P13 | Garbage, truncated, `http://` and wrong-relay-key codes | 4xx with a readable error; no crash; state idle |
| P14 | Second invite while one runs; join while inviting | Defined behaviour (one wins, the other is refused clearly) |
| P15 | Restart A or B while pairing is pending | No partial membership after the restart |
| P16 | Pair with both devices using the default name | Both are distinguishable in the lists (name or id) |

## 2. Further pairings (three devices)

Continues from P1 (A and B paired, both `full`).

| ID | Steps | Expected |
|---|---|---|
| S1 | C joins via A | A, B and C all list each other; B learns C from A's announcement; all online < 5 s |
| S2 | C joins via B (not the creator) | Same as S1 |
| S3 | B trusts A as `public`, then C joins via A | B ignores the announcement (only `full` members can announce) |
| S4 | A removes B (`DELETE /api/nodes/B`) | B gone on A; A gone from B's reachable list or B shows no access; no crash |
| S5 | B leaves (`POST /api/network/leave`), then joins again with a new code | Clean re-pair, no duplicates, old trust not resurrected |
| S6 | Announcement replays an existing member with other trust or name | Ignored |

## 3. Presence and reconnection

Continues from S1 (three devices).

| ID | Steps | Expected |
|---|---|---|
| R1 | Stop B | A and C show B offline < 15 s; `/api/nodes` stays < 50 ms |
| R2 | Start B again | Online on A and C < 10 s |
| R3 | Restart A | A's first `/api/nodes` < 50 ms; peers online < 10 s; never a raw error |
| R4 | Stop the relay for 60 s, then start it | All offline, then all online < 15 s after start; no restart needed |
| R5 | Flap B five times in 30 s | Ends online, no leaked processes or growing memory |
| R6 | Time `/api/nodes` 50 times with every peer offline | p95 < 50 ms |

## 4. Access: trust (Private) and agents

Continues from S1. On B create a Private and a Public thread, and a Private and a Public file.

| ID | Steps | Expected |
|---|---|---|
| T1 | A lists B's threads (`/api/nodes/B/threads`) with B trusting A `full` | Public threads listed; Private ones as the policy allows for `full` |
| T2 | B sets A to `public`; A lists again | No Private threads or files of B, also not by id |
| T3 | B: agents off for A; A starts a run on a B thread | Refused (403), no process spawned on B; A's UI says there is no access |
| T4 | B: agents on again | Works at once, no restart |
| T5 | Private thread with a cloud provider | Rejected by core |
| T6 | After using the UI, read A's browser `localStorage` | No Private titles, no Private file names |
| T7 | Change trust and agents, restart both | Settings persist on the node that set them |

## 5. Agents across devices

| ID | Steps | Expected |
|---|---|---|
| G1 | From A's UI, new thread on B with the fake agent | Streams the reply; thread appears in B's own list |
| G2 | `SLOW` prompt, cancel from A | Run stops; no process left on B |
| G3 | `FAIL` prompt | Error shown in the chat, not a broken view |
| G4 | B goes offline during a run | A shows the device offline; no hang; history kept |
| G5 | Import an outside session on B from A | Works when agents are allowed; refused otherwise |

## 6. Public files (one shared space)

| ID | Steps | Expected |
|---|---|---|
| F1 | Upload a file to Public on A | B's Files lists it with A's marker |
| F2 | Same path on A and B | Listed once, with both markers |
| F3 | Get a file only on A to B | Arrives on B, same SHA-256; then listed on both |
| F4 | 10 MB binary from A to B | Same SHA-256; transfer completes |
| F5 | Delete on A | Gone from B's list after the next refresh, also from the browser cache |
| F6 | Stop A | A's files stay listed with the offline marker; opening one says "A is offline" |
| F7 | Make a folder on A, refresh B | Folder listed |
| F8 | Private files of B with A `public` | Never listed on A, not even in the cache |
| F9 | Attach a file to a chat that runs on B | The agent on B can read it |

## 7. Web UI (Playwright, desktop and mobile viewports)

| ID | Steps | Expected |
|---|---|---|
| U1 | Reload A's UI with B and C online | Own chats and files < 1 s; B and C sections < 1 s from cache; sample the DOM every 100 ms for 5 s: no section disappears or reappears |
| U2 | Reload with B offline | B's section stays with the reconnect marker; no raw error text anywhere, also not in the right panel |
| U3 | Reload while the remembered device is offline | The center shows something useful (not an empty "Start a thread" while chats exist) |
| U4 | Pair A and B entirely through the UI (Add device, Join a network, SAS card on both) | Same result as P1; both UIs show the other device without a reload |
| U5 | UI pairing where one side fails | The failing side shows an error; the other side does not show a new device |
| U6 | Settings, Network: change trust and agents, reload | Values persist and match the API |
| U7 | Files panel with A, B, C and one of them offline | One Public list, markers per device, "… is offline · Retry" line |
| U8 | Mobile width (390 px) for U1, U2, U7 | Usable, no overflow |

## Reporting

One row per case: ID, pass / fail, measured numbers, evidence (API output, screenshot path), issue link. Every failure gets a GitHub issue (English, steps to reproduce from this plan) and, where it is a bug in the code, a fix with a regression test.
