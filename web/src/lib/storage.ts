import { api } from '../api/client';
import type { VaultSummary } from '../api/client';
import type { NodeInfo, StorageView } from '../api/types';

const isFull = (n: NodeInfo) => n.is_self || n.private === 'full';

/** How much Private the devices with access would upload to `keeper`; `all` is false when one did
 * not answer. */
export async function privateSize(keeper: string, nodes: NodeInfo[]): Promise<{ bytes: number; all: boolean }> {
  const sizes = await Promise.all(
    nodes.filter((n) => isFull(n) && n.node_id !== keeper).map(async (n) => {
      if (!n.is_self && !n.online) return null;
      try {
        const files = await api.filesOn(n.is_self ? null : n.node_id, 'private');
        return files.reduce((sum, f) => sum + (f.kind === 'file' ? f.size : 0), 0);
      } catch {
        return null;
      }
    }),
  );
  return { bytes: sizes.reduce<number>((sum, s) => sum + (s ?? 0), 0), all: !sizes.includes(null) };
}

/** What would be lost with everything a storage device keeps. */
export type Loss = {
  /** Deleted or replaced files that no other storage device has. */
  removed: number;
  /** Devices out of the network whose files no other storage device has. */
  gone: number;
  goneBytes: number;
  /** Something could not be read, so more may be lost than counted here. */
  unsure: boolean;
};

/** Compares `keeper` with the other storage devices; one that does not answer has nothing. */
export async function lossOf(
  keeper: string,
  view: StorageView,
  copies: VaultSummary[] | null,
  nodes: NodeInfo[],
): Promise<Loss> {
  const others = nodes.filter((n) => !n.is_self && n.stores && n.node_id !== keeper).map((n) => n.node_id);
  const theirs = (await Promise.all(others.map((o) => api.vaultOwners(o).catch(() => [])))).flat();
  const loss: Loss = { removed: 0, gone: 0, goneBytes: 0, unsure: false };
  const known = new Map((copies ?? []).map((c) => [c.owner, c]));
  const member = new Set(nodes.map((n) => n.node_id));
  for (const id of new Set([...view.owners.map((o) => o.node_id), ...known.keys()])) {
    const mine = known.get(id);
    if (!member.has(id)) {
      const kept = mine && theirs.some((t) => t.owner === id && (t.digest === mine.digest || t.ts >= mine.ts));
      if (!kept) {
        loss.gone += 1;
        loss.goneBytes += mine?.bytes ?? view.owners.find((o) => o.node_id === id)?.bytes_total ?? 0;
      }
    }
    try {
      const here = await api.vaultRemoved(keeper, id);
      if (here.length === 0) continue;
      const there = await Promise.all(others.map((o) => api.vaultRemoved(o, id).catch(() => [])));
      const safe = new Set(there.flat().map((r) => r.blob));
      loss.removed += here.filter((r) => !safe.has(r.blob)).length;
    } catch {
      loss.unsure = true;
    }
  }
  return loss;
}
