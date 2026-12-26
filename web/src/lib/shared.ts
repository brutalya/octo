import type { FileEntry, PublicEntry } from '../api/types';
import type { ShareFile, ShareUnit } from '../api/shares';

/** A device and its files in one space; `id` is the API node id (null = this device). */
export interface Holder {
  id: string | null;
  name: string;
  entries: FileEntry[];
  /** Set while these entries are the last known ones, not confirmed by the device this session. */
  stale?: Reach;
}

/** Whether a device answers: `connecting` = trying (or a retry is due), `offline` = retries used up. */
export type Reach = 'online' | 'connecting' | 'offline';

/** Another device that has an entry. */
export interface Held {
  id: string | null;
  name: string;
  stale?: Reach;
  /** It takes changes by itself, now or once it is back; an older Octo must be told each one. */
  synced?: true;
}

/** A line of this device's own list; for Public it also tells which devices have the file. */
export type Line = FileEntry & Partial<Pick<PublicEntry, 'here' | 'on' | 'version'>>;

/** A path of the shared tree: `here` = on the open device; `on` = other devices that have it. */
export interface SharedEntry extends FileEntry {
  here: boolean;
  on: Held[];
  /** Public: the version shown (none for a folder, or a file only older devices have). */
  version?: string | null;
  /** Part of a shared Private unit: the unit's folder itself (no `file`) or one of its entries. */
  share?: { unit: ShareUnit; file?: ShareFile };
}

/** One tree of every device's files, seen from the open device (`here`). `held` tells about a
 * device this device's own list names. */
export function mergeDevices(here: Holder & { entries: Line[] }, others: Holder[], held: (id: string) => Held = (id) => ({ id, name: id })): SharedEntry[] {
  const out = new Map<string, SharedEntry>();
  for (const e of here.entries) out.set(e.path, { ...e, here: e.here ?? true, on: (e.on ?? []).map(held) });
  for (const h of others) {
    for (const e of h.entries) {
      const cur = out.get(e.path);
      if (!cur) out.set(e.path, { ...e, here: false, on: [{ id: h.id, name: h.name, stale: h.stale }] });
      else if (cur.kind === e.kind) cur.on.push({ id: h.id, name: h.name, stale: h.stale });
    }
  }
  return [...out.values()];
}

/** Files under `dir` ('' = all) that are not on the open device. */
export function missingUnder(entries: SharedEntry[], dir: string): SharedEntry[] {
  return entries.filter((e) => e.kind === 'file' && !e.here && (dir === '' || e.path.startsWith(dir + '/')));
}
