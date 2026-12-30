import { create } from 'zustand';
import { api } from '../api/client';
import type { UpdateView } from '../api/types';

/** While something is under way, and otherwise. */
const BUSY_MS = 1000;
const IDLE_MS = 60_000;

interface State {
  /** Null: not known yet, or this Octo does not update itself. */
  view: UpdateView | null;
  /** Follows the state as long as it is needed; returns how to stop. */
  watch: () => () => void;
  refresh: () => Promise<void>;
  check: () => Promise<void>;
  start: () => Promise<void>;
  cancel: () => Promise<void>;
}

const busy = (v: UpdateView) => ['checking', 'downloading', 'waiting', 'installing'].includes(v.update.state);

export const useUpdateStore = create<State>((set, get) => {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let watching = false;
  /** Counts what was asked: a slow old answer does not replace a newer one. */
  let asked = 0;

  const later = () => {
    clearTimeout(timer);
    const { view } = get();
    if (watching && view) timer = setTimeout(() => void load(), busy(view) ? BUSY_MS : IDLE_MS);
  };
  const ask = async (f: () => Promise<UpdateView | null>) => {
    const n = ++asked;
    clearTimeout(timer);
    try {
      const view = await f();
      if (n === asked) set({ view });
    } finally {
      if (n === asked) later();
    }
  };
  // Octo may be closed for the update right now: the last state stays.
  const load = () => ask(api.update).catch(() => {});

  return {
    view: null,
    watch: () => {
      watching = true;
      void load();
      return () => {
        watching = false;
        clearTimeout(timer);
      };
    },
    refresh: load,
    check: () => {
      const { view } = get();
      if (view) set({ view: { ...view, update: { state: 'checking' } } });
      return ask(api.checkUpdate).catch(load);
    },
    // 409: something else is under way or there is nothing to do; the state tells.
    start: () => ask(api.startUpdate).catch(load),
    cancel: () => api.cancelUpdate().catch(() => {}).then(load),
  };
});
