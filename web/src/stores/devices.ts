import { create } from 'zustand';
import { api, ApiError } from '../api/client';
import { useNodesStore } from './nodes';
import type { AccessView, NodeInfo, Thread } from '../api/types';

interface DevicesState {
  /** Last known threads per device (node id), newest first. */
  lists: Record<string, Thread[]>;
  /** What this device may do on each member, as the member last answered. */
  access: Record<string, AccessView>;
  /** When each member last answered (ms). */
  accessAt: Record<string, number>;
  /**
   * Fetches this device and every online member; each device shows as soon as it answers, and an
   * offline or failing device keeps its list.
   */
  load: () => Promise<void>;
  /** Asks one online member again now, its threads and what this device may do there. */
  refresh: (id: string) => Promise<void>;
}

const CACHE = 'octo.devices';

interface Cache {
  lists: Record<string, Thread[]>;
  access: Record<string, AccessView>;
}

/** Last known lists and access of other devices, from the previous run. */
function readCache(): Cache {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(CACHE) ?? '{}');
    if (v && typeof v === 'object') {
      const { lists, access } = v as Partial<Cache>;
      return {
        lists: lists && typeof lists === 'object' ? lists : {},
        access: access && typeof access === 'object' ? access : {},
      };
    }
  } catch {
    // unreadable cache: start empty
  }
  return { lists: {}, access: {} };
}

/** Other devices only, and only the Public threads their owners already send. */
function writeCache(lists: Record<string, Thread[]>, access: Record<string, AccessView>, others: Set<string>) {
  const keep = <T,>(o: Record<string, T>) => Object.fromEntries(Object.entries(o).filter(([id]) => others.has(id)));
  const pub = Object.fromEntries(
    Object.entries(keep(lists)).map(([id, l]) => [id, l.filter((t) => t.space === 'public')]),
  );
  try {
    localStorage.setItem(CACHE, JSON.stringify({ lists: pub, access: keep(access) }));
  } catch {
    // storage unavailable
  }
}

/** Requests on the way (`<node>/threads`, `<node>/access`): a slow device is not asked twice. */
const pending = new Map<string, Promise<void>>();
/** Members reachable at the previous load: one that just came online is asked right away. */
let wasOnline = new Set<string>();
/** Access rarely changes: asked when a member comes online, then at most this often. */
const ACCESS_TTL = 5 * 60_000;

/** Runs `f` unless the same request is still on the way. */
function once(key: string, f: () => Promise<void>): Promise<void> {
  let p = pending.get(key);
  if (!p) {
    p = f().finally(() => pending.delete(key));
    pending.set(key, p);
  }
  return p;
}

const cached = readCache();

interface Answer {
  lists?: Record<string, Thread[]>;
  access?: Record<string, AccessView>;
  accessAt?: Record<string, number>;
}

export const useDevicesStore = create<DevicesState>((set, get) => {
  /**
   * Takes in what one device answered (or nothing, to apply the node list alone), so each device
   * shows as soon as it answers and a slow one holds up no other.
   */
  const apply = (got: Answer) => {
    const s = get();
    const merged = { ...s.lists, ...got.lists };
    const access = { ...s.access, ...got.access };
    const accessAt = { ...s.accessAt, ...got.accessAt };
    // Gone: unpaired (no longer a member) or the device said this one may not use its agents.
    // An unreachable device is neither: it keeps its last known list.
    const nodes = useNodesStore.getState().nodes;
    const known = new Set(nodes.map((n) => n.node_id));
    const unpaired = (id: string) => nodes.length > 0 && !known.has(id);
    const only = <T,>(o: Record<string, T>, drop: (id: string) => boolean) =>
      Object.fromEntries(Object.entries(o).filter(([id]) => !drop(id)));
    const lists = only(merged, (id) => unpaired(id) || access[id]?.agents === false);
    const accessKept = only(access, unpaired);
    const accessAtKept = only(accessAt, unpaired);
    set({ lists, access: accessKept, accessAt: accessAtKept });
    const open = useNodesStore.getState().selectedId;
    if (open && accessKept[open]?.agents === false) useNodesStore.getState().revoke(open);
    if (nodes.length > 0) {
      writeCache(lists, accessKept, new Set(nodes.filter((n) => !n.is_self).map((n) => n.node_id)));
    }
  };

  const threadsOf = (n: NodeInfo) =>
    once(`${n.node_id}/threads`, async () => {
      try {
        const list = await api.threadsOn(n.is_self ? null : n.node_id);
        apply({ lists: { [n.node_id]: list } });
      } catch {
        // no answer this time: the last list stays
      }
    });

  const accessOf = (id: string) =>
    once(`${id}/access`, async () => {
      let a: AccessView;
      try {
        a = await api.accessOn(id);
      } catch (e) {
        // A device older than 0.2.11 refuses the question itself (403): listed as before,
        // and it still enforces its own rules on every request.
        if (!(e instanceof ApiError && e.status === 403)) return; // unreachable now: asked again later
        a = { agents: true, private_files: false };
      }
      apply({ access: { [id]: a }, accessAt: { [id]: Date.now() } });
    });

  return {
    lists: cached.lists,
    access: cached.access,
    accessAt: {},
    load: async () => {
      const reachable = useNodesStore.getState().nodes.filter((n) => n.is_self || n.online);
      const now = Date.now();
      const at = get().accessAt;
      const members = reachable.filter((n) => !n.is_self);
      const stale = members.filter(
        (n) => !wasOnline.has(n.node_id) || !(n.node_id in at) || now - at[n.node_id] >= ACCESS_TTL,
      );
      wasOnline = new Set(members.map((n) => n.node_id));
      // Unpaired devices go at once, without waiting for any answer.
      apply({});
      await Promise.all([...reachable.map(threadsOf), ...stale.map((n) => accessOf(n.node_id))]);
    },
    refresh: async (id) => {
      const n = useNodesStore.getState().nodes.find((x) => x.node_id === id);
      if (!n || n.is_self || !n.online) return;
      await Promise.all([threadsOf(n), accessOf(id)]);
    },
  };
});
