import { useEffect, useRef, useState, type DragEvent } from 'react';
import { FolderPlus, Loader2, Lock, PanelRightClose, PanelRightOpen, Upload, X } from 'lucide-react';
import { useFilesStore, type DeviceLink } from '../stores/files';
import { useThreadsStore } from '../stores/threads';
import { useNodesStore } from '../stores/nodes';
import { useAttachStore } from '../stores/attach';
import { useSharesStore } from '../stores/shares';
import { FileTree } from './FileTree';
import { TransferStrip } from './Transfers';
import { useTransfersStore } from '../stores/transfers';
import type { Reach, SharedEntry } from '../lib/shared';
import { attachDisableReason, baseName, mergedSpaceEntries, nodeName } from '../lib/shareTree';
import { api, ApiError } from '../api/client';
import { errMsg } from '../lib/format';
import type { AttachmentRef, Space } from '../api/types';
import { useBack } from '../lib/back';

/** Most files, bytes per file and total bytes one message can carry (the server's limits). */
const MAX_ATTACH = 10;
const MAX_FILE_BYTES = 20 * 1024 * 1024;
const MAX_TOTAL_BYTES = 40 * 1024 * 1024;

/** Why these files cannot go into one message (`null` = they can). Checked before anything is pulled. */
function attachLimit(sizes: number[]): string | null {
  if (sizes.length > MAX_ATTACH) return `Up to ${MAX_ATTACH} files`;
  if (sizes.some((n) => n > MAX_FILE_BYTES)) return 'Up to 20 MB a file';
  if (sizes.reduce((a, n) => a + n, 0) > MAX_TOTAL_BYTES) return 'Up to 40 MB total';
  return null;
}

const REFRESH_MS = 20_000;
const RETRY_MS = 3_000;

/**
 * Loads this device's files and, for Public, the other devices'; for Private, this device's shared
 * folders and files.
 */
async function pull(space: Space) {
  const st = useFilesStore.getState();
  const all = useNodesStore.getState().nodes;
  if (space === 'private') {
    await Promise.all([st.load(space), useSharesStore.getState().load()]);
    return;
  }
  // This device's own list has the files of the others; only a member with an older Octo is asked.
  await st.load(space);
  // An empty node list means it is not loaded yet: nothing may be dropped from the cache for that.
  if (all.length === 0) return;
  const { older } = useFilesStore.getState();
  const others = all.filter((n) => !n.is_self);
  await st.loadOthers('public', others.map((n) => ({ id: n.node_id, name: n.name, online: n.online, listed: !older.includes(n.node_id) })));
}

const TABS: { space: Space; label: string }[] = [
  { space: 'private', label: 'Private' },
  { space: 'public', label: 'Public' },
];

export function FilesPanel({
  sheet = false,
  onClose,
  onNavigate,
}: { sheet?: boolean; onClose?: () => void; onNavigate?: () => void } = {}) {
  const threadSpace = useThreadsStore((s) => s.threads.find((t) => t.id === s.activeId)?.space ?? null);
  const preview = useFilesStore((s) => s.preview);
  const filesError = useFilesStore((s) => s.error);
  const sharesError = useSharesStore((s) => s.error);
  const links = useFilesStore((s) => s.links);
  const [collapsed, setCollapsed] = useState(false);
  const [choice, setChoice] = useState<{ forThread: Space | null; space: Space } | null>(null);
  const [newRoot, setNewRoot] = useState(false);
  const [over, setOver] = useState(false);
  const [picked, setPicked] = useState<{ ctx: string; paths: Set<string> }>({ ctx: '', paths: new Set() });
  const [busy, setBusy] = useState(false);
  const [fetchCount, setFetchCount] = useState(0);
  const [reasonState, setReasonState] = useState<{ ctx: string; text: string } | null>(null);
  const fileInput = useRef<HTMLInputElement>(null);
  const nodes = useNodesStore((s) => s.nodes);
  const selectedId = useNodesStore((s) => s.selectedId);
  const entries = useFilesStore((s) => s.entries);
  const others = useFilesStore((s) => s.others);
  const units = useSharesStore((s) => s.units);
  const unitFiles = useSharesStore((s) => s.files);

  // An explicit tab pick is kept until the active thread's space changes.
  const space: Space = choice && choice.forThread === threadSpace ? choice.space : (threadSpace ?? 'public');
  const ctx = `${space}:${threadSpace ?? ''}:${selectedId ?? ''}`;
  const selected = picked.ctx === ctx ? picked.paths : new Set<string>();
  const reason = reasonState?.ctx === ctx ? reasonState.text : null;
  const setReason = (text: string | null) => setReasonState(text ? { ctx, text } : null);

  // Files are this device's, whichever device is open for chats; "here" is this device.
  const me = nodes.find((n) => n.is_self)?.node_id ?? null;
  const device = nodes.find((n) => n.is_self)?.name ?? 'this device';
  const chatDeviceName = selectedId ? nodeName(selectedId, nodes) : device;
  // The other devices whose public files join the tree (Private ones come in shared folders).
  // Every member counts, online or not: one that drops out for a moment keeps its files on
  // screen (it is just not asked), so the tree does not flicker with the online status. A change
  // of that status pulls again at once: a device that just came online (a new pairing, a
  // reconnect) is asked right away instead of staying "offline" until the next refresh.
  const othersKey = nodes
    .filter((n) => !n.is_self)
    .map((n) => `${n.node_id}:${n.online}`)
    .join(',');
  const shown = sheet || !collapsed;
  // Auto-sync is this device's own setting.
  const [publicSync, setPublicSync] = useState<boolean | null>(null);
  useEffect(() => {
    if (!shown) return;
    let live = true;
    void useFilesStore.getState().loadOtherApps();
    api.settings().then(
      (v) => live && setPublicSync(v.public_sync),
      () => live && setPublicSync(null),
    );
    return () => {
      live = false;
    };
  }, [shown]);
  // Transfers started before (another tab, a reload) and the free space a Get is weighed against.
  useEffect(() => {
    if (!shown) return;
    const t = useTransfersStore.getState();
    void t.refresh();
    void t.loadFree(space);
  }, [shown, space]);
  const toggleSync = () => {
    const next = !publicSync;
    setPublicSync(next);
    api.patchSettings({ public_sync: next }).then(
      (v) => {
        setPublicSync(v.public_sync);
        // The first pull starts right away: show what it brought soon.
        if (v.public_sync) setTimeout(() => void useFilesStore.getState().load('public'), 3000);
      },
      () => setPublicSync(!next),
    );
  };

  /** Bumped by Reconnect to start the refresh loop anew. */
  const [round, setRound] = useState(0);
  useEffect(() => {
    if (!shown) return;
    let live = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    // Files change on other devices (and arrive by sync): the open panel follows every 20 s,
    // and a device that has not answered is tried again every few seconds.
    const tick = async () => {
      await pull(space);
      if (!live) return;
      const waiting =
        space === 'public' && Object.values(useFilesStore.getState().links ?? {}).some((l) => l.state === 'connecting');
      timer = setTimeout(() => void tick(), waiting ? RETRY_MS : REFRESH_MS);
    };
    void tick();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [space, shown, othersKey, round]);

  const error = filesError ?? (space === 'private' ? sharesError : null);
  const trying = useNodesStore((s) => s.trying);
  const nodeOnline = (id: string) => nodes.find((n) => n.node_id === id)?.online === true;
  // Only Public asks the other devices for files; on Private a device is as reachable as its node.
  const state = (id: string, l: DeviceLink): 'tried' | 'offline' | null => {
    const n = nodes.find((x) => x.node_id === id);
    if (space === 'private') return !n || n.online ? null : trying.includes(id) ? 'tried' : 'offline';
    if (l.state !== 'online' && trying.includes(id)) return 'tried';
    if (l.state === 'offline') return 'offline';
    return l.state === 'connecting' && l.retried ? 'tried' : null;
  };
  const inState = (want: 'tried' | 'offline') => Object.entries(links ?? {}).filter(([id, l]) => state(id, l) === want);
  const offline = inState('offline');
  const tried = inState('tried');
  const names = (of: typeof offline) => of.map(([, l]) => l.name).join(', ');
  const reconnect = () => {
    const ids = offline.map(([id]) => id);
    for (const id of ids) useNodesStore.getState().reconnect(id);
    // An online device only failed to answer: ask it again now. An offline one is asked once it is back.
    useFilesStore.getState().retry(ids.filter(nodeOnline));
    setRound((n) => n + 1);
  };

  const select = (paths: string[], on: boolean) => {
    setReason(null);
    setPicked(() => {
      const next = new Set(selected);
      for (const p of paths) {
        if (on) next.add(p);
        else next.delete(p);
      }
      return { ctx, paths: next };
    });
  };

  const canAttach = threadSpace === space && (space === 'public' || !selectedId || units.some((u) => u.members.includes(selectedId)));
  const allMerged = mergedSpaceEntries(space, device, entries[space], others[space], units, unitFiles, me, nodes);
  const byPath = new Map(allMerged.map((e) => [e.path, e]));
  const limit = attachLimit([...selected].map((p) => byPath.get(p)?.size ?? 0));

  /**
   * Attaches `items` to the active chat. Files missing on the chat device are fetched directly on
   * that node from an online holder first; offline holders are reported in `reason` while the rest
   * still attaches.
   */
  const attach = async (items: SharedEntry[]) => {
    const chatNode = selectedId;
    const chatNodeId = chatNode ?? me;
    const ready: SharedEntry[] = [];
    const failures: string[] = [];
    const toFetch: { entry: SharedEntry; fromIds: string[]; label: string }[] = [];
    /** Why a file cannot be fetched now: its holders are being tried, or are offline. */
    const unreachable = (e: SharedEntry, ids: string[], names: string[]) => {
      const who = names.length ? names.join(', ') : chatDeviceName;
      const tried = names.filter((_, i) => trying.includes(ids[i]));
      if (tried.length) return `${baseName(e.path)}: connecting to ${tried.join(', ')}`;
      return `${baseName(e.path)}: ${who} ${names.length > 1 ? 'are' : 'is'} offline`;
    };
    const over = attachLimit(items.map((e) => e.size));
    if (over) {
      setReason(over);
      return;
    }

    for (const e of items) {
      const why = attachDisableReason(e, space, threadSpace, chatNode, chatDeviceName);
      if (why) {
        failures.push(why);
        continue;
      }
      const heldOnChat = e.share?.file
        ? chatNode === null
          ? e.here
          : e.share.file.holders.includes(chatNode)
        : chatNode === null
          ? e.here
          : // one that keeps in step may have the content under another name only: it says itself
            e.on.some((h) => h.id === chatNode && !h.synced);
      if (heldOnChat) {
        ready.push(e);
        continue;
      }
      if (e.share?.file) {
        const otherHolders = e.share.file.holders.filter((h) => h !== chatNodeId);
        const onlineHolders = e.share.file.online
          ? otherHolders.filter((h) => h === me || nodes.find((n) => n.node_id === h)?.online !== false)
          : [];
        if (onlineHolders.length === 0) {
          const names = otherHolders.map((h) => (h === me ? device : nodeName(h, nodes)));
          failures.push(unreachable(e, otherHolders, names));
        } else {
          const label = onlineHolders.map((h) => (h === me ? device : nodeName(h, nodes))).join(', ');
          toFetch.push({ entry: e, fromIds: onlineHolders, label });
        }
      } else {
        const candidates: { id: string; name: string; stale?: Reach }[] = [];
        if (e.here && me && me !== chatNodeId) candidates.push({ id: me, name: device });
        for (const h of e.on) {
          if (h.id && (h.id !== chatNodeId || h.synced)) candidates.push({ id: h.id, name: h.name, stale: h.stale });
        }
        const onlineHolders = candidates.filter((c) => c.stale !== 'offline');
        if (onlineHolders.length === 0) {
          failures.push(unreachable(e, candidates.map((c) => c.id), candidates.map((c) => c.name)));
        } else {
          toFetch.push({
            entry: e,
            fromIds: onlineHolders.map((c) => c.id),
            label: onlineHolders.map((c) => c.name).join(', '),
          });
        }
      }
    }

    if (toFetch.length > 0) {
      setFetchCount(toFetch.length);
      setBusy(true);
      try {
        for (const item of toFetch) {
          try {
            if (item.entry.share?.file) {
              await api.shareFetchOn(chatNode, item.entry.share.unit.id, item.entry.share.file.file_id);
            } else if (chatNode === null) {
              // Pulled here node-side, with its progress in the row and the strip. 409: it
              // landed here meanwhile, which is all attaching needs.
              await useTransfersStore
                .getState()
                .fetchNow({ space: 'public', path: item.entry.path, from: item.fromIds, version: item.entry.version ?? undefined }, item.entry.size ?? 0)
                .catch((err: unknown) => {
                  if (!(err instanceof ApiError && err.status === 409)) throw err;
                });
            } else {
              // The chat's device pulls it from a holder itself; the browser relays nothing.
              await api.publicFetchOn(chatNode, item.entry.path, item.fromIds);
            }
            ready.push(item.entry);
          } catch (err) {
            const msg =
              (err instanceof ApiError && err.status === 502) || /offline|unreachable/i.test(errMsg(err))
                ? `${item.label} is offline`
                : errMsg(err);
            failures.push(`${baseName(item.entry.path)}: ${msg}`);
          }
        }
        if (chatNode === null) {
          if (space === 'public') void useFilesStore.getState().load('public');
          else void useSharesStore.getState().load();
        }
      } finally {
        setBusy(false);
        setFetchCount(0);
      }
    }

    const refs: AttachmentRef[] = ready.map((e) =>
      e.share?.file
        ? { space: 'private', path: e.path, unit: e.share.unit.id, file_id: e.share.file.file_id }
        : { space, path: e.path },
    );
    if (refs.length > 0) useAttachStore.getState().add(refs);
    setPicked({ ctx, paths: new Set() });
    if (failures.length > 0) {
      setReason(failures.join('; '));
    } else {
      setReason(null);
      if (sheet) (onNavigate ?? onClose)?.();
    }
  };

  const attachPicked = () => {
    const st = useFilesStore.getState();
    const sh = useSharesStore.getState();
    const ns = useNodesStore.getState().nodes;
    const selfId = ns.find((n) => n.is_self)?.node_id ?? null;
    const all = new Map(
      mergedSpaceEntries(space, device, st.entries[space], st.others[space], sh.units, sh.files, selfId, ns).map((e) => [
        e.path,
        e,
      ]),
    );
    void attach([...selected].map((p) => all.get(p)).filter((e): e is SharedEntry => !!e));
  };

  if (collapsed && !sheet) {
    return (
      <aside className="flex h-full shrink-0 flex-col border-l border-slate-200 bg-white p-2">
        <button
          aria-label="Expand files"
          onClick={() => setCollapsed(false)}
          className="rounded-md p-1.5 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
        >
          <PanelRightOpen size={16} />
        </button>
      </aside>
    );
  }

  const onDrop = (e: DragEvent) => {
    e.preventDefault();
    setOver(false);
    const files = Array.from(e.dataTransfer.files ?? []);
    if (files.length) void useFilesStore.getState().upload(space, '', files);
  };

  return (
    <aside
      className={
        sheet
          ? 'fixed inset-0 z-30 flex flex-col bg-white pb-[env(safe-area-inset-bottom)]'
          : 'flex h-full w-72 shrink-0 flex-col border-l border-slate-200 bg-white'
      }
    >
      <div className="flex h-14 shrink-0 items-center gap-1 border-b border-slate-200 px-3">
        <span className="flex-1 text-sm font-semibold text-slate-800">Files</span>
        <div className="flex gap-0.5">
          <button
            aria-label="New folder"
            title="New folder"
            onClick={() => setNewRoot(true)}
            className="rounded-md p-2 max-md:p-3 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
          >
            <FolderPlus size={16} />
          </button>
          <input
            ref={fileInput}
            type="file"
            multiple
            aria-label="Upload file"
            className="hidden"
            onChange={(e) => {
              const files = Array.from(e.target.files ?? []);
              if (files.length) void useFilesStore.getState().upload(space, '', files);
              e.target.value = '';
            }}
          />
          <button
            aria-label="Upload"
            title="Upload"
            onClick={() => fileInput.current?.click()}
            className="rounded-md p-2 max-md:p-3 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
          >
            <Upload size={16} />
          </button>
          <button
            aria-label={sheet ? 'Close files' : 'Collapse files'}
            onClick={() => (sheet ? onClose?.() : setCollapsed(true))}
            className="rounded-md p-2 max-md:p-3 text-slate-500 hover:bg-slate-100 hover:text-slate-800"
          >
            {sheet ? <X size={18} /> : <PanelRightClose size={16} />}
          </button>
        </div>
      </div>
      <div className="px-3 py-2.5">
        <div role="tablist" className="flex rounded-lg border border-slate-200 bg-slate-50 p-0.5">
          {TABS.map((t) => (
            <button
              key={t.space}
              role="tab"
              aria-selected={space === t.space}
              onClick={() => {
                setReason(null);
                setChoice({ forThread: threadSpace, space: t.space });
              }}
              className={`flex h-7 flex-1 items-center justify-center gap-1.5 rounded-md text-xs max-md:h-10 ${
                space === t.space ? 'bg-slate-200 text-slate-800' : 'text-slate-500 hover:text-slate-800'
              }`}
            >
              {t.space === 'private' && <Lock size={12} />}
              {t.label}
            </button>
          ))}
        </div>
      </div>
      <div
        data-testid="files-drop"
        onDragOver={(e) => {
          if (e.dataTransfer.types?.includes('Files')) {
            e.preventDefault();
            setOver(true);
          }
        }}
        onDragLeave={() => setOver(false)}
        onDrop={onDrop}
        className={`min-h-24 flex-1 overflow-y-auto px-2 ${over ? 'bg-indigo-50' : ''}`}
      >
        <FileTree
          space={space}
          threadSpace={threadSpace}
          device={device}
          selected={selected}
          onSelect={select}
          onDisabledPick={(why) => setReason(why)}
          onAttach={(e) => void attach([e])}
          chatNode={selectedId}
          autoSync={space === 'public' && publicSync !== null ? { on: publicSync, toggle: toggleSync } : undefined}
          newRoot={newRoot}
          onNewRootDone={() => setNewRoot(false)}
        />
      </div>
      {error && <div className="px-3 py-1 text-xs text-red-500">{error}</div>}
      {tried.length > 0 && <div className="truncate px-3 py-1 text-xs text-slate-500">Connecting to {names(tried)}</div>}
      {offline.length > 0 && (
        <div className="flex items-center gap-2 px-3 py-1 text-xs text-slate-500">
          <span className="min-w-0 flex-1 truncate">
            {names(offline)} {offline.length === 1 ? 'is' : 'are'} offline
          </span>
          <button onClick={reconnect} className="rounded px-1.5 py-0.5 text-slate-600 hover:bg-slate-100 max-md:h-11">
            Reconnect
          </button>
        </div>
      )}
      {reason && (
        <div role="status" className="truncate px-3 py-1 text-xs text-slate-500" title={reason}>
          {reason}
        </div>
      )}
      {selected.size > 0 && (
        <div className="flex items-center gap-2 border-t border-slate-200 bg-slate-50 px-3 py-2">
          <span className={`min-w-0 flex-1 ${busy ? 'text-xs leading-tight text-slate-600' : 'truncate text-sm text-slate-700'}`}>
            {busy ? (
              <span className="flex items-center gap-1.5">
                <Loader2 size={14} className="shrink-0 animate-spin" aria-hidden="true" />
                <span>
                  Getting {fetchCount} {fetchCount === 1 ? 'file' : 'files'} on {chatDeviceName}…
                </span>
              </span>
            ) : (
              `${selected.size} selected`
            )}
            {!busy && limit && <span className="block text-xs text-slate-400">{limit}</span>}
          </span>
          <button
            aria-label="Clear"
            title="Clear"
            disabled={busy}
            onClick={() => {
              setPicked({ ctx, paths: new Set() });
              setReason(null);
            }}
            className="flex h-9 w-9 shrink-0 items-center justify-center rounded-md text-slate-500 hover:bg-slate-100 hover:text-slate-800 disabled:opacity-40 max-md:h-11 max-md:w-11"
          >
            <X size={16} />
          </button>
          {canAttach && (
            <button
              disabled={busy || limit !== null}
              onClick={attachPicked}
              className="h-9 shrink-0 rounded-md bg-indigo-500 px-3 text-sm font-medium text-slate-50 hover:bg-indigo-600 disabled:opacity-40 max-md:h-11"
            >
              Attach to chat
            </button>
          )}
        </div>
      )}
      <TransferStrip />
      {!sheet && selected.size === 0 && (
        <div className="m-3 rounded-lg border border-dashed border-slate-300 p-3 text-center text-xs text-slate-400">
          Drop files here
        </div>
      )}
      {preview && <PreviewDialog />}
    </aside>
  );
}

/** The open file over the page, big enough to read; Escape or a click outside closes it. */
function PreviewDialog() {
  const preview = useFilesStore((s) => s.preview);
  useBack(preview !== null, () => useFilesStore.getState().closePreview());
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') useFilesStore.getState().closePreview();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, []);
  if (!preview) return null;
  const close = () => useFilesStore.getState().closePreview();
  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center p-4 max-md:p-0">
      <div data-testid="preview-backdrop" className="absolute inset-0 bg-slate-900/30" onClick={close} />
      <div
        role="dialog"
        aria-modal="true"
        aria-label={preview.path}
        className="relative flex max-h-[85vh] w-full max-w-3xl flex-col rounded-lg bg-white shadow-xl max-md:h-full max-md:max-h-none max-md:rounded-none"
      >
        <div className="flex items-center justify-between gap-2 border-b border-slate-200 px-3 py-1.5">
          <span className="truncate text-sm text-slate-600">{preview.path}</span>
          <button
            aria-label="Close preview"
            onClick={close}
            className="rounded-md p-1 text-slate-400 hover:bg-slate-100 hover:text-slate-700 max-md:p-3"
          >
            <X size={16} />
          </button>
        </div>
        {preview.imageUrl ? (
          <img src={preview.imageUrl} alt={preview.path} className="min-h-0 flex-1 object-contain p-3" />
        ) : (
          <pre className="min-h-0 flex-1 overflow-auto whitespace-pre-wrap p-3 font-mono text-sm text-slate-700">{preview.text}</pre>
        )}
      </div>
    </div>
  );
}
