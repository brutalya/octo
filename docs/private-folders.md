# Private shared folders

Replaces 4b's "the whole Private space syncs to every full device". A device is either in Private (`full`, "mine") or a guest (`public`, #78); guests never see Private, not even folder names. Private data stays on the device it was made on unless the user shares a **folder** with chosen full devices.

## Model
- **Folder** `{id, name, creator, created_ts}`; `id` = 16 random bytes, base32. Created on one device (creator = its node id); sharing an existing Private directory converts it into a folder (its files move into the folder store, this device holds all of them).
- **Member records** `{folder, node_id, state: member|left|removed, ts, by}`, last writer wins by `(ts, by)` per `(folder, node)`, the #78 rules (newer only, a local decision always gets a `ts` above the one it replaces, nobody can add itself). Only nodes that are `full` for the deciding device can be added. Effective members = records in state `member` ∩ current `full` members (#78), so a trust change needs no folder record of its own.
- **Index entries** = 4b `SyncEntry {path, kind, size, modified, hash, rev, deleted}` per folder: Lamport rev per path, rename = tombstone + new entry with the same hash, delete = tombstone.
- **Holdings** `{folder, node, seq, hashes}`: the set of blob hashes a device physically holds. Single writer (the device itself), newest `seq` wins, so concurrent fetches on two devices never conflict. Holders of a file = members whose holdings contain its hash.
- **Listed** = live entry held by at least one effective member. This one pure rule covers leave, removal and downgrade: entries nobody reachable holds disappear, nothing names them.
- **Per-device settings** (local, never sent): `autosync` per folder, default off.
- **Storage per device**: `<data>/private/folders/<id>/` with `index.bin` (entries, member records, holdings, folder key; encrypted with the device's at-rest key like today's private index) and blobs by hash. The directory is created on the first upload or fetch there; before that the device keeps only the encrypted index, which every member needs to list the folder and apply deletes.

## Propagation
- Who may change what: any effective member may upload, mkdir, rename, delete and rename the folder (entry/folder LWW); add or remove members (record LWW); only a device itself writes its holdings and its `left` record.
- Pull, as 4b step 2: per folder shared with an online peer, `GET /api/sync/folders/:id/manifest` (entries, member records, holdings, folder record) -> `plan` -> adopt metadata always; fetch blobs only when `autosync` is on or the user asked; then publish new holdings. Triggers: session open, `{"t":"folder_hint", folder}` after a local change (debounced 1 s), every 60 s.
- Offline catch-up: on session open with a `full` peer, after #78's `member_log`, send `{"t":"folder_log", records}` with folder and member records of folders where that peer is (or was just removed as) a member. Records about a folder are never sent to a non-member.
- Serving: manifest and blob routes answer only a caller that is `full` and an effective member of that folder, checked again before every apply (as 4b).

## Delete, edit, leave, remove
- **Delete** = tombstone. Every device that holds the blob deletes its copy when it applies the tombstone, autosync on or off (no kept-but-unlisted files). Offline holders delete on catch-up. To keep a copy, "Move to Private" first.
- **Edit** (new hash at the same path): a device that held the previous version fetches the new one; others only update the entry.
- **Leave** (any member, for itself) or **remove** (any member, for another): record `left`/`removed`. The leaving or removed device, when it applies the record, moves every file it physically holds into its own Private space under `<folder name>/` (suffix ` (2)` on a clash) as ordinary unshared files, and drops the index, holdings and key. Remaining members drop its holdings; entries only it held stop being listed (rule above).

## Encryption and keys
- At rest: unchanged, each device's own key (`keys/private.key`); folder index and blobs are encrypted with it.
- In transit: IK sessions (E2EE) as today, plus every blob and manifest served for a folder is sealed with the **folder key** (XChaCha20-Poly1305, AD = folder id + epoch + hash), so only current members can read anything relayed, now or through a later relay mailbox.
- Folder key `{epoch, key}` (32 random bytes), sent over IK to each new member with its record (`{"t":"folder_key", folder, epoch, key}`), adopted only from a `full` effective member and only if newer (`(epoch, minter id)` breaks ties, fixing #78's equal-epoch weakness). Rotated on every leave, removal and downgrade: the device that wrote the record rotates; for a leave or a #78 change, the effective member with the smallest node id rotates when it applies it. Old copies are not re-encrypted.

## Trust (#78)
Downgrade to `public` or removal from the network removes the device from every folder at once (effective members), on every device that applies the trust record; folder members send that device its `removed` folder records (a downgraded device is not told by #78 itself) so it converts its held files and forgets the names. Upgrade to `full` adds it to nothing. Pairing a new full device adds it to nothing.

## Migration
On upgrade the device's current Private tree stays as its own unshared Private files; the 4b whole-space sync (`/api/sync/private/*`, `sync_hint`, private tombstones) is removed. Full devices already hold identical copies, so nothing is lost; the user shares one directory as a folder and deletes duplicates elsewhere. The membership `private_key`/`private_epoch` (never used for data) is retired: still read, no longer sent. The per-member "Private files" switch keeps meaning `full` and is relabelled "Mine". Mixed versions: an old node's pulls get 404 and retry; its Private changes stop reaching updated nodes; update all devices.

## API
Local only (the UI device's own folders, like Private today):
| Method | Path | Notes |
|---|---|---|
| GET | /api/folders | `[{id, name, creator, members: [node_id], autosync, present}]` |
| POST | /api/folders | `{name}` or `{from_path}` (share an existing Private dir) |
| PATCH | /api/folders/:id | `{name?, autosync?}` |
| POST | /api/folders/:id/members | `{node_id}` (must be `full`) |
| DELETE | /api/folders/:id/members/:node_id | remove another member |
| POST | /api/folders/:id/leave | 204 |
| GET | /api/folders/:id/files | listed entries `[{path, kind, size, modified, holders, here}]` |
| POST | /api/folders/:id/files?path=dir/ | multipart upload (50 MB) |
| POST | /api/folders/:id/fetch?path= | fetch a file or dir to this device from a holder |
| GET | /api/folders/:id/files/content?path= | only if held here |
| PATCH / DELETE | /api/folders/:id/files?path= | rename/move, delete (every holder) |
| POST | /api/folders/:id/dir?path= | mkdir |

Tunnel (node to node, `full` effective members only): `GET /api/sync/folders/:id/manifest`, `GET /api/sync/folders/:id/blob/:hash`.

## UI
Files panel, Private tab: this device's own Private files, then each folder as a top-level row with a share icon and its members' device names on hover. Inside a folder, the Public "one cloud" view: files not here are dimmed and name their holders, Get / Get all, Upload here, Auto-sync switch on the folder row. Folder menu: Share (dialog with a checkbox per `full` device, current members checked; unchecking removes), Rename, Leave (confirm: "Files not on this device will no longer be listed"). No folder index is cached in the browser.

## Out of scope
Read-only members, sharing with guests, nested shared folders, conflict copies (LWW stays), relay mailbox (4b step 3), threads (4c), re-encrypting existing copies, freeing a local copy while staying a member.

## Open questions (with recommendation)
1. Who may remove a member: creator only or any member? **Any member**: all members are the owner's own devices (same as #78), and creator-only leaves a folder stuck when the creator is lost or removed.
2. Delete: what happens to physical copies? **Deleted on every holder, autosync on or off**; kept-but-unlisted copies are not allowed. Keep a copy by moving it to Private first.
3. Does a member with autosync off store the folder index before any upload or download? **Yes, encrypted at rest**: needed to list the folder and apply deletes while other members are offline. "Appears physically" then means the file contents directory.
4. Files held only by an offline or departed member: listed? **Listed while it is an effective member (dimmed, offline); not listed once it left or was removed.**
5. Edit of a file a device holds with autosync off: keep the old version or follow? **Follow** (fetch the new version); a device that holds a path keeps it current.
6. Is the per-folder key needed now, given IK already encrypts transport? **Yes, seal served blobs and manifests with it**: cheap, makes rotation meaningful and is what a relay mailbox needs.
7. Migration: auto-create one shared folder from today's synced Private space? **No**: it would contradict "not to all devices by default". Existing files stay local; the user shares a directory explicitly.
8. Can an existing Private directory be shared in place? **Yes** (`from_path`): this is also the migration path.
9. Remove a local copy without leaving ("free up space")? **Later** (out of scope); first version: leave, or delete for everyone.
