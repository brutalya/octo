import { create } from 'zustand';
import { api } from '../api/client';
import { errMsg } from '../lib/format';
import type { PinPlace, Window as Pin, WindowKind } from '../api/types';

/** Pins this browser kept before they moved to the device (`<node>/<thread>`). */
const LEGACY = 'octo.pins';

/** A window to pin: what it is and its title now. */
export type WindowRef = Pick<Pin, 'device_id' | 'kind' | 'ref' | 'title'>;

export const chatWindow = (device: string, thread: string, title: string): WindowRef => ({
  device_id: device,
  kind: 'chat',
  ref: thread,
  title,
});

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
      return m ? [{ device_id: m[1], kind: 'chat' as const, ref: m[2], title: '', place: 'device' as const }] : [];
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
  /** Drops (here) the pins of devices not in `known`; the device drops them too on its next read. */
  forgetDevices: (known: string[]) => void;
}

/** Windows pinned in this device's UI, kept by the device (`/api/windows/pins`). */
export const usePinsStore = create<PinsState>((set, get) => {
  // One save at a time, in order.
  let queue: Promise<void> = Promise.resolve();

  const save = (next: Pin[]): Promise<void> => {
    set({ pins: next });
    queue = queue.then(async () => {
      try {
        set({ pins: await api.setPins(get().pins), error: null });
      } catch (e) {
        set({ error: errMsg(e) });
        try {
          set({ pins: await api.pins() });
        } catch {
          // device unreachable: keep what is shown
        }
      }
    });
    return queue;
  };

  return {
    pins: [],
    error: null,
    load: async () => {
      try {
        const pins = await api.pins();
        const old = legacy();
        if (old === null) {
          set({ pins, error: null });
          return;
        }
        const add = old.filter((o) => !pins.some((p) => same(p, o.device_id, o.kind, o.ref)));
        set({ pins: await api.setPins([...pins, ...add]), error: null });
        localStorage.removeItem(LEGACY);
      } catch (e) {
        set({ error: errMsg(e) });
      }
    },
    find: (device, kind, ref) => get().pins.find((p) => same(p, device, kind, ref)),
    pin: (w, place) => {
      const { pins } = get();
      const i = pins.findIndex((p) => same(p, w.device_id, w.kind, w.ref));
      if (i < 0) return save([...pins, { ...w, place }]);
      return save(pins.map((p, j) => (j === i ? { ...p, title: w.title || p.title, place } : p)));
    },
    unpin: (device, kind, ref) => save(get().pins.filter((p) => !same(p, device, kind, ref))),
    rename: (device, kind, ref, label) => {
      const l = label.trim();
      return save(
        get().pins.map((p) => {
          if (!same(p, device, kind, ref)) return p;
          const next: Pin = { device_id: p.device_id, kind: p.kind, ref: p.ref, title: p.title, place: p.place };
          return l ? { ...next, label: l } : next;
        }),
      );
    },
    forgetDevices: (known) => {
      const kept = get().pins.filter((p) => known.includes(p.device_id));
      if (kept.length !== get().pins.length) set({ pins: kept });
    },
  };
});
