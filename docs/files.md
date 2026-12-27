# Files: rules, storage and plan

Accepted by the owner on 2026-12-25. All steps are built: both spaces work by these rules, see [Public as built](#public-as-built) and [Private as built](#private-as-built).

## Rules

This is the whole file logic. A feature that does not fit is solved in the UI or not built. Changing a rule needs the owner's explicit decision.

1. **One list per space.** Every device with access sees the same files, wherever the content is.
2. **A device has the content or it does not.** It gets it on request or by auto-sync. Removing it from a device changes nothing for the others, and the last copy cannot be removed this way.
3. **A storage device has everything.** It always holds all content of the spaces it keeps. Any number of devices can be storage, each complete on its own.
4. **A change makes a new version, never overwrites.** The newest is shown, the replaced one is kept for the period. Two devices changed the same file apart from each other: both stay in the list, the second as `<name> (<device>).<ext>`.
5. **Only Delete everywhere deletes.** The file is kept for the period (30 days by default, configurable), then it is gone. Settings, access changes, going offline, reinstalling or errors never delete.
6. **Public and Private follow the same rules.** They differ only in encryption and in who may read: devices and AI models.

Not built, by these rules: separate shared folders, sync settings per file, public links, joint editing, merging of contents.

## Public and Private

| | Public | Private |
|---|---|---|
| On a device | Ordinary files, open to other programs | Encrypted at rest |
| On a storage device | Ordinary files | Sealed; without Private access it cannot open them and sees no names |
| Devices that read it | Every member of the network | Members with Private access |
| AI models | Any, by the chat's rules | Local only, chats on the same device |

A file moves between the spaces only by an explicit action. Every read of Private for a model goes through one policy function in core that is given the reader, so finer rules can be added later in one place.

## Device properties

- **Private access**: on or off. Replaces the three levels (`none`, `stores`, `full`).
- **Storage**: Public and Private, two switches, independent of access. Changing access never touches stored data.
- **Auto-sync**: per space, set on the device itself, off by default (`public_sync`, `private_sync`). Every file comes by itself, but those the user removed from this device. Free space is checked before each file; while files do not fit, the list says so (`no_space`) and they are tried again. Turned off, what is here stays, and a device that holds a file still gets its next versions.
- **Period for deleted files and replaced versions**: one value for the network: none, 7, 30 (default) or 90 days.

Access, storage and the period are network-wide records: newest wins, set only by devices with Private access. On the wire Private storage stays `stores: true` next to `state`: `state: public, stores: true` is what the `stores` level writes today, so those devices become "no access, Private storage on" and nothing is uploaded again. Older nodes ignore `stores` next to `full`.

Private storage needs the master key, so turning it on without a recovery phrase starts with creating one.

## Engine

One engine in `octo-core` (`files/engine`), without network, disk or UI, for both spaces. It takes over the model of share units:

- **Entry**: a stable random `file_id` with versions `{ver, parents, path, size, modified, hash, device}`. More than one parent when the same content was at one path in several entries. A change, rename or move is a new version. A change is made from the version the device had: with an update still on its way, both stay. `ver` is always above its parent's, whatever the clock says.
- **Holdings**: which content each device and storage device has. Written only by its owner.
- **Deletion record**: `{file_id, seen, ts, by}`, `seen` = the versions known when it was made. `seen` lists the current versions and covers what they replaced; deleting one of two diverged versions leaves the other. A version not in `seen` (edited offline meanwhile) brings the file back: an edit beats a delete. The record stays after the content is gone, so a device that was away for long does not bring the file back.
- **Merge** is commutative and repeatable: the same records in any order give the same list.
- **Same path, different entries**: same content becomes one entry; otherwise both stay: the one that began first keeps the name, also after later edits, and the other gets its device's name. A file at a path that is also a folder gets it too. A name a device cannot store (letter case, reserved characters) gets a local name there; the list keeps the real one.

**What the user saw.** Names of files that share a path move on when one of them goes, so every action on a file carries the version shown; if another file or version is there now, it is refused. A restored file does not take the name of one that is there.

**Time.** Each device counts the period itself, from when it learned of the change. A wrong clock on another device cannot shorten it, and a jump of its own clock counts as one day at most. No record is refused because of its time: devices with different clocks would end with different lists.

**Last copy.** Before a device removes its copy, an online holder or storage device confirms that it has that content and keeps it until it has seen the remover's new holdings. It confirms only when it knows every version that needs the content. No confirmation, no removal. So two devices cannot each drop a file counting on the other. A device that lets go of old content by itself, with nobody asking, needs the answer of a storage device.

**Public on disk.** Agents and programs change these files directly, so the node looks for changes: a watcher, plus a scan (size and time, then hash) at start and on a timer. A new hash is a new version. Content changed through Octo is always kept. An edit by another program replaces the content before Octo sees it, so the old version comes from a storage device or another holder; keeping a second local copy of all Public would double its size. A file missing on disk counts as removed from this device, never as Delete everywhere. A missing or suddenly empty root (an unplugged drive) stops the scan and changes nothing, until the content is back or the folder is known to be really empty. The default folder inside Octo's data directory is on no such drive: when it is gone, it is made again and its files count as removed from this device; put back, they are found again.

## Public as built

`files/space.rs` joins the engine to the Public folder; `octo-server/src/node/files.rs` joins it to the other devices.

- **State.** `<data>/files/public.json` (records, holdings, what the disk showed last) and `<data>/files/network.json` (the period and which devices store Public). Content that no file shows (earlier versions, deleted files, what just arrived) is in `.octo-versions` in the Public folder, named by its hash, so it moves with the folder. The file `id` in it tells this folder from another one: with a new folder the state starts from what is there. A state that cannot be read is an error and is never started anew.
- **Looking.** A watcher and a scan every minute, and at once before an action on a file. A file saved less than 2 seconds ago waits; one saved again and again is a new version at most once a minute. A folder a program renames is a rename, if its files are otherwise unchanged.
- **First start.** The files that are there join the list. The same content at one path on two devices is one file; different content stays twice.
- **Between devices** (tunnel only, every member): `POST /api/public-sync/changes` (what changed since I asked last, with the settings), `GET .../blob/{hash}` (only by hash, resumes with `Range`), `POST .../confirm` (keep this until I removed mine) and `GET .../room`. After a change a device sends the hint `files_hint` and the others ask. Settings count only from a device that may manage the network.
- **An older device** answers 403 to these routes. Its files are read from its own list, auto-sync only adds what this device never had, and nothing is deleted or renamed there unless the user does it while it is online.
- **Local API** (never through the tunnel), `{space}` is `public` or `private`: `GET /api/spaces/{space}` (list), `DELETE /api/spaces/{space}?path=&version=`, `POST /api/spaces/{space}/{rename,remove,restore}`, `GET /api/spaces/{space}/{deleted,versions}`, `GET|PUT /api/public/period`, `GET /api/public/period/loses?days=`, `GET /api/public/storage/{node}`; `PATCH /api/nodes/{id}/storage {public}`. `version` is the one the user saw; another one there now is 409. `POST /api/files/fetch` takes a `version` too.
- **UI.** Files panel: Recently deleted in the menu of the space, Previous versions, Remove from this device and Delete everywhere in the menu of a file. Device page: the Storage card with a switch per space (this device: Public only). Settings, Files: the period.

## Private as built

`files/private_space.rs` is Private on a device with access, `files/sealed.rs` Private on a storage device without it; `octo-server/src/node/storage.rs` joins the two.

- **On a device with access.** `<data>/private/space/{state.bin, blobs/<random id>}`, encrypted with the key of the device. Nobody else writes there, so nothing is looked for. Private is exchanged between devices with access like Public, by the same routes under `/api/private-sync/`; a device without access gets 403 to all of them and hears no hints.
- **First start.** The device's own Private files and what it held of shared folders and files join the list; a shared folder goes to its name at the top. One source at a time: its old data is removed only after the new state was read back. A crash in between repeats the step. A source that cannot be read in full keeps its old data.
- **Shared folders are gone**: one Private for all devices with access.
- **On a storage device without access.** `<data>/private-store/{state.json, blobs/<id>, records/<device>.<rev>}`. Content and records are sealed under keys derived from the master key, ids of content are keyed hashes: the device sees sizes, counts and which device wrote records, no names. A storage device with access keeps Private like the others do, and has everything.
- **Who wrote it.** Every device that ever had access knows the master key and could seal records in the name of another. So records are signed with the key of the device that wrote them (its id is the hash of that key), and what a storage device says it has counts only for itself. Records of a device without access, or that left, only add files that this device alone made, at paths that are free: they replace and delete nothing.
- **Damage.** Content passed from one storage device to another is opened and checked on the way. A copy that does not open is read once more and reported (`damaged`, with the `stamp` of that copy) if another device has the content; it is then sent again, and the damaged one is kept until the new one is there. Content that cannot be read is tried again later and later, up to about two hours.
- **Rounds.** A device with access does one after a change (1 s), when the storage device connects, after its `store_hint` and every `storage_every`: it reads the records of the others, puts its own, sends what is missing and purges what is over. Routes, tunnel only, for a member with access that manages (others get 409): `/api/sync/private-store/{state, space, records/{node}, blob/{id}, stamp/{id}, confirm, damaged, purge, forget, stored}`. Writing needs storage on.
- **Turned off**, a storage device takes nothing more, but what it has still counts: it is listed and can be fetched. Only `DELETE /api/storage/{node}` (409 while on) removes it, after the user saw what no other device has.
- **Access given or taken.** With access, a storage device takes what it kept sealed into its own Private. When access is taken, it seals what it has first, if it stores; the files it had stay on it and in its own list; the others count only what is sealed. It hears of nothing new.
- **Local API**: `GET /api/storage/{node}` -> `{on, reachable, old_version, used, free, done, total, waits}` (`waits`: `offline`, `no_space`, `not_ready`, `old_version`, `no_phrase`, `error` or null), `GET /api/storage/{node}/only` -> `{files, bytes, old}` (what only it has), `DELETE /api/storage/{node}`. The rest as for Public.
- **The vault of 0.2.27 and older** (`<data>/vault`) is not converted and never deleted by Octo: the devices upload again. A file that is only in it does not appear in the list. It can be removed by hand once all devices show their files.

## Storage device

- Private content is sealed under a key derived from the master key, with ids that reveal nothing.
- Each device with access writes only its own sealed copy of the records; a reader opens all and merges them. No concurrent writes, and a stale copy hides nothing.
- What only another storage device has is passed on by a device with access, so each one is complete.
- A device purges only after merging all records on the storage device; if they changed since, it reads them again. If one cannot be read, nothing is purged; the records of a device that left the network can be dropped.
- **Nothing is removed because a list does not mention it.** `retain` (keep only these) is replaced by `purge` (delete these): only content of files deleted everywhere or versions replaced, after the period, used by no other entry. Each storage device is told separately, when it is online.
- Turning storage off stops uploads and keeps the data. "Delete stored files..." is a separate, confirmed action and names what is lost if other devices do not have it.
- With no storage device, deleted files and old versions stay on the devices that held them, for the same period.

## Sync

- Upload right after a change (debounced 1 s), on connect and on a timer. Only missing content is sent.
- A cut transfer repeats only the file it stopped in. Content is checked against its hash before it lands.
- Progress per device and storage: bytes done and total, last time up to date, the reason when it waits (offline, no space, old version).
- Get works from any online holder or storage device.
- Android works while the app does, with the foreground service from [stage5.md](stage5.md).

## Compatibility

- A node says which file engine it speaks. An older one is read as a plain holder through today's routes, and nothing is deleted or replaced on it automatically.
- The routes for an older one (`node/sync.rs`, Public only) stay as long as 0.2.27 is supported.
- Private is exchanged only between devices with this version or a newer one: an older one neither gets nor sends Private, and does not store it.
- An older storage device still deletes its vault when it stops storing. The UI asks to update it before turning storage off.
- Migrations keep the old data until the new state is written and checked, and can be run again after a crash.

## Limits

- Taking access away does not erase what a device already has. If its storage is full, or it crashes while it seals, files that only it had stay on that device alone.
- Content sealed before the recovery phrase was replaced stays on the storage device and takes space until the stored files are deleted. The devices upload everything again under the new one.
- A device with access that has not received the master key yet cannot read from storage devices.
- A storage device can withhold data or serve an old state; if it never had access, it can neither read nor forge Private.
- A device that had access still knows the master key. As a storage device it could read what is stored there later. Replace the recovery phrase after taking access from a device you do not trust.
- What a device changed just before its access was taken or it left, and no other device had heard of, does not reach the others, except new files at free paths.
- A device that lost access and has the master key can still add files. On a device that does not know yet of a file with the same path, such a file can take its name; the real one is then listed as `<name> (<device>)`.
- A device that got back in with the recovery phrase does not know who has access until it meets a device that does. Until then it believes the records of every member that does not store Private, and passes on what they say. If one of them lost access and wrote deletions to a storage device that had not heard of it, those then count for all, for good.
- A storage device that gets access while its disk is nearly full keeps the files that do not fit sealed, and nobody can fetch them until there is room.
- A storage device cannot check what it keeps. Damage on its disk is noticed when a device reads the file from there, and until then the copy counts as good.
- A file held by one device and no storage is lost with that device.
- Records of old versions are kept after their content is gone, so a device that was away cannot bring them back. They are small, but a file saved very often adds up.
- A file renamed on a device that does not have it, while it was deleted or replaced elsewhere longer ago than the period, comes back without content.
- Any member can send any Public record. That cannot make a device drop content before its period is over, but it can hide which file the content belonged to; signed records would prevent that.
- A Public file edited by another program keeps its old version only if a storage device or another device already had it.
- If a program removes the only copy of the newest version, the file stays in the list as "on no device" as long as an earlier version is kept, and can be restored to that.
- A device with an older Octo that still has a deleted file brings it back when it is updated: it knew nothing of the deletion.
- Move to Private leaves the Public file in Recently deleted, readable by every member, for the period.
- Choosing another Public folder without moving the files leaves earlier versions and deleted files in the old folder.

## Plan

One PR per step, in this order. Every step: tests first, `/code-review`, QA on several nodes with the built app, docs in the same PR; `/security-review` where marked (S). Issues hold the details.

| Step | Result for the user | Issue |
|---|---|---|
| 1. Storage apart from access (S), done | Changing access deletes nothing; uploads at once; progress | #223 |
| 2. Storage card and access switch, done | The new screens for step 1; access moves to Settings | #209 |
| 3. Engine with simulation, done | Nothing visible: the rules, proven | #224 |
| 4. Public on the engine (S), done | Changes reach all devices; versions, Recently deleted, Public storage | #225 |
| 5. Private on the engine (S), done | One Private list; shared folders are part of it; Get with the phone off | #226 |
| 6. Auto-sync Private, clean-up, done | New files arrive by themselves; the old mechanisms are removed | #227 |

A release after step 2; the next one after step 6.

**Simulation (step 3).** Several devices and storage devices in one process with a controlled clock, network and disk. Random adds, edits, renames, removes, deletes, disconnects, crashes in the middle of a write, wrong clocks, full disks, empty roots. After each run: all lists are equal, no content is gone except by rule 5, no last copy was removed. A failing run prints its seed and becomes a fixed test. A short run is part of CI, a long one (`crates/octo-core/tests/file_engine_sim.rs`) is started by hand before steps 4 and 5 are merged. Steps 4 and 5 may not change the engine's rules to pass.

Mockups (approved 2026-12-25): [mockups/files/](mockups/files/). Step 4 (approved 2026-12-25): `public-menu`, `public-file-menu`, `recently-deleted`, `versions`, `delete-everywhere`, `storage-public-off`, `storage-public-on`, `period`. Step 5 has no screens of its own: Private looks and works like Public (decided 2026-12-26, no questions when shared folders move in).
