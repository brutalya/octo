# Multi-device test plan

Release acceptance for everything that involves more than one device: pairing, presence, access (Private, agents), Public and Private files, and how the web UI behaves on reload and when a device is offline. Run on one machine with `scripts/sandbox.sh` (a private relay plus N nodes on loopback, each with its own data dir, HOME and the fake agent CLI). Never point it at a real node or relay.

```sh
scripts/sandbox.sh up /tmp/octo-sbx 3 7900   # relay :7900, nodes A :7901, B :7902, C :7903
. /tmp/octo-sbx/env                          # RELAY, URL_i, TOKEN_i
scripts/sandbox.sh restart /tmp/octo-sbx 2   # restart B, data kept
scripts/sandbox.sh stop /tmp/octo-sbx 0      # stop the relay
scripts/sandbox.sh down /tmp/octo-sbx
```

API calls need `Authorization: Bearer $TOKEN_i`; a call to another device goes through `/api/nodes/<id>/<path without /api>` (e.g. `/api/nodes/<B>/threads`). The web UI of node i is `$URL_i` (the server does not put the token into the page: set `window.__OCTO_TOKEN__ = $TOKEN_i` before load, e.g. Playwright `addInitScript`). Every case starts from a fresh sandbox unless it says "continues".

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
| Private change on A (new file, version, rename) in B's `/api/spaces/private` | < 5 s while both online; < 10 s after B comes back |
| Private file added on A complete on a storage device | < 5 s after a small upload |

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
| P10 | B is already in a network and joins A | Refused with "this device is already in a network; leave it first" (409); A stores nothing |
| P11 | Fault: B stops right after both confirmed, before it stores the welcome | A must not keep B as a member (no one-sided pairing); A reports the failure once B was silent for the grace (60 s) |
| P12 | Fault: the relay stops between the two confirms | No one-sided state; both report a failure (within the grace, 60 s, if the relay stays down) |
| P13 | Garbage, truncated, `http://` and wrong-relay-key codes | 4xx with a readable error; no crash; state idle |
| P14 | Second invite while one runs; join while inviting | Defined behaviour (one wins, the other is refused clearly) |
| P15 | Restart A or B while pairing is pending | No partial membership after the restart |
| P16 | Pair with both devices using the default name | Both are distinguishable in the lists and on the numbers card (same names carry a short id) |
| P17 | B joins through a TCP proxy in front of the relay (B's code with the proxy's address). After the numbers, B confirms; cut B's relay link for about 10 s (stop the proxy, start it again); A confirms meanwhile; then `POST /api/network/wake` on B (what the UI does when it is back in front) | Pairing completes as P1 on both sides, no error; until then both stay in `finishing` |
| P18 | As P17, B cut off for about 70 s (longer than the 60 s grace) | A ends with "The other device disconnected" about 60 s after the cut; B fails too once back; nothing stored on either side |
| P19 | A cancels (`POST /api/pairing/cancel`) while both see the numbers | B ends at once with "Rejected on the other device"; nothing stored |

## 2. Further pairings (three devices)

Continues from P1 (A and B paired, both `full`).

| ID | Steps | Expected |
|---|---|---|
| S1 | C joins via A | A, B and C all list each other; B learns C from A's announcement; all online < 5 s |
| S2 | C joins via B (not the creator) | Same as S1 |
| S3 | B trusts A as `public`, then C tries to join via A | A shows it is a guest within 5 s (`GET /api/network` `guest: true`, Add device disabled); A's invite is refused (403), C joins nothing; no device lists a member the other side does not have. B makes A `full` again: A can invite |
| S4 | A removes B (`DELETE /api/nodes/B`) | B gone on A; A gone from B's reachable list or B shows no access; no crash |
| S5 | B leaves (`POST /api/network/leave`), then joins again with a new code | Clean re-pair, no duplicates, old trust not resurrected: the new trust is on every member < 5 s |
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
| G6 | `SLOWREPLY` prompt (one line, the rest after 20 s) from A's UI on B; the client goes away mid-run: page hidden and its connections to A cut for 10-20 s (e.g. through a TCP proxy that drops them, as a phone in the background does), then shown and reconnected | The run goes on on B. While hidden nothing says offline; once shown the UI asks `GET /api/nodes/<B>/threads/<id>/run` until the run ends, then shows the stored reply without a reload. "<B> is offline" only when a fresh check gets no answer (as in G4), and it goes away once B answers again |

## 6. Public files (one shared space)

| ID | Steps | Expected |
|---|---|---|
| F1 | Upload a file to Public on A | B's Files lists it with A's marker |
| F2 | Same path on A and B | Listed once, with both markers |
| F3 | Get a file only on A to B | Arrives on B, same SHA-256; then listed on both |
| F4 | 10 MB binary from A to B | Same SHA-256; transfer completes |
| F5 | Delete everywhere on A | Gone from B's list and folder within 10 s, also from the browser cache; listed in Recently deleted on both |
| F6 | Stop A | A's files stay listed with the offline marker; opening one says "A is offline" |
| F7 | Make a folder on A, refresh B | Folder listed |
| F8 | Private files of B with A `public` | Never listed on A, not even in the cache |
| F10 | Private files of B with A `full`, wait 70 s | Listed on A as on B, content not copied to A until it Gets them |
| F9 | Attach a file to a chat that runs on B | The agent on B can read it |
| F11 | Get `n.txt` on B; a program changes it in B's folder | A's file has the new text < 15 s after the file is 2 s old; Previous versions on A offers the earlier one, Restore brings it to both |
| F12 | A program renames a file, then a folder, in A's folder | Renamed on B, nothing left under the old name |
| F13 | B offline; Delete everywhere on A; start B | The file leaves B's folder. The same, but B edits the file while offline: it comes back on A with B's text |
| F14 | A and B both offline to each other edit one file | Both texts stay, one under the name with the device's name in it |
| F15 | Remove from this device on B, file also on A; then on A | B: gone from the folder, listed as on A. A: refused with the reason (the last copy) |
| F16 | Turn on Public storage on C | C gets all Public files, earlier versions and deleted files from now on; A off, B still Gets from C |
| F17 | Move B's files folder away (an unplugged drive), wait 90 s, put it back | Nothing is deleted anywhere; B goes on |
| F18 | Period to 7 days on A | Same value on B and C; a guest cannot change it |
| F19 | C runs an older version | Its files are listed; nothing is deleted or renamed on it unless the user does that while it is online; after the update the same content at one path is one file, different content is kept twice |
| F20 | `DELETE /api/files/public?path=link/x` where a program made `link` a link out of the folder; the same with `.octo-versions/<hash>` | 4xx, nothing outside the folder and no kept version is touched |

## 7. Private files (one list) and storage

Spec: [files.md](files.md) "Private as built". A, B `full`; C and D without access, Private storage on for C (a phrase exists). `L(n)` = `GET /api/spaces/private` on n, `Get` = `POST /api/files/fetch`, `content` = `GET /api/files/private/content?path=`. Compare content by SHA-256.

| ID | Steps | Expected |
|---|---|---|
| H1 | A uploads Private `docs/a.txt` and a 10 MB file | L(B) lists both < 5 s, on A, not here; content 409 or 404 on B until it Gets them, then the same SHA; L shows both holders on A and B |
| H2 | The same for D (no access, no storage) and C (storage) | L(C), L(D) list only their own; `GET /api/nodes/<A>/files/private`, `.../spaces/private`, `.../sync/private-store/state` and Get from D are refused; no file name or text of A in C's or D's data dir, log, UI or `localStorage` (`grep -r`) |
| H3 | A adds a file and goes off as soon as `GET /api/storage/<C>` on A says `done == total`; B Gets it | B gets it from C, same SHA |
| H4 | Storage on C and D; C off; A adds a file, A off, C on; B Gets with D off | C gets the file through a device with access or, once B has done a round, from D; B gets it |
| H5 | A edits `docs/a.txt` twice; B opens Previous versions and restores the first | Both devices show the first text; the others stay in Previous versions |
| H6 | B off; A Deletes everywhere; B on | Gone on B, in Recently deleted on both; Restore on B brings it back on both. The same, but B edited it while off: it comes back with B's text |
| H7 | Remove from this device on A with the only other copy on B, then on B | A: removed; B: refused (the last copy), unless C stores it |
| H8 | Turn C's storage off; A off; B Gets a file only C and A have | Listed, and B gets it. `GET /api/storage/<C>/only` names what only C has; `DELETE /api/storage/<C>` empties it, 409 while storage is on |
| H9 | Take access from B; then give it again | B: L empty of the others' files, its own stay; nothing new reaches it. With access again both lists are equal |
| H10 | Give C access, then take it with storage on | C lists and opens everything; afterwards it keeps listing what it had then (rule 5: access changes delete nothing) and hears of nothing new, and what it had is sealed in its store (H3 works) |
| H11 | Older data: start with v0.2.27 (`OCTO_BIN`), A and B `full`, Private files, a shared folder and a shared file, C with a vault; then this build on all | Every Private and shared file is in L of A and B with the same SHA, without a question; C's `<data>/vault` unchanged (file list and SHA), and H3 works with new uploads |
| H12 | Kill A with `SIGKILL` at random moments of the first start of H11, five times | Nothing missing in the end, nothing twice |
| H13 | Fill C's disk to the reserve (or `OCTO` data dir on a small loop device) | The card says no space left; it goes on once there is room |
| H14 | A new device joins with the recovery phrase through C, A and B off | Lists everything and Gets it from C |
| H15 | Restart all nodes and the relay after H5 to H10 | Same lists, versions and storage state |
| H16 | Turn on Auto-sync Private on B; add, edit and delete files on A; the same with A off and only C on | Everything comes to B by itself < 30 s, also from C; Public auto-sync of B is unchanged; C and D (switch on or off) get no names |
| H17 | Remove a file from B while auto-sync is on; edit it on A; restart B | It does not come back to B, also not its new version; a Get brings it |
| H18 | Turn it off on B; add a file on A | What was there stays, the new file is only listed |
| H19 | B's data dir on a small tmpfs, auto-sync on, a file on A that does not fit and one that does | The small one comes; the header says "Auto-sync waits, no space left"; with room again the other comes and the text goes back |

## 8. Web UI (Playwright, desktop and mobile viewports)

| ID | Steps | Expected |
|---|---|---|
| U1 | Reload A's UI with B and C online | Own chats and files < 1 s; B and C sections < 1 s from cache; sample the DOM every 100 ms for 5 s: no section disappears or reappears |
| U2 | Reload with B offline | B's sidebar row stays with a Reconnect button ("connecting" shows only while a connection is tried, up to 20 s); no raw error text anywhere, also not in the right panel |
| U3 | Reload while the remembered device is offline | The center shows something useful (not an empty "Start a thread" while chats exist) |
| U4 | Pair A and B entirely through the UI (Add device, Join a network, SAS card on both) | Same result as P1; both UIs show the other device without a reload |
| U5 | UI pairing where one side fails | The failing side shows an error; the other side does not show a new device |
| U6 | Settings, Network: open a device row (it opens in place), change Private access (on and off both ask) and the run agents switch, reload. Device page, Private storage: turn on (needed and free space shown), watch the upload, turn off, delete the stored files | Values persist and match the API; turning off keeps what is stored; the delete question names what only that device has |
| U7 | Files panel with A, B, C and one of them offline | One Public list, markers per device, "… is offline · Reconnect" line; "Connecting to …" while it is tried |
| U8 | Mobile width (390 px) for U1, U2, U7 | Usable, no overflow |

## Reporting

One row per case: ID, pass / fail, measured numbers, evidence (API output, screenshot path), issue link. Every failure gets a GitHub issue (English, steps to reproduce from this plan) and, where it is a bug in the code, a fix with a regression test.
