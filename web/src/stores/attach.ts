import { create } from 'zustand';
import type { AttachmentRef } from '../api/types';

/** Files picked in the Files panel for the next message (shown as one chip in the input). */
interface AttachState {
  fromFiles: AttachmentRef[];
  add: (refs: AttachmentRef[]) => void;
  clear: () => void;
}

export const sameAttachment = (a: AttachmentRef, b: AttachmentRef): boolean =>
  a.space === b.space &&
  (a.unit || b.unit ? a.unit === b.unit && a.file_id === b.file_id : a.path === b.path);

export const useAttachStore = create<AttachState>((set) => ({
  fromFiles: [],
  add: (refs) =>
    set((s) => ({
      fromFiles: [...s.fromFiles, ...refs.filter((r) => !s.fromFiles.some((x) => sameAttachment(x, r)))],
    })),
  clear: () => set({ fromFiles: [] }),
}));
