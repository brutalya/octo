# Private shared folders

Replaces 4b's "the whole Private space syncs to every full device". A device is either in Private (`full`, "mine") or a guest (`public`, #78); guests never see Private, not even names. Private data stays on the device it was made on unless the user shares a **folder or a single file** with chosen full devices.

**File immunity**: nothing a device holds is ever changed by another device. Other devices only add versions to the index; each holder decides what happens to its own copy.

## Model
- **Share unit** `{id, kind: folder|file, name, creator, created_ts}`; `id` = 16 random bytes, base32. A `folder` unit holds a tree; a `file` unit holds exactly one file (new versions only, nothing added). Any existing Private folder or file can be shared in place; its files move into the unit store and this device holds all of them. A new empty folder unit can also be created.
- **Mount** (local, never sent): where the unit appears in this device's Private tree. Default: the path it was shared from on the sharer, top level elsewhere (suffix ` (2)` on a clash). A shared file is shown in place in the Private tree like any file, with a share icon.
- **One member list per unit**: member records `{unit, node_id, state: member|left|removed, ts, by}`, last writer wins by `(ts, by)` per `(unit, node)`, the #78 rules (newer only, a local decision always gets a `ts` above the one it replaces, nobody can add itself). Only nodes that are `full` for the deciding device can be added. A device added by any member joins the whole unit; a device removed by any member leaves it on every device. Effective members = records in state `member` ∩ current `full` members (#78), so a trust change needs no unit record of its own.
- **Entries** `{file_id, kind, versions}` per unit, keyed by a stable random `file_id`. A version is `{ver, parent, path, size, modified, hash}` with `ver = (ts, by)` and `parent` = the version it was made from (none for the first). An upload, edit or rename/move adds a version; nothing else changes an entry. Divergent versions (two made from the same parent) are just versions on different devices; nothing is merged. No tombstones.
- **Holdings** `{unit, node, seq, files: {file_id: ver}}`: which version of each file a device physically holds. Single writer (the device itself), newest `seq` wins, so concurrent fetches on two devices never conflict. Holders of a file = effective members whose holdings contain its `file_id`.
- **Listed** = entry with at least one version held by an effective member; shown as its newest held version (by `ver`). Per-device versions are shown in the file's details. Entries held only by an offline member are listed dimmed while it remains a member. Versions and entries no effective member holds are gone and may be pruned locally; one re-adopted from a peer's manifest is harmless, the rule still applies. This one pure rule covers local delete, leave, removal and downgrade.
- **Outdated**: this device holds version `v` of a file and a newer held version exists that was not dismissed here. Shown as "newer on <device>" (content changed) or "renamed on <device> to <name>" (path only).
- **Per-device settings** (local, never sent): `autosync` per unit (default off), mount, `skip` set (file ids deleted here), `kept` set (`(file_id, ver)` dismissed with Keep mine).
- **Storage per device**: `<data>/private/shares/<id>/` with `index.bin` (unit record, entries, member records, holdings, unit key; encrypted with the device's at-rest key like today's private index) and blobs by hash. A member stores the encrypted index from the moment it is added, before its first transfer, so it can list the unit and accept new versions and membership changes while others are offline; the blob directory is created on the first upload or fetch.

## Propagation
- Who may change what: any effective member may upload, mkdir, add versions (edit, rename/move), rename the unit (unit LWW), and add or remove any other member (record LWW); only a device itself writes its holdings and its `left` record.
- Pull, as 4b step 2: per unit shared with an online peer, `GET /api/sync/shares/:id/manifest` (unit record, entries, member records, holdings) -> `plan` -> adopt metadata always; fetch blobs only when the user asked (Get, Update, Save as copy) or autosync is on; then publish new holdings. Triggers: session open, `{"t":"share_hint", unit}` after a local change (debounced 1 s), every 60 s.
- **Autosync** only downloads files this device does not hold yet (newest held version, except `skip`). It never replaces or renames an existing local file.
- Transfers are always direct from a holder, never relayed through another member.
- Offline catch-up: on session open with a `full` peer, after #78's `member_log`, send `{"t":"share_log", records}` with unit and member records of units where that peer is (or was just removed as) a member. Records about a unit are never sent to a non-member.
- Serving: manifest and blob routes answer only a caller that is `full` and an effective member of that unit, checked again before every apply (as 4b).

## Delete, versions, leave, remove
- **Delete is local only**: removes this device's copy and drops it from its holdings; nothing is sent but the new holdings. The file stays listed while any effective member holds it; when no one holds it, it is gone. The file id goes into `skip` so autosync does not fetch it back; an explicit Get clears it. Deleting is also how a member frees local space without leaving.
- **Edit or rename/move** on device X adds a version with `parent` = the version X held (an edit of an outdated copy is just another version). Other holders keep their copy untouched and see it as outdated, with:
  - **Update** (content) / **Apply** (rename): replace or rename the local copy to the newer version, then republish holdings.
  - **Keep mine** / **Keep**: add `(file_id, ver)` to `kept`; the marker returns only for a later version.
  - **Save as copy** (content): fetch the newer version next to the local file as `<name> (<device>).<ext>` (device = name of the device that made it, ` (2)` on a clash). In a folder unit it is a new entry held here; in a file unit it is an ordinary unshared Private file.
- **Leave** (any member, for itself) or **remove** (any member, for any other; removes it on all devices): record `left`/`removed`. The departing device, when it applies the record, keeps every file it physically holds, at the version it holds, at its mount as ordinary unshared Private files, and drops the index, holdings and key. The unit stays shared among the remaining members, who drop its holdings; versions only it held stop being listed.

## Encryption and keys
- At rest: unchanged, each device's own key (`keys/private.key`); unit index and blobs are encrypted with it.
- In transit: IK sessions (E2EE) as today, plus every blob and manifest served for a unit is sealed with the **unit key** (XChaCha20-Poly1305, AD = unit id + epoch + hash), so only current members can read anything relayed, now or through a later relay mailbox.
- Unit key `{epoch, key}` (32 random bytes), sent over IK to each new member with its record (`{"t":"share_key", unit, epoch, key}`), adopted only from a `full` effective member and only if newer (`(epoch, minter id)` breaks ties, fixing #78's equal-epoch weakness). Rotated on every leave, removal and downgrade: the device that wrote the record rotates; for a leave or a #78 change, the effective member with the smallest node id rotates when it applies it. Old copies are not re-encrypted.

## Trust (#78)
Downgrade to `public` or removal from the network removes the device from every unit at once (effective members), on every device that applies the trust record; members send that device its `removed` records (a downgraded device is not told by #78 itself) so it keeps its held files as unshared Private files and forgets the rest. Upgrade to `full` adds it to nothing. Pairing a new full device adds it to nothing.

## Migration
No auto-migration. On upgrade each device keeps its current Private tree as its own unshared Private files; the 4b whole-space sync (`/api/sync/private/*`, `sync_hint`, private tombstones) is removed. Nothing is lost: full devices already hold their copies; the user shares what they want and deletes duplicates. The membership `private_key`/`private_epoch` (never used for data) is retired: still read, no longer sent. The per-member "Private files" switch keeps meaning `full` and is relabelled "Mine". Mixed versions: an old node's pulls get 404 and retry; its Private changes stop reaching updated nodes; update all devices.

## API
Local only (the UI device's own units, like Private today), except `POST /api/shares/:id/files/:file_id/fetch` which a `full` effective member may also invoke on a chat node through the tunnel to bring a missing shared file before attaching:
| Method | Path | Notes |
|---|---|---|
| GET | /api/shares | `[{id, kind, name, creator, members: [node_id], autosync, mount}]` |
| POST | /api/shares | `{from_path}` (share an existing Private folder or file in place) or `{name}` (new empty folder) |
| PATCH | /api/shares/:id | `{name?, autosync?, mount?}` |
| POST | /api/shares/:id/members | `{node_id}` (must be `full`) |
| DELETE | /api/shares/:id/members/:node_id | remove that device from the unit on all devices |
| POST | /api/shares/:id/leave | 204 |
| GET | /api/shares/:id/files | listed entries `[{file_id, path, kind, size, modified, holders, here, online, outdated: {ver, by, renamed}?}]` |
| GET | /api/shares/:id/files/:file_id | details: versions with their holders, the version here |
| POST | /api/shares/:id/files?path=dir/ | multipart upload (50 MB); a new file, or a new version when the path is an existing file |
| POST | /api/shares/:id/files/:file_id/fetch | fetch the newest held version to this device (clears `skip`); dirs via `?path=` on `/fetch` |
| POST | /api/shares/:id/files/:file_id/update | `{ver}`: replace or rename the local copy to that version |
| POST | /api/shares/:id/files/:file_id/keep | `{ver}`: dismiss that version here |
| POST | /api/shares/:id/files/:file_id/copy | `{ver}`: Save as copy |
| GET | /api/shares/:id/files/:file_id/content | only if held here (the local version) |
| PATCH | /api/shares/:id/files/:file_id | `{path}`: rename/move (a new version) |
| DELETE | /api/shares/:id/files/:file_id | delete this device's copy only |
| POST | /api/shares/:id/fetch?path= | fetch a dir's files not held here |
| POST | /api/shares/:id/dir?path= | mkdir (folder units) |

Tunnel (node to node, `full` effective members only): `GET /api/sync/shares/:id/manifest`, `GET /api/sync/shares/:id/blob/:hash`, `POST /api/shares/:id/files/:file_id/fetch`.

## UI
Files panel, Private tab: one tree of this device's Private files with shared folders and files in place at their mounts, marked with a share icon; members' device names on hover. Inside a shared folder, the Public "one cloud" view: files not here are dimmed and name their holders (offline holders marked), Get / Get all, Upload here, Auto-sync switch on the folder row. Outdated files show "newer on <device>" with Update / Keep mine / Save as copy, or "renamed on <device> to <name>" with Apply / Keep. File details list each device's version. Share menu on any Private folder or file: Share (dialog with a checkbox per `full` device, current members checked; unchecking confirms "Remove <device> from this folder"), Rename, Leave (confirm: "Files not on this device will no longer be listed"). Delete confirm: "Removes the copy on this device"; when no other member holds it: "No other device has this file". No unit index is cached in the browser.

## Out of scope
Read-only members, sharing with guests, nested shares, relay mailbox (4b step 3), re-encrypting existing copies, delete everywhere, version history, automatic merging, turning a file unit into a folder.

## Decisions
1. **One member list per unit** (confirmed): a device added by any member joins the whole unit; removing a device removes it from the unit on all devices ("Remove <device> from this folder"); there is no stop-sharing between just two members. What a removed device already downloaded stays with it. Transfers are always direct from a holder, never relayed.
2. **Delete is local only**: removes this device's copy and its holding. Listed while any effective member holds it; gone when no one does. No tombstones.
3. **Index before transfer**: a member without autosync stores the encrypted index from the moment it is added.
4. **Offline holders**: files held only by an offline member are listed dimmed while it remains a member; not after it leaves or is removed.
5. **File immunity**: nothing a device holds is changed by another device. Edits and renames add versions; other holders choose Update / Keep mine / Save as copy (Apply / Keep for renames). Nothing is merged or overwritten automatically; a copy appears only on Save as copy.
6. **Autosync** only downloads files not held here; it never replaces or renames a local file.
7. **Unit key**: per unit, XChaCha20-Poly1305, rotated on removal, leave and downgrade; seals served blobs and manifests.
8. **No auto-migration**: whole-space Private sync is removed; each device keeps its current Private files as its own.
9. **Share in place**: any existing Private folder or single file can be shared in place; a shared file is a unit containing one file, shown in place in the Private tree.
10. **Free local space**: a local delete (2); no separate feature.
11. **Mount and skip**: per-device placement (`mount`); a local delete adds the file to `skip`, an explicit Get clears it.

## Implementation (phase 1: backend)
Core: `octo_core::shares` (store and rules, no network). Node: `octo-server/src/node/shares.rs` (messages, pulls, serving); local API: `octo-server/src/shares_api.rs`. Choices where the spec left room, each the simplest one that keeps file immunity:
- **Storage**: `<data>/private/shares/<id>/index.bin` (AD `octo-share-index-v1|<id>`) also holds the per-device settings (`autosync`, `mount`, `skip`, `kept`); `blobs/<hash>` holds only the content of versions held here (AD `octo-share-blob-v1|<hash>`), both with the device key. Unshared Private files stay in the existing private store; sharing in place moves them, leaving moves them back. Every blob write happens under the same lock as the index change and the collection of unused blobs.
- **Mount**: a unit name must be one safe path component, not blank (renames and received names otherwise refused; a unit joined with an unsafe name gets its id as name and mount); a folder unit's mount is the folder path (elsewhere its name, ` (2)` on a clash); a file unit's mount is the parent folder of the file (top level elsewhere). Files of a unit left behind go to `<mount>/<path>` (top level if the mount is not a valid path), ` (2)` before the extension on a clash; a blob missing on disk is skipped and logged. Sharing in place is undone (originals written back, unit dropped) when the originals cannot be removed. No nested shares: a path inside a unit, or a folder holding one, cannot be shared (409).
- **Folders** are entries too (kind `dir`, held like files); getting or uploading a file also holds its parent folders. A folder rename adds a version for it and every entry below it, so it needs all of them here (409 "get the whole folder first").
- **Shown version**: the listing shows the version held here, else the newest held one (file immunity: the local name stays until Apply). `outdated` is `{ver, by, renamed, path}`, `by` = the device that made the newer version.
- **Sealing**: `epoch u64 BE || minter length u8 || minter || nonce || ciphertext`, AD `octo-share-seal-v1|<unit>|<epoch>|<minter>|<label>`, label = content hash or `manifest`. A receiver opens it only with its current key; anything else fails the pull, which is retried (the key arrives by catch-up).
- **Control messages** (IK, `0x01 || JSON`): `{"t":"share_log", unit, log: {unit, members}}` for every change (add, remove, leave, unit rename) and for catch-up, `{"t":"share_key", unit, epoch, minter, key}`, `{"t":"share_hint", unit}`. **Records are never relayed**: a device takes a member record only from its author (`by` = the sending device, authenticated by its IK session) while the author is an effective member here, and only with `ts` at most 10 minutes ahead of its own clock (a later stamp would win every future decision); the same holds for the unit name. Joining: a log for an unknown unit is taken only from a `full` sender that added this device (its record `by` = the sender); the sender's own membership is taken as it claims. So a device learns of a member when the device that added it (or the member itself, for `left`) tells it, directly or by catch-up. **Members it was not told about** (a device added by a member other than the creator does not hear the others' records from it): records about other devices that an effective member sends but did not write are only noted as *vouched*, never taken or sent on. A device's own `member` record is taken when that device presents it itself (in its log or its manifest, over its own session) and it equals the vouched one; neither alone is enough, so a removed device cannot present an old record and nobody adds itself. A device that takes a new member added by someone else sends it its own log and the current key (introduction); a lost introduction is made up by the session catch-up or by a pull (a joined device also pulls from vouched members, whose manifest presents them). Until then the member is not effective here; a key it minted is still taken from an effective member (minter vouched), and a key is stale only when it reached a device that is not `full` or has a `left`/`removed` record, not one not heard of yet. Logs and keys are applied in order by one worker per node. On session open: the full log of each unit the peer is an effective member of, then the current keys; a device that is not an effective member (left, removed, downgraded) only gets its own record and no unit name, also when it is told it was removed (`notice`). Records: a `member` record about the writer itself is accepted only as the creator's first record; `left` only from the device itself. Stamps, epochs and holdings `seq` from other devices are capped and all arithmetic on them saturates.
- **Keys**: a key records the effective members it was minted for. A rotation goes above every epoch seen, needs the current key (a device without it never mints one; removing a member then answers 409), and is sent to the remaining members only. A key is taken from an effective member, with a minter that is the sender or an effective member, at most 1,000,000 epochs above the highest seen. When the adopted key (or any log) shows that the key was minted for a device that is no longer an effective member (two removals at once: each remover's key reached the other's removed device), the effective member with the smallest id mints a new one for the current members; so does it after a `left`.
- **Trust (#78)**: when a device stops being `full` (downgrade, removal), the effective member with the smallest node id (holding the key) writes a `removed` record for it in every unit where it is a member, rotates, and sends the log to the members and only its own record to that device. Share messages still queued for a downgraded device are dropped. The record is what keeps a later upgrade from adding it back. Leaving or being removed from the network leaves every unit (held files are kept).
- **Departed units** keep a stub (unit and member records only), so a leave reaches members that were offline at the time on their next session.
- **Holdings `seq`** is `max(now ms, previous + 1)`: it keeps growing after a device left and joined again.
- **Pruning** of versions nobody holds is not done; they are just not listed.
- **Online**: `GET /api/shares/:id/files` pings the holders in the background (the `GET /api/nodes` rule), so `online` follows them.
- **API details**: `POST /api/shares` returns the unit; upload returns the listed entries; `POST .../copy` returns `{path}`; `POST /api/shares/:id/fetch?path=` returns `{fetched}` (files only, not folders). Errors: 404 unknown unit or entry, 400 invalid, 409 conflict (not held here, key mismatch, nested share), 403 not a member, 502 no holder reachable (`no device holding this file is online`). All `/api` answers carry `Cache-Control: no-store`; unknown `/api` paths are a JSON 404.
- **Old key**: the pairing welcome still carries the membership `private_key`, because the joiner reads it as the host's full-trust signal; no control message sends it and it is never rotated.
- The hub must be opened with the node id of `keys/node.key` (`Node::start` refuses otherwise): records and holdings are stamped with it.

## Implementation (phase 2: web)
`web/src/stores/shares.ts` (units and their listed files, in memory only), `web/src/lib/shareTree.ts` (units merged into the Private tree), `web/src/components/ShareDialog.tsx`, the Private tree in `FileTree.tsx`:
- A folder unit is a folder at its mount with a share icon (members on hover, an auto-sync icon when on); a file unit is a file in its mount folder with the same icon. Entries are shown like Public "one cloud" files: dimmed with their holders when not here, offline holders marked.
- Outdated rows say "newer on <device>" or "renamed on <device>" (new name on hover and in the menu); a click opens the choice instead of the file. Menu: Update / Keep mine / Save as copy, Apply / Keep, Get, Versions (each version with its holders), Rename, Delete (confirm: "Removes the copy on this device" or "No other device has this file").
- Unit menu: New folder, Upload here, Get all, Auto-sync, Share, Rename (unit name for every member, mount here), Leave (confirm). Share dialog: a checkbox per `full` device; on a unit, checking adds at once and unchecking asks "Remove <device> from this folder|file".
- Any unshared Private folder or file has Share (not a folder that contains a unit: no nested shares); the Private root menu offers New folder and Upload here.
- Shared files and shared folders have selection checkboxes and can be attached to Private chats on any device that is a member of the unit (`AttachmentRef` carries `unit` and `file_id`). Unit content and sizes are served only through unit routes to `full` effective members (never via `/api/files/private` path reads), and `POST /api/threads/:id/messages` through the tunnel verifies that the caller is an effective member of every attached share unit. If the chat device is a member and lacks a picked file, it fetches the file directly from an online holder (`POST /api/nodes/<id>/shares/:unit/files/:fid/fetch`) before attaching; the browser downloads nothing. Non-members are refused.

## Still open
1. **Delete everywhere** (future): an explicit button that asks every holder to drop its copy.
2. **Version history** (later): keep and browse previous versions per file, "like git".
