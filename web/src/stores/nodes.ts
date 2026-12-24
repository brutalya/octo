import { create } from 'zustand';
import { api, nodeGeneration, NODE_KEY, setNodeBase } from '../api/client';
import { useThreadsStore } from './threads';
import { useFilesStore } from './files';
import { useAttachStore } from './attach';
import { useChatStore } from './chat';
import { useDevicesStore } from './devices';
import type { AccessView, NodeInfo } from '../api/types';

function stored(): string | null {
  try {
    return localStorage.getItem(NODE_KEY);
  } catch {
    return null;
  }
}

function store(id: string | null): void {
  try {
    if (id) localStorage.setItem(NODE_KEY, id);
    else localStorage.removeItem(NODE_KEY);
  } catch {
    // storage unavailable
  }
}

interface NodesState {
  nodes: NodeInfo[];
  selectedId: string | null;
  /** Why the last device was left (access revoked); cleared by the next choice. */
  notice: string | null;
  /** Offline devices being tried now, each for `TRY_MS` at most; shown as connecting. */
  trying: string[];
  /** Tries an offline device now, whatever the background checks do. */
  reconnect: (id: string) => void;
  load: () => Promise<void>;
  select: (id: string | null) => void;
  /** The device no longer lets this one in: leave it for this device and say so. */
  revoke: (id: string) => void;
  selectedOffline: () => boolean;
}

let inflight: Promise<void> | null = null;

/** How long a device that does not answer is shown as connecting before it is left offline. */
export const TRY_MS = 20_000;
/** How often the list is asked after Reconnect: every ask has the node check its members. */
const ASK_MS = 2000;

export const useNodesStore = create<NodesState>((set, get) => {
  /** Ends the try of each device in `trying`. */
  const tries = new Map<string, () => void>();

  const giveUp = (id: string) => {
    tries.get(id)?.();
    tries.delete(id);
    if (get().trying.includes(id)) set({ trying: get().trying.filter((x) => x !== id) });
  };

  /** Shows the device as connecting for `TRY_MS`; `ask` also asks for the list more often. */
  const attempt = (id: string, ask: boolean) => {
    giveUp(id);
    const end = setTimeout(() => giveUp(id), TRY_MS);
    const tick = ask ? setInterval(() => void get().load(), ASK_MS) : undefined;
    tries.set(id, () => {
      clearTimeout(end);
      clearInterval(tick);
    });
    set({ trying: [...get().trying, id] });
  };

  /** After a new list: devices that just stopped answering (or are new here) are tried. */
  const follow = (before: NodeInfo[], now: NodeInfo[]) => {
    for (const id of [...get().trying]) if (now.find((n) => n.node_id === id)?.online !== false) giveUp(id);
    for (const n of now) {
      if (!n.is_self && !n.online && before.find((x) => x.node_id === n.node_id)?.online !== false) attempt(n.node_id, false);
    }
  };

  return {
    nodes: [],
    selectedId: null,
    notice: null,
    trying: [],
    reconnect: (id) => {
      if (tries.has(id) || get().nodes.find((n) => n.node_id === id)?.online !== false) return;
      void api.wake().catch(() => {});
      attempt(id, true);
      void get().load();
    },
    load: () => {
      inflight ??= (async () => {
        const gen = nodeGeneration();
        let nodes: NodeInfo[];
        try {
          nodes = await api.nodes();
        } catch {
          return;
        }
        if (gen !== nodeGeneration()) return;
        let { selectedId } = get();
        const before = get().nodes;
        if (selectedId === null) {
          const s = stored();
          const n = s ? nodes.find((x) => x.node_id === s && !x.is_self) : undefined;
          // An offline device, or one that turned this device away, is not reopened: this one is.
          if (n?.online && useDevicesStore.getState().access[n.node_id]?.agents !== false) {
            selectedId = n.node_id;
            setNodeBase(selectedId);
          } else if (s) {
            store(null);
          }
        } else if (!nodes.some((n) => n.node_id === selectedId && !n.is_self)) {
          set({ nodes });
          follow(before, nodes);
          get().select(null);
          return;
        }
        useFilesStore.getState().prune(nodes.map((n) => n.node_id));
        set({ nodes, selectedId });
        follow(before, nodes);
      })().finally(() => {
        inflight = null;
      });
      return inflight;
    },
    select: (id) => {
      const target = id && get().nodes.some((n) => n.node_id === id && !n.is_self) ? id : null;
      if (target === get().selectedId) return;
      // The list of the device being left is the newest there is (a chat just made is in it).
      const left = get().selectedId ?? get().nodes.find((n) => n.is_self)?.node_id;
      const { threads } = useThreadsStore.getState();
      if (left !== undefined && threads.length > 0) {
        useDevicesStore.setState((s) => ({ lists: { ...s.lists, [left]: threads } }));
      }
      setNodeBase(target);
      store(target);
      set({ selectedId: target, notice: null });
      useChatStore.getState().reset();
      useThreadsStore.setState({ threads: [], activeId: null, error: null });
      // Picked files are paths on the device that was open.
      useAttachStore.getState().clear();
      void useThreadsStore.getState().load();
      void useThreadsStore.getState().loadProviders();
    },
    revoke: (id) => {
      const name = get().nodes.find((n) => n.node_id === id)?.name ?? 'the device';
      // Hidden at once like after a reload; asked again on the next devices load.
      useDevicesStore.setState((s) => {
        const prev: AccessView | undefined = s.access[id];
        return {
          access: { ...s.access, [id]: { private_files: prev?.private_files ?? false, agents: false } },
          accessAt: Object.fromEntries(Object.entries(s.accessAt).filter(([k]) => k !== id)),
        };
      });
      if (get().selectedId !== id) return;
      get().select(null);
      set({ notice: `No access to ${name}` });
    },
    selectedOffline: () => {
      const { nodes, selectedId } = get();
      return nodes.some((n) => n.node_id === selectedId && !n.online);
    },
  };
});
