import { create } from 'zustand';
import { moveTo } from '../lib/screens';

export type DeviceTab = 'overview' | 'chats' | `terminal:${string}` | `port:${string}`;

/** The tab of the terminal `key` (see the terminals store). */
export const terminalTab = (key: string): DeviceTab => `terminal:${key}`;

/** The tab of the web port `key` (see the ports store). */
export const portTab = (key: string): DeviceTab => `port:${key}`;

/** A device page in the main area. */
export interface DevicePageRef {
  device: string;
  tab: DeviceTab;
  /** Grows on every open: a page opened again starts fresh. */
  seq: number;
}

interface ViewState {
  /** The open device page; null shows the open chat. */
  page: DevicePageRef | null;
  settings: boolean;
  /** The Add device dialog is open. */
  adding: boolean;
  /** Settings opens on Create a network with this relay code (may be empty). */
  relayCode: string | null;
  openDevice: (device: string, tab?: DeviceTab) => void;
  /** Opens a device page without a step for back (it is where back returns to). */
  showPage: (device: string, tab: DeviceTab) => void;
  /** The device of the open page goes by another id now; nothing else on screen changes. */
  movePage: (device: string) => void;
  setTab: (tab: DeviceTab) => void;
  /** The open tab was closed: back does not return to it. */
  leaveTab: () => void;
  closePage: () => void;
  openSettings: (open: boolean) => void;
  openAdd: (open: boolean) => void;
  openCreate: (relayCode: string) => void;
}

export const useViewStore = create<ViewState>((set, get) => ({
  page: null,
  settings: false,
  adding: false,
  relayCode: null,
  openDevice: (device, tab = 'overview') => moveTo(() => get().showPage(device, tab)),
  showPage: (device, tab) =>
    set({ page: { device, tab, seq: (get().page?.seq ?? 0) + 1 }, settings: false }),
  movePage: (device) => {
    const { page } = get();
    if (page) set({ page: { device, tab: page.tab === 'chats' ? 'overview' : page.tab, seq: page.seq + 1 } });
  },
  setTab: (tab) => {
    const { page } = get();
    if (page) moveTo(() => set({ page: { ...page, tab } }));
  },
  leaveTab: () => {
    const { page } = get();
    if (page) set({ page: { ...page, tab: 'overview' } });
  },
  closePage: () => set({ page: null }),
  openSettings: (open) => set({ settings: open }),
  openAdd: (open) => set({ adding: open }),
  openCreate: (relayCode) => set({ adding: false, settings: true, relayCode }),
}));
