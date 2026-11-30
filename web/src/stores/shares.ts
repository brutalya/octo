import { create } from 'zustand';
import { api, ApiError } from '../api/client';
import { errMsg } from '../lib/format';
import { useFilesStore } from './files';
import type { ShareFile, ShareUnit } from '../api/shares';

/**
 * This device's shared Private folders and files (docs/private-folders.md). Kept in memory only:
 * nothing about a unit is ever cached in the browser.
 */
interface SharesState {
  units: ShareUnit[];
  /** Listed entries per unit id. */
  files: Record<string, ShareFile[]>;
  /** A refused action. */
  error: string | null;
  load: () => Promise<void>;
  /** Shares a Private path in place (`from_path`) or makes a new folder (`name`), with these devices. */
  share: (what: { from_path: string } | { name: string }, nodeIds: string[]) => Promise<ShareUnit | null>;
  addMember: (id: string, nodeId: string) => Promise<void>;
  removeMember: (id: string, nodeId: string) => Promise<void>;
  leave: (id: string) => Promise<void>;
  setAutosync: (id: string, on: boolean) => Promise<void>;
  /** Renames the unit for every member and moves it here to the same new name. */
  renameUnit: (u: ShareUnit, name: string) => Promise<void>;
  get: (id: string, fid: string) => Promise<void>;
  /** Gets every file under `path` (inside the unit, '' = all) that is not here; returns how many. */
  getDir: (id: string, path: string) => Promise<number>;
  update: (id: string, f: ShareFile) => Promise<void>;
  keep: (id: string, f: ShareFile) => Promise<void>;
  saveCopy: (id: string, f: ShareFile) => Promise<void>;
  /** Deletes this device's copy only. */
  remove: (id: string, fid: string) => Promise<void>;
  renameFile: (id: string, fid: string, path: string) => Promise<void>;
  mkdir: (id: string, path: string) => Promise<void>;
  upload: (id: string, dir: string, files: File[]) => Promise<void>;
  /** Previews a file held here; `shownAt` is its path in the Private tree. */
  open: (id: string, f: ShareFile, shownAt: string) => Promise<void>;
}

const NOT_READY = 'This device is not ready to change the members yet. Try again shortly.';

const parentOf =(p: string) => (p.includes('/') ? p.slice(0, p.lastIndexOf('/')) : '');

export const useSharesStore = create<SharesState>((set, get) => {
  const load = async () => {
    let units: ShareUnit[];
    try {
      units = await api.shares();
    } catch {
      return; // not answered: keep what is shown
    }
    const lists = await Promise.all(units.map((u) => api.shareFiles(u.id).catch(() => get().files[u.id] ?? [])));
    set({ units, files: Object.fromEntries(units.map((u, i) => [u.id, lists[i]])) });
  };

  /** Runs `f`, then reloads the units (and the unshared Private tree when `private`). */
  const run = async <T>(f: () => Promise<T>, reloadPrivate = false): Promise<T | null> => {
    set({ error: null });
    let out: T | null = null;
    try {
      out = await f();
    } catch (e) {
      set({ error: errMsg(e) });
    }
    await Promise.all([load(), reloadPrivate ? useFilesStore.getState().load('private') : undefined]);
    return out;
  };

  return {
    units: [],
    files: {},
    error: null,
    load,
    share: (what, nodeIds) =>
      run(async () => {
        const u = await api.shareCreate(what);
        for (const n of nodeIds) await api.shareAddMember(u.id, n);
        return u;
      }, 'from_path' in what),
    addMember: async (id, nodeId) => {
      await run(() => api.shareAddMember(id, nodeId));
    },
    removeMember: async (id, nodeId) => {
      await run(async () => {
        try {
          await api.shareRemoveMember(id, nodeId);
        } catch (e) {
          // 409: the unit key has not reached this device yet (it comes with the next catch-up).
          if (e instanceof ApiError && e.status === 409) throw new Error(NOT_READY, { cause: e });
          throw e;
        }
      });
    },
    leave: async (id) => {
      await run(() => api.shareLeave(id), true);
    },
    setAutosync: async (id, on) => {
      // Shown at once; the reload puts it back if the server refused.
      set((s) => ({ units: s.units.map((u) => (u.id === id ? { ...u, autosync: on } : u)) }));
      await run(() => api.sharePatch(id, { autosync: on }));
    },
    renameUnit: async (u, name) => {
      const dir = u.kind === 'folder' ? parentOf(u.mount) : null;
      await run(() => api.sharePatch(u.id, dir === null ? { name } : { name, mount: dir ? `${dir}/${name}` : name }));
    },
    get: async (id, fid) => {
      await run(() => api.shareFetch(id, fid));
    },
    getDir: async (id, path) => (await run(() => api.shareFetchDir(id, path))) ?? 0,
    update: async (id, f) => {
      const o = f.outdated;
      if (o) await run(() => api.shareUpdate(id, f.file_id, o.ver));
    },
    keep: async (id, f) => {
      const o = f.outdated;
      if (o) await run(() => api.shareKeep(id, f.file_id, o.ver));
    },
    saveCopy: async (id, f) => {
      // A shared file's copy is an ordinary Private file.
      const o = f.outdated;
      if (o) await run(() => api.shareCopy(id, f.file_id, o.ver), true);
    },
    remove: async (id, fid) => {
      await run(() => api.shareDelete(id, fid));
    },
    renameFile: async (id, fid, path) => {
      await run(() => api.shareRename(id, fid, path));
    },
    mkdir: async (id, path) => {
      await run(() => api.shareMkdir(id, path));
    },
    upload: async (id, dir, files) => {
      await run(async () => {
        for (const f of files) await api.shareUpload(id, dir, f);
      });
    },
    open: (id, f, shownAt) => useFilesStore.getState().openWith('private', shownAt, () => api.shareContent(id, f.file_id)),
  };
});
