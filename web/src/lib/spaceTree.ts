import { mergeDevices, type Held, type Holder, type Line, type SharedEntry } from './shared';
import type { FileEntry, PrivateLevel, Space } from '../api/types';

/** What the tree needs to know of a device (from the node list). */
export interface NodeRef {
  node_id: string;
  name: string;
  online: boolean;
  private?: PrivateLevel;
}

export const baseName = (p: string) => (p.includes('/') ? p.slice(p.lastIndexOf('/') + 1) : p);

/** A device's display name, or a short id while it is unknown. */
export const nodeName = (id: string, nodes: NodeRef[]) => nodes.find((n) => n.node_id === id)?.name ?? id.slice(0, 8);

/** The files of a space on every device, as one tree. */
export function mergedSpaceEntries(
  device: string,
  entries: FileEntry[],
  others: Holder[],
  me: string | null,
  nodes: NodeRef[],
): SharedEntry[] {
  const held = (id: string): Held => {
    const online = nodes.find((n) => n.node_id === id)?.online === true;
    return { id, name: nodeName(id, nodes), stale: online ? undefined : 'offline', synced: true };
  };
  // The list names this device, too, by its id.
  const lines = entries.map((e: Line) => (e.on ? { ...e, on: e.on.filter((id) => id !== me) } : e));
  return withFolderHolders(mergeDevices({ id: null, name: device, entries: lines }, others, held));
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

/** The device a chat runs on; `id` null = this one. */
export interface ChatDevice {
  id: string | null;
  name: string;
  /** It can read Private. */
  access: boolean;
}

export function chatDevice(id: string | null, here: string, nodes: NodeRef[]): ChatDevice {
  if (id === null) return { id, name: here, access: true };
  return { id, name: nodeName(id, nodes), access: nodes.find((n) => n.node_id === id)?.private === 'full' };
}

/**
 * Why a file cannot be attached to the active chat (`null` = attachable): the chat's device has
 * it, or gets it from one that has.
 */
export function attachDisableReason(entry: SharedEntry, space: Space, threadSpace: Space | null, chat: ChatDevice): string | null {
  if (threadSpace !== space) return `Open a ${space} chat to attach`;
  if (space === 'private' && !chat.access) return `${chat.name} has no access to Private`;
  return entry.here || entry.on.length > 0 ? null : `${baseName(entry.path)} has no known device`;
}

/** Why a folder checkbox is disabled when none of its files can be attached (`null` = enabled). */
export function folderDisableReason(files: SharedEntry[], space: Space, threadSpace: Space | null, chat: ChatDevice): string | null {
  const why = files.map((f) => attachDisableReason(f, space, threadSpace, chat));
  return why.includes(null) ? null : (why[0] ?? null);
}
