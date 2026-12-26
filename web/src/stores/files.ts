import { create } from 'zustand';
import { api, ApiError } from '../api/client';
import { errMsg } from '../lib/format';
import { HEAD_BYTES, isBinary } from '../lib/binary';
import { uniqueName } from '../lib/files';
import { putCache, pruneCache, readCache } from '../lib/filesCache';
import { TRY_MS } from '../lib/deviceLink';
import type { Holder, Line, Reach, SharedEntry } from '../lib/shared';
import { useTransfersStore } from './transfers';
import type { FileEntry, Space } from '../api/types';

const PREVIEW_MAX = 200_000;

interface Preview {
  space: Space;
  path: string;
  text: string;
  /** Object URL of an image preview (revoked when the preview goes away). */
  imageUrl?: string;
}

const IMAGE_RE = /\.(png|jpe?g|webp|gif)$/i;

/** Misses in a row (each one a retry) before a device counts as offline instead of connecting. */
const RETRIES = 3;

const UNREACHABLE = 'Device unreachable';
const unreachable = (e: unknown) =>
  (e instanceof ApiError && e.status === 502) || /node unreachable/i.test(errMsg(e));

/** How another device is doing, keyed by node id. */
export interface DeviceLink {
  name: string;
  state: Reach;
  /** Was offline and is asked again (Reconnect, or it came back); for `TRY_MS` at most. */
  retried?: boolean;
}

interface ShareFileRef {
  id: string;
  fid: string;
}

interface FilesState {
  /** Private: this device's files. Public: every file of the network as this device knows it.
   * Always asked here, whichever device is open for chats. */
  entries: Record<Space, Line[]>;
  /** Members with an older Octo: their Public files come from their own list (`others`). */
  older: string[];
  preview: Preview | null;
  /** A failed action or load; a device that merely does not answer shows in `links`, never here. */
  error: string | null;
  links: Record<string, DeviceLink>;
  /** Drops cached entries of every device not in `keep` (unpaired or gone). */
  prune: (keep: string[]) => void;
  load: (space: Space) => Promise<void>;
  /** Returns the entries the server stored (fewer than `files` if some failed). `nodeId` = another device (a chat's attachments). */
  upload: (space: Space, dir: string, files: File[], nodeId?: string | null) => Promise<FileEntry[]>;
  mkdir: (space: Space, path: string) => Promise<void>;
  open: (space: Space, path: string) => Promise<void>;
  /** Opens a file of a shared folder, or a shared file, under the path it is shown at. */
  openShared: (share: ShareFileRef, path: string) => Promise<void>;
  /** Files of these spaces can be opened in other apps of this device. */
  otherApps: Record<Space, boolean>;
  loadOtherApps: () => Promise<void>;
  /** Asks for an app and opens the file in it. */
  openInApp: (space: Space, path: string, share?: ShareFileRef) => Promise<void>;
  closePreview: () => void;
  /** The same space on the other devices (this device is `entries`). */
  others: Record<Space, Holder[]>;
  /** `online: false` = not asked now (its last list is kept). `listed`: its files are in this
   * device's own list already, only whether it is there matters. */
  loadOthers: (space: Space, devices: { id: string; name: string; online?: boolean; listed?: boolean }[]) => Promise<void>;
  /** Forgets that these devices did not answer: they are connecting again until the next load settles. */
  retry: (ids: string[]) => void;
  /** Has this device pull files that are only on other devices into the same folders; returns how many started. */
  getHere: (space: Space, items: SharedEntry[]) => Promise<number>;
  /** False when any device could not delete it; the failure is in `error`. */
  removeEverywhere: (space: Space, e: SharedEntry) => Promise<boolean>;
  renameEverywhere: (space: Space, e: SharedEntry, newPath: string) => Promise<void>;
  /** Removes the copies of a Public file or folder here; returns how many had to stay (null = failed). */
  removeHere: (e: SharedEntry) => Promise<number | null>;
  /** Has this device copy a Public file into Private (same folder); once it landed, removes every Public copy. */
  moveToPrivate: (e: SharedEntry) => Promise<void>;
  /** Follows a Public folder move on the server and reloads Public once it ended (whether Settings is open or not). */
  watchMove: () => void;
}

/** How often a running Public folder move is asked about. */
export const MOVE_POLL_MS = 1000;

const parentOf = (path: string) => (path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');
const nameOf = (path: string) => path.slice(path.lastIndexOf('/') + 1);
const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);
/** Holders that answered this session (a cached-only one cannot serve the file). */
const live = (e: SharedEntry) =>
  e.on
    .filter((h) => !h.stale)
    .map((h) => h.id)
    .filter((id): id is string => id !== null);

/** Holders that have to be told of every change. */
const told = (e: SharedEntry) => e.on.filter((h) => !h.synced);
/** This device's own list has it, so a change goes to every device through it. */
const listed = (e: SharedEntry) => e.here || e.on.some((h) => h.synced);

async function selfId(): Promise<string> {
  const me = (await api.nodes()).find((n) => n.is_self);
  if (!me) throw new Error('This device is not ready yet');
  return me.node_id;
}

export const useFilesStore = create<FilesState>((set, get) => {
  const misses = new Map<string, number>();
  /** Per `<space>/<device>`: the last loadOthers call that asked it (only its answer is taken). */
  const latest = new Map<string, number>();
  let calls = 0;
  /** The last load failed for a real reason (not just no answer); a later good load clears it. */
  let loadFailed = false;

  /** Counts a miss for `key`; returns the resulting state. */
  const miss = (key: string): Reach => {
    const n = (misses.get(key) ?? 0) + 1;
    misses.set(key, n);
    return n >= RETRIES ? 'offline' : 'connecting';
  };
  /** Requests for a device's files under way. */
  const pending = new Map<string, number>();
  const limits = new Map<string, ReturnType<typeof setTimeout>>();
  /** A device asked again is offline once more when it has not answered in `TRY_MS`, even if a request still hangs. */
  const limitRetry = (id: string) => {
    clearTimeout(limits.get(id));
    limits.set(
      id,
      setTimeout(() => {
        limits.delete(id);
        const l = get().links[id];
        if (l?.state !== 'connecting' || !l.retried) return;
        // Nothing is asking it (the panel was left): the next ask starts afresh.
        if (pending.get(id)) misses.set(id, RETRIES);
        else misses.delete(id);
        const off = (hs: Holder[]) => hs.map((h): Holder => (h.id === id && h.stale ? { ...h, stale: 'offline' } : h));
        set((s) => ({
          links: { ...s.links, [id]: { name: l.name, state: 'offline' } },
          others: { private: off(s.others.private), public: off(s.others.public) },
        }));
      }, TRY_MS),
    );
  };

  const fail = (e: unknown) => set({ error: unreachable(e) ? UNREACHABLE : errMsg(e) });

  /** Runs `f`; failures land in `error`. True when it went through. */
  const attempt = async (f: () => Promise<void>) => {
    set({ error: null });
    try {
      await f();
      return true;
    } catch (e) {
      fail(e);
      return false;
    }
  };

  /** Runs `f`; failures land in `error`. */
  const run = async (f: () => Promise<void>) => {
    await attempt(f);
  };

  const load = async (space: Space) => {
    try {
      if (space === 'public') {
        const list = await api.publicList();
        set((s) => ({ entries: { ...s.entries, public: list.entries }, older: list.older }));
        if (!list.available) throw new Error('Public folder is not available');
      } else {
        const list = await api.filesOn(null, space);
        set((s) => ({ entries: { ...s.entries, [space]: list } }));
      }
      if (loadFailed) set({ error: null });
      loadFailed = false;
    } catch (e) {
      loadFailed = true;
      fail(e);
    }
  };

  /** Replaces the preview and releases the previous object URL. */
  const setPreview = (next: Preview | null) => {
    const old = get().preview?.imageUrl;
    if (old) URL.revokeObjectURL(old);
    set({ preview: next });
  };

  /** Previews `path` with the content `blob` gives (an image as such, anything else as text). */
  const showBlob = async (space: Space, path: string, blob: () => Promise<Blob>) => {
    const b = await blob();
    if (IMAGE_RE.test(path)) {
      setPreview({ space, path, text: '', imageUrl: URL.createObjectURL(b) });
      return;
    }
    let text = await b.text();
    if (text.length > PREVIEW_MAX) text = text.slice(0, PREVIEW_MAX) + '…';
    setPreview({ space, path, text });
  };

  /** Paths on their way to another app (a large Private file takes a while): a second tap waits. */
  const opening = new Set<string>();
  const inApp = async (space: Space, path: string, share: ShareFileRef | undefined, choose: boolean) => {
    const key = `${space}/${path}`;
    if (opening.has(key)) return;
    opening.add(key);
    try {
      await api.openWith({ space, path, share }, choose);
    } finally {
      opening.delete(key);
    }
  };

  /** Shows a file of this device here, or in another app if Octo has no preview for it. */
  const show = async (space: Space, path: string, share?: ShareFileRef) => {
    if (get().otherApps[space] && !IMAGE_RE.test(path)) {
      const start = share ? api.shareHead(share.id, share.fid, HEAD_BYTES) : api.fileHead(space, path, HEAD_BYTES);
      if (isBinary(path, await start)) return inApp(space, path, share, false);
    }
    await showBlob(space, path, () => (share ? api.shareContent(share.id, share.fid) : api.fileBlobOn(null, space, path)));
  };

  const under = (p: string, path: string) => p === path || p.startsWith(path + '/');
  /** Applies a change made on the other devices to their last fetched lists. */
  const editOthers = (space: Space, f: (e: FileEntry) => FileEntry | null) =>
    set((s) => ({
      others: {
        ...s.others,
        [space]: s.others[space].map((h) => ({
          ...h,
          entries: h.entries.map(f).filter((e): e is FileEntry => e !== null),
        })),
      },
    }));
  const dropOthers = (space: Space, path: string) => editOthers(space, (e) => (under(e.path, path) ? null : e));
  const renameOthers = (space: Space, from: string, to: string) =>
    editOthers(space, (e) => (under(e.path, from) ? { ...e, path: to + e.path.slice(from.length) } : e));

  const deleteOn = async (space: Space, e: SharedEntry) => {
    if (space === 'public' && listed(e)) await api.publicDelete(e.path, e.version ?? null);
    else if (e.here) await api.deleteFileOn(null, space, e.path);
    for (const h of told(e)) await api.deleteFileOn(h.id, space, e.path);
  };

  let watching = false;
  const watchMove = async () => {
    if (watching) return;
    watching = true;
    try {
      for (let missed = 0; missed < RETRIES; ) {
        let state: string | null = null;
        try {
          state = (await api.filesView()).status.state;
          missed = 0;
        } catch {
          missed++; // not answered: ask again, a few times
        }
        if (state !== null && state !== 'moving') break;
        await new Promise((r) => setTimeout(r, MOVE_POLL_MS));
      }
    } finally {
      watching = false;
    }
    await load('public');
  };

  return {
    entries: { private: [], public: [] },
    older: [],
    preview: null,
    error: null,
    links: {},
    prune: pruneCache,
    load,
    watchMove: () => void watchMove(),
    upload: async (space, dir, files, nodeId = null) => {
      const stored: FileEntry[] = [];
      await run(async () => {
        try {
          for (const f of files) {
            if (nodeId !== null) {
              stored.push(...(await api.uploadOn(nodeId, space, dir, f)));
              continue;
            }
            // Here: with progress, and the strip can stop it.
            const up = useTransfersStore.getState().beginUpload(space, join(dir.replace(/\/+$/, ''), f.name), f.size);
            try {
              stored.push(...(await api.uploadOn(null, space, dir, f, { onProgress: up.progress, signal: up.signal })));
            } catch (e) {
              if (up.signal.aborted) return; // cancelled: the rest is not sent either
              throw e;
            } finally {
              up.end();
            }
          }
        } finally {
          if (nodeId === null) await load(space);
        }
      });
      return stored;
    },
    mkdir: async (space, path) => {
      await run(() => api.mkdirOn(null, space, path));
      await load(space);
    },
    open: (space, path) => run(() => show(space, path)),
    openShared: (share, path) => run(() => show('private', path, share)),
    otherApps: { private: false, public: false },
    loadOtherApps: async () => {
      try {
        const v = await api.filesView();
        const can = v.can_open_with === true;
        set({ otherApps: { public: can, private: can && v.open_private } });
      } catch {
        // not answered: keep what is known
      }
    },
    openInApp: (space, path, share) => run(() => inApp(space, path, share, true)),
    closePreview: () => setPreview(null),
    others: { private: [], public: [] },
    retry: (ids) => {
      for (const id of ids) misses.delete(id);
      set((s) => ({
        links: Object.fromEntries(
          Object.entries(s.links).map(([id, l]) => [id, ids.includes(id) ? { name: l.name, state: 'connecting', retried: true } : l]),
        ),
      }));
      ids.forEach(limitRetry);
    },
    loadOthers: async (space, devices) => {
      // Only Public is ever cached; Private lives in memory for the session.
      const cache = space === 'public' ? readCache() : {};
      const again: string[] = [];
      // Right away: what is known (shown or cached) while the devices are asked.
      set((s) => {
        const before = new Map(s.others[space].map((h) => [h.id, h]));
        // Offline only because it was not asked, and asked now: connecting until it answers.
        const back = (d: (typeof devices)[number]) => d.online !== false && (misses.get(d.id) ?? 0) < RETRIES;
        const next = devices
          .map((d): Holder | null => {
            const kept = before.get(d.id);
            const cached = cache[d.id];
            if (d.listed) return null;
            if (kept?.stale === 'offline' && back(d)) return { ...kept, stale: 'connecting' };
            return kept ?? (cached ? { id: d.id, name: d.name, entries: cached, stale: 'connecting' } : null);
          })
          .filter((h): h is Holder => h !== null);
        const links: Record<string, DeviceLink> = {};
        for (const d of devices) {
          const link = s.links[d.id];
          if (d.listed) links[d.id] = { name: d.name, state: d.online === false ? 'offline' : 'online' };
          else if (link?.state === 'offline' && back(d)) {
            links[d.id] = { name: d.name, state: 'connecting', retried: true };
            again.push(d.id);
          } else links[d.id] = link ?? { name: d.name, state: d.online === false ? 'offline' : 'connecting' };
        }
        return { others: { ...s.others, [space]: next }, links };
      });
      again.forEach(limitRetry);
      for (const k of [...misses.keys()]) if (!devices.some((d) => d.id === k)) misses.delete(k);
      const ask = devices.filter((d) => !d.listed);
      if (space === 'public') pruneCache(ask.map((d) => d.id));

      const call = ++calls;
      for (const d of devices) latest.set(`${space}/${d.id}`, call);

      /** Takes in one device's answer (`undefined` = not asked) as soon as it comes. */
      const settle = (d: (typeof devices)[number], entries: FileEntry[] | null | undefined) => {
        // A newer load has asked (or marked) this device since: its outcome counts, not this one.
        if (latest.get(`${space}/${d.id}`) !== call) return;
        let state: Reach;
        if (entries) {
          misses.delete(d.id);
          state = 'online';
        } else if (entries === undefined) {
          misses.delete(d.id); // not asked is no miss
          state = 'offline';
        } else {
          state = miss(d.id);
        }
        set((s) => {
          if (!(d.id in s.links)) return s; // left the network while it was asked
          const at = s.others[space].findIndex((h) => h.id === d.id);
          const prev = at >= 0 ? s.others[space][at] : undefined;
          // A device that did not answer keeps its last list, so the tree does not flicker.
          const holder: Holder | undefined = entries
            ? { id: d.id, name: d.name, entries }
            : prev && { ...prev, name: d.name, stale: state as 'connecting' | 'offline' };
          let next = s.others[space];
          if (holder && prev) next = next.map((h, i) => (i === at ? holder : h));
          else if (holder) {
            // In the order of `devices`, among the holders shown.
            const rank = (h: Holder) => devices.findIndex((x) => x.id === h.id);
            next = [...next, holder].sort((a, b) => rank(a) - rank(b));
          }
          const link: DeviceLink = { name: d.name, state };
          if (state === 'connecting' && s.links[d.id].retried) link.retried = true;
          return { others: { ...s.others, [space]: next }, links: { ...s.links, [d.id]: link } };
        });
        if (entries && space === 'public') putCache(d.id, entries);
      };

      await Promise.all(
        ask.map(async (d) => {
          if (d.online === false) return settle(d, undefined); // not asked
          let entries: FileEntry[] | null;
          pending.set(d.id, (pending.get(d.id) ?? 0) + 1);
          try {
            entries = await api.filesOn(d.id, space);
          } catch {
            entries = null; // no answer this time
          }
          pending.set(d.id, (pending.get(d.id) ?? 1) - 1);
          settle(d, entries);
        }),
      );
    },
    getHere: async (space, items) => {
      let started = 0;
      await run(async () => {
        for (const e of items) {
          const from = live(e);
          if (e.here || e.kind !== 'file' || !from.length) continue;
          const version = e.version ?? undefined;
          await useTransfersStore.getState().start({ space, path: e.path, from, version }, e.size);
          started++;
        }
      });
      return started;
    },
    removeEverywhere: async (space, e) => {
      const ok = await attempt(async () => {
        await deleteOn(space, e);
        const p = get().preview;
        if (p && p.space === space && (p.path === e.path || p.path.startsWith(e.path + '/'))) setPreview(null);
      });
      if (ok) dropOthers(space, e.path);
      await load(space);
      return ok;
    },
    renameEverywhere: async (space, e, newPath) => {
      await run(async () => {
        if (space === 'public' && listed(e)) await api.publicRename(e.path, e.version ?? null, newPath);
        else if (e.here) await api.renameFileOn(null, space, e.path, newPath);
        for (const h of told(e)) await api.renameFileOn(h.id, space, e.path, newPath);
      });
      renameOthers(space, e.path, newPath);
      await load(space);
    },
    removeHere: async (e) => {
      let kept: number | null = null;
      await run(async () => {
        kept = await api.publicRemove(e.path, e.version ?? null);
      });
      await load('public');
      const p = get().preview;
      if (p?.space === 'public' && under(p.path, e.path) && !get().entries.public.some((x) => x.path === p.path && x.here !== false)) {
        setPreview(null);
      }
      return kept;
    },
    moveToPrivate: async (e) => {
      const holders = live(e);
      if (e.kind !== 'file' || (!e.here && !holders.length)) return;
      await run(async () => {
        // A file that is here is copied within this device.
        const from = e.here ? [await selfId()] : holders;
        const dir = parentOf(e.path);
        const inDir = (await api.filesOn(null, 'private'))
          .filter((x) => parentOf(x.path) === dir)
          .map((x) => nameOf(x.path));
        const to = join(dir, uniqueName(nameOf(e.path), inDir));
        const version = e.version ?? undefined;
        const req = { space: 'public' as const, path: e.path, from, version, to_space: 'private' as const, to_path: to };
        await useTransfersStore.getState().start(req, e.size, async () => {
          // Only once the private copy is stored.
          await run(async () => {
            await deleteOn('public', e);
            dropOthers('public', e.path);
          });
          await load('public');
        });
      });
    },
  };
});
