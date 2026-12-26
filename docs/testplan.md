# Multi-device test plan

Release acceptance for everything that involves more than one device: pairing, presence, access (Private, agents), Public files, Private shares, and how the web UI behaves on reload and when a device is offline. Run on one machine with `scripts/sandbox.sh` (a private relay plus N nodes on loopback, each with its own data dir, HOME and the fake agent CLI). Never point it at a real node or relay.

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
| Share change on A (members, version, rename) in B's `/api/shares` | < 5 s while both online; < 10 s after B comes back |
| Autosync brings a new shared file to B | < 5 s after the upload |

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
| F10 | Unshared Private files of B with A `full`, wait 70 s | Not copied to A (no whole-space Private sync); A's Private tab shows only A's own files and shares |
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

## 7. Private shares

Spec: `docs/private-folders.md`. Continues from S1 (A, B, C all `full`) unless stated. On A create Private `docs/a.txt`, `docs/sub/b.txt` (1 MB random) and `notes/n.txt`. `S` = `/api/shares/<U>`; `fid(x)` = `file_id` of `x` in `GET S/files`; `sha(n, x)` = SHA-256 of `GET S/files/<fid(x)>/content` on node n. Edit = upload to an existing path. Every expectation holds on all listed devices (pass rule).

| ID | Steps | Expected |
|---|---|---|
| H1 | A: `POST /api/shares {from_path:"docs"}` -> U; `POST S/members {node_id:B}` | A: unit `folder`, mount `docs`, members [A, B]; `docs` no longer in `/api/files/private` but shown in place in the Private tree; B: same id, name, members, mount `docs` < 5 s. Adding an unknown or `public` node id: 4xx, nothing stored on either |
| H2 | B: `GET S/files`; `GET .../content` of a.txt | All entries listed, `here: false`, holders [A], `online: true`; content 409; B's `<data>/private/shares/<U>/` holds `index.bin` only, no `blobs/` |
| H3 | B: `POST S/files/<fid(a.txt)>/fetch`; then `POST S/fetch?path=sub` | `sha(B, a.txt)` = SHA-256 of the original; holders [A, B] on both; `{fetched: 1}` for `sub` |
| H4 | B: `PATCH S {autosync:true}`; A uploads `docs/new.txt`, then edits a.txt | B fetches `new.txt` < 5 s; b.txt state unchanged; `sha(B, a.txt)` unchanged and file mtime unchanged (never replaced) |
| H5 | Continues H3. A edits a.txt | `sha(B, a.txt)` unchanged; on B a.txt has `outdated {by: A, renamed: false}`; on A not outdated; `GET S/files/<fid>` lists both versions with their holders on both |
| H6 | Continues H5. B: `POST .../update {ver}` | `sha(B)` = `sha(A)`; `outdated` cleared; holders of the new version [A, B] on both |
| H7 | Continues H5 (fresh). B: `POST .../keep {ver}`; then A edits again | After keep: no marker, `sha(B)` unchanged; after the second edit the marker is back, for the newest version only |
| H8 | Continues H5 (fresh). B: `POST .../copy {ver}` twice | Returns `docs/a (<A>).txt`, then `... (2)`; each is a new entry held by B with A's new SHA; B's a.txt unchanged; A lists both, not here |
| H9 | Continues H3. A: `PATCH S/files/<fid(a.txt)> {path:"a2.txt"}`; B Apply (`update`), fresh run B Keep | B's file stays `a.txt` with `outdated {renamed: true, path: "a2.txt"}`; Apply renames it, SHA unchanged; Keep removes the marker until a later version. A renaming `sub` while not holding all of it: 409 |
| H10 | Continues H4. B: `DELETE S/files/<fid(a.txt)>`; wait 70 s; then B Get | A's copy untouched; a.txt still listed on both, holders [A]; autosync does not fetch it back (skip); explicit Get brings it back and clears skip. A deletes a file only A holds: unlisted on A and B. A deletes a file B also holds: still listed, holders [B] |
| H11 | File held only by A; stop A; B lists and Gets; start A | Listed on B with `online: false` (dimmed, A marked offline); Get 502 with a readable error; `online: true` < 10 s after A is back |
| H12 | Continues H1. B: `POST S/members {node_id:C}`; stop B; C Gets `sub/b.txt` | Members [A, B, C] on all three < 5 s (A learns C from B); C lists all of A's files; the Get succeeds with B stopped (direct from A), same SHA; holders [A, C] on A, C, and on B after it starts |
| H13 | Continues H12. Stop B; A edits a.txt, renames b.txt, uploads `x.txt`; start B | B shows the new versions, the rename and x.txt < 10 s after it is online, its own copies untouched |
| H14 | Continues H12. A: `DELETE S/members/<C>`; A uploads `y.txt`; B Gets it | Members [A, B] on A and B; C: unit gone from `/api/shares`, files it held are in `/api/files/private` under `docs/` with the same SHA, others not; C: `GET /api/nodes/<A>/sync/shares/<U>/manifest` and `/blob/<hash>` 403; B gets y.txt (rotated key reached B). Rotation itself: `octo-server` test `removal_reaches_every_device_rotates_and_the_removed_keeps_its_files`. With C offline at removal: same result on C's next session |
| H15 | Continues H12. C fetches x.txt only it holds; C: `POST S/leave` | 204; members [A, B] on A and B; C keeps its held files as Private; x.txt no longer listed on A and B |
| H16 | Continues H12. A: B's trust to `public`; then A uploads `z.txt` and renames U | B removed from U on A and C < 5 s without a unit record from the user; B: `/api/shares` empty, held files kept as Private; B never receives z.txt, the new unit name or member list (B's API and `grep -r` of its data dir and log). Trust back to `full`: B is in no unit |
| H17 | A: `POST /api/shares {from_path:"notes/n.txt"}`, add B; A edits n.txt; B Save as copy | Unit `file`, mount `notes` on A, top level on B; upload of another path or mkdir into it 4xx; the edit is a new version; the copy is an ordinary unshared Private file on B, not in `S/files` |
| H18 | Continues H12. From B: `GET`/`POST /api/nodes/<A>/shares`, `.../shares/<U>/files`, `.../shares/<U>/members`; a full non-member: `GET /api/nodes/<A>/sync/shares/<U>/manifest` | All 403; nothing changes on A. Unknown unit id on the sync route: 404 |
| H19 | Fresh sandbox: A, B `full`, C joins as `public`. A shares `docs` with B; A tries to add C; use all three UIs | Adding C 4xx; C: `/api/shares` empty, no `private/shares/<U>` dir, no unit or file name in its data dir, log, UI or browser `localStorage`. A's and B's `localStorage` hold no unit or file names either |
| H20 | After H7, H10, H14: restart A, B, C and the relay | Same `/api/shares` (members, autosync, mount) and `S/files` (here, holders, outdated) as before; kept versions show no marker, skipped files are not fetched; C still out; a new change still propagates |
| H21 | Names: `POST /api/shares {name}` and `PATCH S {name}` with `""`, `.`, `..`, `a/b`, `a\b`, a control char; `from_path` `../x` or absolute; upload `?path=../`; rename to `../x`; share a folder that contains or lies in a unit | All 4xx; nothing on disk, nothing sent. A received unsafe name (id used instead): `octo-core` test `unsafe_unit_names_never_become_paths` |
| H22 | `OCTO_BIN=<v0.2.17 build> sandbox up`, pair A and B `full`, Private files on both (old sync); restart both with the current build | `/api/files/private` on each identical to before (paths, SHA-256); no units; `GET /api/sync/private/manifest` 404 locally and through `/api/nodes/<id>/`; a new Private file on A is not on B after 70 s; "Mine" matches `full`. Only A upgraded: B's old pulls get 404, no crash, nothing deleted on either |
| H23 | UI on A: Share on `docs`, check B; on B open the Private tab | Dialog offers only Mine devices; share icon with members on hover on both; unchecking B asks "Remove B from this folder" |
| H24 | UI on B: unit menu and rows | Files not here dimmed with holders (offline marked); Get / Get all / Upload here / Auto-sync work as in H3, H4; shared files not offered as chat attachments |
| H25 | UI on B after H5 and H9 | "newer on A" with Update / Keep mine / Save as copy; "renamed on A" with Apply / Keep; Versions lists holders per version; Delete confirms "Removes the copy on this device" (or "No other device has this file"); Leave confirms first |
| H26 | Mobile width (390 px) for H23-H25 | Usable, no overflow |

## 8. Web UI (Playwright, desktop and mobile viewports)

| ID | Steps | Expected |
|---|---|---|
| U1 | Reload A's UI with B and C online | Own chats and files < 1 s; B and C sections < 1 s from cache; sample the DOM every 100 ms for 5 s: no section disappears or reappears |
| U2 | Reload with B offline | B's sidebar row stays with a Reconnect button ("connecting" shows only while a connection is tried, up to 20 s); no raw error text anywhere, also not in the right panel |
| U3 | Reload while the remembered device is offline | The center shows something useful (not an empty "Start a thread" while chats exist) |
| U4 | Pair A and B entirely through the UI (Add device, Join a network, SAS card on both) | Same result as P1; both UIs show the other device without a reload |
| U5 | UI pairing where one side fails | The failing side shows an error; the other side does not show a new device |
| U6 | Settings, Network: open a device row (it opens in place), change Private access (on and off both ask) and the run agents switch, reload. Device page, Private storage: turn on (needed and free space shown), watch the uploads, restore, turn off, delete the stored files | Values persist and match the API; turning off keeps what is stored; the delete question names what only that device has |
| U7 | Files panel with A, B, C and one of them offline | One Public list, markers per device, "… is offline · Reconnect" line; "Connecting to …" while it is tried |
| U8 | Mobile width (390 px) for U1, U2, U7 | Usable, no overflow |

## Reporting

One row per case: ID, pass / fail, measured numbers, evidence (API output, screenshot path), issue link. Every failure gets a GitHub issue (English, steps to reproduce from this plan) and, where it is a bug in the code, a fix with a regression test.
