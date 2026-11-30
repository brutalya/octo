import type { SharedEntry } from './shared';
import type { ShareFile, ShareUnit } from '../api/shares';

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
