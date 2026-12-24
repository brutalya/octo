import { create } from 'zustand';
import { api, ApiError } from '../api/client';
import { errMsg } from '../lib/format';
import type { PinPlace, Window as Pin, WindowKind } from '../api/types';

/** Pins this browser kept before they moved to the device (`<node>/<thread>`). */
const LEGACY = 'octo.pins';
/** Most pins a device keeps (as `octo-core::windows::MAX_PINS`). */
const MAX_PINS = 200;

/** A window to pin: what it is and its title now. */
export type WindowRef = Pick<Pin, 'device_id' | 'kind' | 'ref' | 'title'>;

export const chatWindow = (device: string, thread: string, title: string): WindowRef => ({
  device_id: device,
  kind: 'chat',
  ref: thread,
  title,
});

/** A terminal belongs to the device that connects, on one of its servers, and goes by its name. */
export const terminalWindow = (from: string, host: string, name: string): WindowRef => ({
  device_id: from,
  kind: 'terminal',
  ref: `${host}/${name}`,
  title: name,
});

/** So does a web port; it goes by its number. */
export const portWindow = (from: string, host: string, port: number): WindowRef => ({
  device_id: from,
  kind: 'port',
  ref: `${host}/${port}`,
  title: `:${port}`,
});

/** The server and the name (or number) in the ref of a pinned terminal or port. */
export function terminalOf(ref: string): { host: string; name: string } {
  const i = ref.indexOf('/');
  return { host: ref.slice(0, i), name: ref.slice(i + 1) };
}

const same = (p: Pin, device: string, kind: WindowKind, ref: string) =>
  p.device_id === device && p.kind === kind && p.ref === ref;

function legacy(): Pin[] | null {
  try {
    const raw = localStorage.getItem(LEGACY);
    if (raw === null) return null;
    const v: unknown = JSON.parse(raw);
    if (!Array.isArray(v)) return [];
    return v.flatMap((k) => {
      const m = typeof k === 'string' ? /^([^/]+)\/(.+)$/.exec(k) : null;
      const ok = m && /^[A-Za-z0-9]{1,64}$/.test(m[1]) && m[2].length <= 256 && !/\p{Cc}/u.test(m[2]);
      return ok ? [{ device_id: m[1], kind: 'chat' as const, ref: m[2], title: '', place: 'device' as const }] : [];
    });
  } catch {
    return [];
  }
}

interface PinsState {
  pins: Pin[];
  error: string | null;
  load: () => Promise<void>;
  find: (device: string, kind: WindowKind, ref: string) => Pin | undefined;
  /** Pins a window, or moves a pinned one to `place`. */
  pin: (w: WindowRef, place: PinPlace) => Promise<void>;
  unpin: (device: string, kind: WindowKind, ref: string) => Promise<void>;
  /** The user's name for a pin; empty: the window's own title. */
  rename: (device: string, kind: WindowKind, ref: string, label: string) => Promise<void>;
  /** The window goes by another ref now (a terminal was renamed): its pin follows. */
  move: (from: WindowRef, to: WindowRef) => Promise<void>;
  /** Drops (here) the pins of devices not in `known`; the device drops them too on its next read. */
  forgetDevices: (known: string[]) => void;
  /** Forgets everything loaded (tests). */
  reset: () => void;
}

type Change = (pins: Pin[]) => Pin[];

/**
 * Windows pinned in this device's UI, kept by the device (`/api/windows/pins`).
 *
 * Changes are saved one at a time, each as a function of the device's list, so a reply never
 * undoes a later change. Nothing is saved before the device's list is loaded, and a save is
 * sent with the tag of the list it was made from: if another window changed it in between
 * (409), the list is fetched again and the change made on it once more.
 */
export const usePinsStore = create<PinsState>((set, get) => {
  let queue: Promise<void> = Promise.resolve();
  /** The list as the device has it, and its tag. */
  let base: Pin[] = [];
  let tag: string | null = null;
  let loaded = false;
  /** Changes shown but not saved yet, in order. */
  let pending: Change[] = [];
  /** The devices pins may belong to, once known: others are not shown. */
  let devices: string[] | null = null;

  const show = () => {
    const pins = pending.reduce((l, c) => c(l), base);
    set({ pins: devices ? pins.filter((p) => devices?.includes(p.device_id)) : pins });
  };

  const fetchList = async () => {
    const r = await api.pins();
    base = r.pins;
    tag = r.tag;
    loaded = true;
  };

  const put = async (change: Change) => {
    for (let attempt = 0; ; attempt++) {
      try {
        const r = await api.setPins(change(base), tag);
        base = r.pins;
        tag = r.tag;
        return;
      } catch (e) {
        if (attempt > 0 || !(e instanceof ApiError) || e.status !== 409) throw e;
        await fetchList();
      }
    }
  };

  const loadNow = async () => {
    try {
      await fetchList();
    } catch (e) {
      set({ error: errMsg(e) });
      return;
    }
    const old = legacy();
    if (old !== null) {
      try {
        await put((l) => {
          const add = old.filter((o) => !l.some((p) => same(p, o.device_id, o.kind, o.ref)));
          return [...l, ...add.slice(0, Math.max(0, MAX_PINS - l.length))];
        });
        localStorage.removeItem(LEGACY);
      } catch (e) {
        // Refused by the device: those pins cannot move; unreachable: try on the next load.
        if (e instanceof ApiError && e.status >= 400 && e.status < 500) localStorage.removeItem(LEGACY);
      }
    }
    set({ error: null });
  };

  const change = (c: Change): Promise<void> => {
    pending.push(c);
    show();
    queue = queue.then(async () => {
      try {
        if (!loaded) await loadNow();
        if (!loaded) return;
        await put(c);
        set({ error: null });
      } catch (e) {
        set({ error: errMsg(e) });
        await fetchList().catch(() => undefined);
      } finally {
        pending = pending.filter((p) => p !== c);
        show();
      }
    });
    return queue;
  };

  return {
    pins: [],
    error: null,
    load: () => {
      queue = queue.then(async () => {
        await loadNow();
        show();
      });
      return queue;
    },
    find: (device, kind, ref) => get().pins.find((p) => same(p, device, kind, ref)),
    pin: (w, place) =>
      change((pins) => {
        const i = pins.findIndex((p) => same(p, w.device_id, w.kind, w.ref));
        if (i < 0) return [...pins, { ...w, place }];
        return pins.map((p, j) => (j === i ? { ...p, title: w.title || p.title, place } : p));
      }),
    unpin: (device, kind, ref) => change((pins) => pins.filter((p) => !same(p, device, kind, ref))),
    rename: (device, kind, ref, label) => {
      const l = label.trim();
      return change((pins) =>
        pins.map((p) => {
          if (!same(p, device, kind, ref)) return p;
          const next: Pin = { device_id: p.device_id, kind: p.kind, ref: p.ref, title: p.title, place: p.place };
          return l ? { ...next, label: l } : next;
        }),
      );
    },
    move: (from, to) =>
      change((pins) => {
        const old = pins.find((p) => same(p, from.device_id, from.kind, from.ref));
        // Another window moved it already.
        if (!old) return pins;
        return pins.filter((p) => p === old || !same(p, to.device_id, to.kind, to.ref)).map((p) => (p === old ? { ...p, ...to } : p));
      }),
    forgetDevices: (known) => {
      devices = known;
      show();
    },
    reset: () => {
      queue = Promise.resolve();
      base = [];
      tag = null;
      loaded = false;
      pending = [];
      devices = null;
      set({ pins: [], error: null });
    },
  };
});
