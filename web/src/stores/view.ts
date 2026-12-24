import { create } from 'zustand';
import { moveTo } from '../lib/screens';

export type DeviceTab = 'overview' | 'chats';

/** A device page in the main area; `keeper`: the device is known to hold Private copies. */
export interface DevicePageRef {
  device: string;
  tab: DeviceTab;
  keeper?: boolean;
  /** Grows on every open: a page opened again starts fresh. */
  seq: number;
}

interface ViewState {
  /** The open device page; null shows the open chat. */
  page: DevicePageRef | null;
  settings: boolean;
  openDevice: (device: string, tab?: DeviceTab, keeper?: boolean) => void;
  /** Opens a device page without a step for back (it is where back returns to). */
  showPage: (device: string, tab: DeviceTab, keeper?: boolean) => void;
  setTab: (tab: DeviceTab) => void;
  closePage: () => void;
  openSettings: (open: boolean) => void;
}

export const useViewStore = create<ViewState>((set, get) => ({
  page: null,
  settings: false,
  openDevice: (device, tab = 'overview', keeper) => moveTo(() => get().showPage(device, tab, keeper)),
  showPage: (device, tab, keeper) =>
    set({ page: { device, tab, keeper, seq: (get().page?.seq ?? 0) + 1 }, settings: false }),
  setTab: (tab) => {
    const { page } = get();
    if (page) moveTo(() => set({ page: { ...page, tab } }));
  },
  closePage: () => set({ page: null }),
  openSettings: (open) => set({ settings: open }),
}));
