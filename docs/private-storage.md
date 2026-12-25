# Private storage: one Private for all own devices

Status: draft, not built. Decided by the owner on 2026-12-25: storage is a function of a device, not an access level; Private is one common list, like Public; two ways to delete, with a configurable period for deleted files. Points marked **Open** are not decided.

## Goal

A file added to Private on the phone uploads by itself to a storage device. The laptop sees it at once and gets it at any time, with the phone off. The storage device cannot open files and sees no names.

## Private and Public

The list works the same way in both. Private differs in three layers, each enforced on its own:

1. **Encryption.** Private is encrypted at rest on every device; a storage device without access holds sealed data only.
2. **Device access.** Only devices with full access list, read or change Private.
3. **AI access.** Which model may read which Private file. Today: local providers only, chats on the same device. The rules will grow later, so every read of Private on behalf of a model goes through one policy function in core that is given the reader; no route or provider decides by itself. A file fetched from storage passes the same check.

## Device properties

- **Private access**: none or full. Replaces the three levels.
- **Private storage**: on or off, independent of access. Changing access never touches stored data.
- Both are network-wide records, newest wins, set by devices with full access.
- On the wire storage stays `stores: true` next to `state`. `public` + `stores` is what today's `stores` level already writes, so such devices become "no access, storage on" without uploading again. Older nodes ignore `stores` next to `full`.
- Storage needs the network's master key, so it needs a recovery phrase. Turning it on without one starts with creating the phrase.

## Data model

Private becomes one versioned set for all full devices. It reuses the model of a share unit ([private-folders.md](private-folders.md)): entries with a stable random `file_id`, versions `{ver, parent, path, size, modified, hash}`, and holdings per device. New:

- **Members** are all devices with full access; there is no member list to manage.
- **Storage holdings**: which blobs each storage device has, so the list can say "on home-server".
- **Deletion record** `{file_id, ts, by}`. A version made after it brings the file back.
- **Retention**: one network-wide value, newest wins. Default 30 days.

Merging is commutative: the same records in any order give the same list. Two versions made from the same parent both stay; nothing is overwritten.

## Storage device

- Keeps blobs sealed under a key derived from the master key, with ids that reveal nothing (as the vault does today).
- Each full device writes only its own sealed copy of the index. A reader opens all of them and merges, so there are no concurrent writes, and one stale index cannot hide newer records.
- **Nothing is removed because a list does not mention it.** `retain` (keep only these) is replaced by `purge` (delete these), sent only for blobs whose files were deleted everywhere, whose period is over, and that no other entry uses.
- Turning storage off stops uploads and keeps the data. "Delete stored files..." is a separate, confirmed action.

## Sync

- Upload: right after a local change (debounced), on connect, and on a timer as a fallback. Only missing blobs are sent; a cut upload repeats only the file it stopped in.
- Progress per device: bytes done and total, last time up to date, and the reason when it waits (offline, no space).
- Download: from any device or storage that has the file and is online. Checked against its hash before it lands.
- **Auto-sync Private**: a setting of each device, off by default. Downloads files this device does not hold, except those removed from it.
- Android uploads while the app works, with the foreground service from [stage5.md](stage5.md).

## Deleting

| Action | Effect |
|---|---|
| Remove from this device | Frees space here; auto-sync does not fetch it back. If this is the only copy, the action is not offered. |
| Delete everywhere | Leaves the list on all devices. Kept under Recently deleted for the retention period, then purged. An offline device applies it when it is back. |

This is the one exception to file immunity in private-folders.md: an explicit Delete everywhere removes other devices' copies. During the period the content stays on storage or, without storage, on the devices that held it.

## Compatibility and safety

- A storage device of an older version still deletes its vault when it stops storing, and still takes `retain`. The UI asks for an update of that device before turning storage off, and new clients never send `retain`.
- Taking access away does not erase what a device already has. Storage data readable with the master key stays readable to a device that kept the key, if it can also reach the blobs; a storage device serves only devices with full access.
- Known limit: a storage device can withhold data or serve an old index. It cannot forge or read anything.

## Open

- **Shared folders.** With one common list, sharing a folder with chosen full devices loses its purpose. Proposal: move them into the common Private and remove the feature. This shows their files to every device with full access, so the move asks first.
- **First merge.** Different files at the same path on two devices: proposal, keep both, the second as `<name> (<device>).<ext>`.
- Private chats on storage: later.

## Steps

Each is its own PR with tests first and QA on several nodes; `/security-review` before 1 to 4.

1. Storage separate from access: records, `purge` instead of `retain`, no deletion on a level change, upload on change, progress API.
2. UI: Private storage card, Private access switch in Settings > Network (#209).
3. Common Private: data model, migration, list and single downloads from devices and storage.
4. Delete everywhere, Recently deleted, retention.
5. Auto-sync Private.
