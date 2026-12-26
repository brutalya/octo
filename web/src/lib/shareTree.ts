import { mergeDevices, type Held, type Holder, type Line, type SharedEntry } from './shared';
import type { ShareFile, ShareUnit } from '../api/shares';
import type { FileEntry, Space } from '../api/types';

/** The devices a unit view names (from the node list). */
export interface NodeRef {
  node_id: string;
  name: string;
  online: boolean;
}

/** A device of a unit as the UI shows it. */
export interface Member {
  id: string;
  name: string;
  online: boolean;
}

const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);
export const baseName = (p: string) => (p.includes('/') ? p.slice(p.lastIndexOf('/') + 1) : p);

/** A device's display name, or a short id while it is unknown. */
export const nodeName = (id: string, nodes: NodeRef[]) => nodes.find((n) => n.node_id === id)?.name ?? id.slice(0, 8);

/** The unit's members other than this device (`me`). */
export function otherMembers(u: ShareUnit, me: string | null, nodes: NodeRef[]): Member[] {
  return u.members
    .filter((m) => m !== me)
    .map((id) => ({ id, name: nodeName(id, nodes), online: nodes.find((n) => n.node_id === id)?.online ?? false }));
}

/**
 * The Private tree of this device: its unshared entries plus every shared folder at its mount
 * (with the unit's listed files below) and every shared file in its folder.
 */
export function withShares(
  base: SharedEntry[],
  units: ShareUnit[],
  files: Record<string, ShareFile[]>,
  me: string | null,
  nodes: NodeRef[],
): SharedEntry[] {
  const shared: SharedEntry[] = [];
  for (const unit of units) {
    if (unit.kind === 'folder') shared.push({ path: unit.mount, kind: 'dir', size: 0, modified: 0, here: true, on: [], share: { unit } });
    for (const file of files[unit.id] ?? []) {
      const on = file.holders
        .filter((h) => h !== me)
        .map((id) => {
          const offline = !file.online || nodes.find((n) => n.node_id === id)?.online === false;
          return { id, name: nodeName(id, nodes), stale: offline ? ('offline' as const) : undefined };
        });
      shared.push({
        path: join(unit.mount, file.path),
        kind: file.kind,
        size: file.size,
        modified: file.modified,
        here: file.here,
        on,
        share: { unit, file },
      });
    }
  }
  const taken = new Set(shared.map((e) => e.path));
  return [...base.filter((e) => !taken.has(e.path)), ...shared];
}

/** Unified tree entries for a space, including shared Private folders and files. */
export function mergedSpaceEntries(
  space: Space,
  device: string,
  entries: FileEntry[],
  others: Holder[],
  units: ShareUnit[],
  files: Record<string, ShareFile[]>,
  me: string | null,
  nodes: NodeRef[],
): SharedEntry[] {
  const held = (id: string): Held => {
    const online = nodes.find((n) => n.node_id === id)?.online === true;
    return { id, name: nodeName(id, nodes), stale: online ? undefined : 'offline', synced: true };
  };
  // The list names this device, too, by its id.
  const lines = entries.map((e: Line) => (e.on ? { ...e, on: e.on.filter((id) => id !== me) } : e));
  const own = mergeDevices({ id: null, name: device, entries: lines }, others, held);
  return space === 'private' ? withShares(own, units, files, me, nodes) : withFolderHolders(own);
}

/** Folders that are not here get the devices that have something in them. */
function withFolderHolders(entries: SharedEntry[]): SharedEntry[] {
  const away = new Map<string, Map<string | null, Held>>();
  for (const e of entries) if (e.kind === 'dir' && !e.here) away.set(e.path, new Map(e.on.map((h) => [h.id, h])));
  if (away.size === 0) return entries;
  for (const e of entries) {
    if (e.kind === 'dir') continue;
    for (let i = e.path.lastIndexOf('/'); i > 0; i = e.path.lastIndexOf('/', i - 1)) {
      const dir = away.get(e.path.slice(0, i));
      if (dir) for (const h of e.on) if (!dir.has(h.id)) dir.set(h.id, h);
    }
  }
  return entries.map((e) => {
    const on = away.get(e.path);
    return on && e.kind === 'dir' ? { ...e, on: [...on.values()] } : e;
  });
}

/**
 * Why a file cannot be attached to the active chat (`null` = attachable).
 * Public: chat device holds it or any holder device is known.
 * Private unshared: only when chat runs on this device (`chatNode === null`).
 * Shared unit: when chat device is a member of that unit.
 */
export function attachDisableReason(
  entry: SharedEntry,
  space: Space,
  threadSpace: Space | null,
  chatNode: string | null,
  chatDeviceName: string,
): string | null {
  if (threadSpace !== space) return `Open a ${space} chat to attach`;
  const name = baseName(entry.path);
  if (space === 'public') {
    return entry.here || entry.on.length > 0 ? null : `${name} has no known device`;
  }
  if (!entry.share) {
    return chatNode === null ? null : `${name} is not shared with ${chatDeviceName}`;
  }
  if (chatNode === null) return null;
  return entry.share.unit.members.includes(chatNode) ? null : `${name} is not shared with ${chatDeviceName}`;
}

/** Why a folder checkbox is disabled when none of its files can be attached (`null` = enabled). */
export function folderDisableReason(
  folderPath: string,
  allFiles: SharedEntry[],
  space: Space,
  threadSpace: Space | null,
  chatNode: string | null,
  chatDeviceName: string,
): string | null {
  if (threadSpace !== space) return `Open a ${space} chat to attach`;
  const attachable = allFiles.some((f) => attachDisableReason(f, space, threadSpace, chatNode, chatDeviceName) === null);
  if (attachable) return null;
  if (folderPath === '') {
    return attachDisableReason(allFiles[0], space, threadSpace, chatNode, chatDeviceName);
  }
  return `${baseName(folderPath)} is not shared with ${chatDeviceName}`;
}
