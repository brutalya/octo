import { create } from 'zustand';
import { api } from '../api/client';
import { useFilesStore } from './files';
import type { FetchRequest, TransferView } from '../api/transfers';
import type { Space } from '../api/types';

/** How often the server's transfer list is asked while something is on its way. */
export const POLL_MS = 500;

/** A file this browser is uploading here. */
export interface Upload {
  id: string;
  space: Space;
  path: string;
  done: number;
  total: number;
  state: 'running' | 'done';
}

export interface UploadHandle {
  id: string;
  signal: AbortSignal;
  progress: (done: number) => void;
  end: () => void;
}

interface TransfersState {
  /** The server's transfers (node-side pulls). */
  list: TransferView[];
  uploads: Upload[];
  /** Ids of the transfers and uploads of the current run (the strip counts them); empty once all ended. */
  batch: string[];
  /** Bytes free for new files here, per space (null = not known). */
  free: Record<Space, number | null>;
  /** Starts a pull; `size` is what the tree knows until the holder announces it; `onDone` runs once it landed. */
  start: (
    req: FetchRequest,
    size: number,
    onDone?: () => Promise<void> | void,
    onEnd?: (t: TransferView) => void,
  ) => Promise<string>;
  /** A pull shown like any other that resolves once the file landed here; rejects with the reason otherwise. */
  fetchNow: (req: FetchRequest, size: number) => Promise<void>;
  /** Clears the failed transfers to or from `path` (or below it) in `space`: it was deleted. */
  forget: (space: Space, path: string) => Promise<void>;
  refresh: () => Promise<void>;
  loadFree: (space: Space) => Promise<void>;
  cancel: (id: string) => Promise<void>;
  cancelAll: () => Promise<void>;
  /** Starts a failed transfer again with its first request. */
  retry: (id: string) => Promise<void>;
  beginUpload: (space: Space, path: string, total: number) => UploadHandle;
}

export const active = (t: { state: string }) => t.state === 'queued' || t.state === 'running';

/** Android: Retry in the notification of failed transfers (octo-desktop/src/transfers.rs) opens the app. */
export function listenForRetry(): () => void {
  const onRetry = (e: Event) => {
    const { refresh, retry } = useTransfersStore.getState();
    const ids = (e as CustomEvent<string[]>).detail;
    void refresh().then(async () => {
      for (const id of ids) await retry(id).catch(() => {}); // it stays listed as failed
    });
  };
  window.addEventListener('octo-retry', onRetry);
  return () => window.removeEventListener('octo-retry', onRetry);
}

/** The size of a transfer: announced by the holder, else what the tree said. */
export const sizeOf = (t: TransferView) => t.total || sizes.get(t.id) || 0;

const sizes = new Map<string, number>();

export const useTransfersStore = create<TransfersState>((set, get) => {
  type Request = { req: FetchRequest; size: number; onDone: (() => Promise<void> | void)[] };
  const requests = new Map<string, Request>();
  const aborts = new Map<string, AbortController>();
  /** Called once with how a transfer ended (every caller that asked for it). */
  const waiters = new Map<string, ((t: TransferView) => void)[]>();
  /** Drops ended transfers from the server's list and from this one. */
  const dismiss = async (ids: string[]) => {
    for (const id of ids) {
      requests.delete(id);
      await api.cancelTransfer(id).catch(() => {});
    }
    set((s) => ({ list: s.list.filter((t) => !ids.includes(t.id)), batch: s.batch.filter((b) => !ids.includes(b)) }));
  };
  /** Transfers whose end was already handled. */
  const ended = new Set<string>();
  let timer: ReturnType<typeof setTimeout> | null = null;
  let uploadSeq = 0;

  /** Ends the batch once nothing in it is still on its way. */
  const settleBatch = () =>
    set((s) => {
      const busy = s.list.some(active) || s.uploads.some((u) => u.state === 'running');
      if (busy) return {};
      return { batch: [], uploads: [] };
    });

  const schedule = () => {
    if (timer) return;
    timer = setTimeout(() => {
      timer = null;
      void get().refresh();
    }, POLL_MS);
  };

  const refresh = async () => {
    let list: TransferView[];
    try {
      list = await api.transfers();
    } catch {
      if (get().list.some(active)) schedule(); // try again while something was on its way
      return;
    }
    set((s) => {
      const ids = new Set(s.batch);
      for (const t of list) if (active(t)) ids.add(t.id);
      return { list, batch: [...ids] };
    });
    for (const t of list) {
      if (active(t) || ended.has(t.id)) continue;
      ended.add(t.id);
      const w = waiters.get(t.id) ?? [];
      waiters.delete(t.id);
      if (t.state === 'failed') {
        for (const f of w) f(t);
        continue; // its request stays for a retry
      }
      const r = requests.get(t.id);
      requests.delete(t.id);
      if (t.state === 'done') {
        await useFilesStore.getState().load(t.to_space);
        for (const f of r?.onDone ?? []) await f();
        void get().loadFree(t.to_space);
      }
      for (const f of w) f(t);
    }
    settleBatch();
    if (list.some(active)) schedule();
  };

  return {
    list: [],
    uploads: [],
    batch: [],
    free: { public: null, private: null },
    start: async (req, size, onDone, onEnd) => {
      const id = await api.fetchFile({ ...req, size });
      // The same id again: the pull was already on its way; its first callers keep theirs.
      const known = requests.get(id);
      requests.set(id, { req, size, onDone: [...(known?.onDone ?? []), ...(onDone ? [onDone] : [])] });
      if (onEnd) waiters.set(id, [...(waiters.get(id) ?? []), onEnd]);
      if (!known) sizes.set(id, size);
      ended.delete(id);
      set((s) => ({ batch: s.batch.includes(id) ? s.batch : [...s.batch, id] }));
      await refresh();
      return id;
    },
    fetchNow: (req, size) =>
      new Promise<void>((resolve, reject) => {
        get()
          .start(req, size, undefined, (t) =>
            t.state === 'done' ? resolve() : reject(new Error(t.reason ?? (t.state === 'cancelled' ? 'cancelled' : 'failed'))),
          )
          .catch(reject);
      }),
    forget: async (space, path) => {
      const at = (s: Space, p: string) => s === space && (p === path || p.startsWith(path + '/'));
      const gone = get()
        .list.filter((t) => t.state === 'failed' && (at(t.to_space, t.to_path) || at(t.space, t.path)))
        .map((t) => t.id);
      if (gone.length > 0) await dismiss(gone);
    },
    refresh,
    loadFree: async (space) => {
      try {
        const free = await api.freeSpace(space);
        set((s) => ({ free: { ...s.free, [space]: free } }));
      } catch {
        // unknown: the server still refuses what does not fit
      }
    },
    cancel: async (id) => {
      requests.delete(id);
      await api.cancelTransfer(id);
      await refresh();
    },
    cancelAll: async () => {
      for (const c of aborts.values()) c.abort();
      for (const t of get().list.filter(active)) {
        requests.delete(t.id);
        await api.cancelTransfer(t.id).catch(() => {});
      }
      await refresh();
    },
    retry: async (id) => {
      const t = get().list.find((x) => x.id === id);
      const r: Request | undefined =
        requests.get(id) ?? (t && { req: { space: t.space, path: t.path, from: [], to_space: t.to_space, to_path: t.to_path }, size: t.total, onDone: [] });
      if (!r) return;
      requests.delete(id);
      const onDone = r.onDone.length > 0 ? async () => { for (const f of r.onDone) await f(); } : undefined;
      await get().start(r.req, r.size, onDone);
      // The new pull stands for the file now: the old failure goes.
      await dismiss([id]);
    },
    beginUpload: (space, path, total) => {
      const id = `u${++uploadSeq}`;
      const ctl = new AbortController();
      aborts.set(id, ctl);
      set((s) => ({
        uploads: [...s.uploads, { id, space, path, done: 0, total, state: 'running' }],
        batch: [...s.batch, id],
      }));
      const patch = (f: (u: Upload) => Upload) => set((s) => ({ uploads: s.uploads.map((u) => (u.id === id ? f(u) : u)) }));
      return {
        id,
        signal: ctl.signal,
        progress: (done) => patch((u) => ({ ...u, done: Math.min(done, u.total) })),
        end: () => {
          aborts.delete(id);
          patch((u) => ({ ...u, done: u.total, state: 'done' }));
          settleBatch();
        },
      };
    },
  };
});
