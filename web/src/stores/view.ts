import { create } from 'zustand';
import { useThreadsStore } from './threads';

export type DeviceTab = 'overview' | 'chats';

/** A device page in the main area; `keeper`: the device is known to hold Private copies. */
export interface DevicePageRef {
  device: string;
  tab: DeviceTab;
  keeper?: boolean;
}

interface ViewState {
  /** The open device page; null shows the open chat. */
  page: DevicePageRef | null;
  settings: boolean;
  openDevice: (device: string, tab?: DeviceTab, keeper?: boolean) => void;
  setTab: (tab: DeviceTab) => void;
  closePage: () => void;
  openSettings: (open: boolean) => void;
}

export const useViewStore = create<ViewState>((set, get) => ({
  page: null,
  settings: false,
  openDevice: (device, tab = 'overview', keeper) => set({ page: { device, tab, keeper }, settings: false }),
  setTab: (tab) => {
    const { page } = get();
    if (page) set({ page: { ...page, tab } });
  },
  closePage: () => set({ page: null }),
  openSettings: (open) => set({ settings: open }),
}));

// A chat that opens (picked anywhere, or just created) replaces the device page.
useThreadsStore.subscribe((s, prev) => {
  if (s.activeId !== null && s.activeId !== prev.activeId && useViewStore.getState().page) {
    useViewStore.getState().closePage();
  }
});
