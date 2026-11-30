# Private shared folders

Replaces 4b's "the whole Private space syncs to every full device". A device is either in Private (`full`, "mine") or a guest (`public`, #78); guests never see Private, not even names. Private data stays on the device it was made on unless the user shares a **folder or a single file** with chosen full devices.

## Model
- **Share unit** `{id, kind: folder|file, name, creator, created_ts}`; `id` = 16 random bytes, base32. A `folder` unit holds a tree; a `file` unit holds exactly one file (edits and renames only, nothing added). Any existing Private folder or file can be shared in place; its files move into the unit store and this device holds all of them. A new empty folder unit can also be created.
- **Mount** (local, never sent): where the unit appears in this device's Private tree. Default: the path it was shared from on the sharer, top level elsewhere (suffix ` (2)` on a clash). A shared file is shown in place in the Private tree like any file, with a share icon.
- **One member list per unit**: member records `{unit, node_id, state: member|left|removed, ts, by}`, last writer wins by `(ts, by)` per `(unit, node)`, the #78 rules (newer only, a local decision always gets a `ts` above the one it replaces, nobody can add itself). Only nodes that are `full` for the deciding device can be added. A device added by any member joins the whole unit and fetches from any holder directly. Effective members = records in state `member` ∩ current `full` members (#78), so a trust change needs no unit record of its own.
- **Entries** `{file_id, path, kind, size, modified, hash, ver, history}` per unit, keyed by a stable random `file_id`. `ver = (ts, by)`; `history` = ancestor `ver`s, last 32 kept. An upload, edit or rename writes a new version of the entry. No tombstones: entries are never deleted, only stop being listed.
- **Holdings** `{unit, node, seq, files: {file_id: hash}}`: the files and versions a device physically holds. Single writer (the device itself), newest `seq` wins, so concurrent fetches on two devices never conflict. Holders of a file = effective members whose holdings contain its `file_id`.
- **Listed** = entry held (any version) by at least one effective member. This one pure rule covers local delete, leave, removal and downgrade: an entry nobody holds is gone, nothing names it. Entries held only by an offline member are listed dimmed while it remains a member. Unlisted entries may be pruned locally; one re-adopted from a peer's manifest is harmless, the rule still applies.
- **Per-device settings** (local, never sent): `autosync` per unit (default off), mount path, `skip` set (file ids deleted here, see below).
- **Storage per device**: `<data>/private/shares/<id>/` with `index.bin` (unit record, entries, member records, holdings, unit key; encrypted with the device's at-rest key like today's private index) and blobs by hash. A member stores the encrypted index from the moment it is added, before its first transfer, so it can list the unit and accept edits and membership changes while others are offline; the blob directory is created on the first upload or fetch.

## Propagation
- Who may change what: any effective member may upload, mkdir, edit, rename/move and rename the unit (entry/unit LWW), and add or remove any other member (record LWW); only a device itself writes its holdings and its `left` record.
- Pull, as 4b step 2: per unit shared with an online peer, `GET /api/sync/shares/:id/manifest` (unit record, entries, member records, holdings) -> `plan` -> adopt metadata always; fetch blobs when `autosync` is on (except `skip`), when the user asked, or to keep a held file current (below); then publish new holdings. Triggers: session open, `{"t":"share_hint", unit}` after a local change (debounced 1 s), every 60 s.
- Offline catch-up: on session open with a `full` peer, after #78's `member_log`, send `{"t":"share_log", records}` with unit and member records of units where that peer is (or was just removed as) a member. Records about a unit are never sent to a non-member.
- Serving: manifest and blob routes answer only a caller that is `full` and an effective member of that unit, checked again before every apply (as 4b).

## Delete, edit, leave, remove
- **Delete is local only**: removes this device's copy and drops it from its holdings; nothing is sent but the new holdings. The file stays listed while any effective member holds it; when no one holds it, it is gone. The file id goes into `skip` so autosync does not fetch it back; an explicit Get clears it. Deleting is also how a member frees local space without leaving.
- **Edit and rename/move**: a new version of the entry. Every holder, autosync on or off, keeps the files it holds current: it fetches the new content (or renames locally) and republishes holdings. Non-holders only update the entry.
- **Conflicts** (v1): the newest version wins when one descends from the other (`history`). Two concurrent content edits (neither has the other in `history`): keep both; the earlier keeps the path, the later becomes a new entry `<name> (conflict <device>).<ext>` (device = name of the device that wrote it, `file_id` derived from the original id and its `ver`). Every device derives the same result from the two versions; no extra record. A concurrent rename and content edit merge (path from one, content from the other); concurrent renames: newest wins.
- **Leave** (any member, for itself) or **remove** (any member, for any other): record `left`/`removed`. The departing device, when it applies the record, keeps every file it physically holds at its mount as ordinary unshared Private files, and drops the index, holdings and key. The unit stays shared among the remaining members, who drop its holdings; entries only it held stop being listed.

## Encryption and keys
- At rest: unchanged, each device's own key (`keys/private.key`); unit index and blobs are encrypted with it.
- In transit: IK sessions (E2EE) as today, plus every blob and manifest served for a unit is sealed with the **unit key** (XChaCha20-Poly1305, AD = unit id + epoch + hash), so only current members can read anything relayed, now or through a later relay mailbox.
- Unit key `{epoch, key}` (32 random bytes), sent over IK to each new member with its record (`{"t":"share_key", unit, epoch, key}`), adopted only from a `full` effective member and only if newer (`(epoch, minter id)` breaks ties, fixing #78's equal-epoch weakness). Rotated on every leave, removal and downgrade: the device that wrote the record rotates; for a leave or a #78 change, the effective member with the smallest node id rotates when it applies it. Old copies are not re-encrypted.

## Trust (#78)
Downgrade to `public` or removal from the network removes the device from every unit at once (effective members), on every device that applies the trust record; members send that device its `removed` records (a downgraded device is not told by #78 itself) so it keeps its held files as unshared Private files and forgets the rest. Upgrade to `full` adds it to nothing. Pairing a new full device adds it to nothing.

## Migration
No auto-migration. On upgrade each device keeps its current Private tree as its own unshared Private files; the 4b whole-space sync (`/api/sync/private/*`, `sync_hint`, private tombstones) is removed. Nothing is lost: full devices already hold their copies; the user shares what they want and deletes duplicates. The membership `private_key`/`private_epoch` (never used for data) is retired: still read, no longer sent. The per-member "Private files" switch keeps meaning `full` and is relabelled "Mine". Mixed versions: an old node's pulls get 404 and retry; its Private changes stop reaching updated nodes; update all devices.

## API
Local only (the UI device's own units, like Private today):
| Method | Path | Notes |
|---|---|---|
| GET | /api/shares | `[{id, kind, name, creator, members: [node_id], autosync, mount}]` |
| POST | /api/shares | `{from_path}` (share an existing Private folder or file in place) or `{name}` (new empty folder) |
| PATCH | /api/shares/:id | `{name?, autosync?, mount?}` |
| POST | /api/shares/:id/members | `{node_id}` (must be `full`) |
| DELETE | /api/shares/:id/members/:node_id | stop sharing with another member |
| POST | /api/shares/:id/leave | 204 |
| GET | /api/shares/:id/files | listed entries `[{file_id, path, kind, size, modified, holders, here, online}]` |
| POST | /api/shares/:id/files?path=dir/ | multipart upload (50 MB); folder units only, or replace the file of a file unit |
| POST | /api/shares/:id/fetch?path= | fetch a file or dir to this device from a holder (clears `skip`) |
| GET | /api/shares/:id/files/content?path= | only if held here |
| PATCH | /api/shares/:id/files?path= | rename/move (a new version) |
| DELETE | /api/shares/:id/files?path= | delete this device's copy only |
| POST | /api/shares/:id/dir?path= | mkdir (folder units) |

Tunnel (node to node, `full` effective members only): `GET /api/sync/shares/:id/manifest`, `GET /api/sync/shares/:id/blob/:hash`.

## UI
Files panel, Private tab: one tree of this device's Private files with shared folders and files in place at their mounts, marked with a share icon; members' device names on hover. Inside a shared folder, the Public "one cloud" view: files not here are dimmed and name their holders (offline holders marked), Get / Get all, Upload here, Auto-sync switch on the folder row. Share menu on any Private folder or file: Share (dialog with a checkbox per `full` device, current members checked; unchecking stops sharing with it), Rename, Leave (confirm: "Files not on this device will no longer be listed"). Delete confirm: "Removes the copy on this device"; when no other member holds it: "No other device has this file". No unit index is cached in the browser.

## Out of scope
Read-only members, sharing with guests, nested shares, relay mailbox (4b step 3), threads (4c), re-encrypting existing copies, delete everywhere, version history, turning a file unit into a folder.

## Decisions
1. **Stop sharing**: any member may stop sharing with any other member. What each device already downloaded stays; the unit keeps being shared among the remaining devices. One member list per unit (model above; see Still open).
2. **Delete is local only**: removes this device's copy and its holding. Listed while any effective member holds it; gone when no one does. No tombstones.
3. **Index before transfer**: a member without autosync stores the encrypted index from the moment it is added.
4. **Offline holders**: files held only by an offline member are listed dimmed while it remains a member; not after it leaves or is removed.
5. **Edits propagate**: a holder, autosync on or off, keeps the files it holds current. v1 rule (proposed): newest version wins; two concurrent edits keep both, the later as `<name> (conflict <device>).<ext>`.
6. **Unit key**: per unit, XChaCha20-Poly1305, rotated on removal, leave and downgrade; seals served blobs and manifests.
7. **No auto-migration**: whole-space Private sync is removed; each device keeps its current Private files as its own.
8. **Share in place**: any existing Private folder or single file can be shared in place; a shared file is a unit containing one file, shown in place in the Private tree.
9. **Free local space**: a local delete (2); no separate feature.

## Still open
1. **One member list per unit** (proposed, awaiting confirmation): a device added by any member joins the whole unit and fetches from any holder directly. Rejected alternative: pairwise links where files reach a device only via an intermediate holder, because each device would see a different folder.
2. **Rename/move propagation**: proposed yes, like an edit (holders rename their copies).
3. **Delete everywhere** (future): an explicit button that asks every holder to drop its copy.
4. **Version history** (later): keep previous versions per file, "like git"; `history` already records ancestry.
