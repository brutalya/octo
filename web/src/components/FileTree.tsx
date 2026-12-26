import { useCallback, useId, useRef, useState, type KeyboardEvent } from 'react';
import { Check, ChevronDown, ChevronRight, Cloud, CloudOff, File as FileIcon, Folder, HardDrive, Loader2, Lock, Minus, MoreHorizontal, RefreshCw, Users } from 'lucide-react';
import { useFilesStore } from '../stores/files';
import { useSharesStore } from '../stores/shares';
import { useNodesStore } from '../stores/nodes';
import { useTransfersStore } from '../stores/transfers';
import { GB, GetConfirm, TransferStatus } from './Transfers';
import { api } from '../api/client';
import { ShareDialog, type ShareTarget } from './ShareDialog';
import { RecentlyDeleted, Versions } from './PublicDialogs';
import { attachDisableReason, folderDisableReason, mergedSpaceEntries, nodeName, otherMembers } from '../lib/shareTree';
import type { ShareDetails, ShareUnit } from '../api/shares';
import { useClickOutside } from '../lib/useClickOutside';
import { buildTree, type TreeNode } from '../lib/tree';
import { missingUnder, type SharedEntry } from '../lib/shared';
import type { FileEntry, Space } from '../api/types';

export const DRAG_TYPE = 'application/x-octo-file';

const parentOf = (path: string) => (path.includes('/') ? path.slice(0, path.lastIndexOf('/')) : '');
const join = (dir: string, name: string) => (dir ? `${dir}/${name}` : name);
const EMPTY: never[] = [];

type Editing = { kind: 'rename'; path: string } | { kind: 'mkdir'; dir: string };
/** A question the open menu asks before a destructive action. */
type Confirm = { text: string; label: string; run: () => void };
/** `path` '' = the space itself (the root row). */
type Menu = { x: number; y: number; entry: SharedEntry };

function NameInput({ initial, onDone }: { initial: string; onDone: (name: string | null) => void }) {
  const [value, setValue] = useState(initial);
  const done = useRef(false);
  const finish = (name: string | null) => {
    if (done.current) return;
    done.current = true;
    onDone(name);
  };
  const onKeyDown = (e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === 'Enter') finish(value.trim() || null);
    else if (e.key === 'Escape') finish(null);
  };
  return (
    <input
      autoFocus
      value={value}
      onChange={(e) => setValue(e.target.value)}
      onKeyDown={onKeyDown}
      onBlur={() => finish(null)}
      className="min-w-0 flex-1 rounded border border-indigo-500 bg-transparent px-1 text-sm text-slate-800 outline-none"
    />
  );
}

/** A checkbox that also shows "some inside are picked" and supports disabled reasons. */
function Pick({
  label,
  state,
  disabledReason,
  onChange,
  onDisabledClick,
}: {
  label: string;
  state: 'all' | 'some' | 'none';
  disabledReason?: string | null;
  onChange: (on: boolean) => void;
  onDisabledClick?: (reason: string) => void;
}) {
  const disabled = !!disabledReason;
  return (
    <span className="relative flex h-4 w-4 shrink-0 items-center justify-center max-md:h-5 max-md:w-5">
      <input
        type="checkbox"
        aria-label={label}
        aria-disabled={disabled || undefined}
        title={disabledReason ?? undefined}
        checked={!disabled && state === 'all'}
        ref={(el) => {
          if (el) el.indeterminate = !disabled && state === 'some';
        }}
        onClick={(e) => {
          e.stopPropagation();
          if (disabledReason) {
            e.preventDefault();
            onDisabledClick?.(disabledReason);
          }
        }}
        onChange={(e) => {
          if (disabledReason) return;
          onChange(e.target.checked);
        }}
        className={`peer absolute inset-0 m-0 appearance-none rounded border focus-visible:outline focus-visible:outline-2 focus-visible:outline-indigo-500 ${
          disabled
            ? 'cursor-not-allowed border-slate-300/60 bg-slate-200/50'
            : 'cursor-pointer border-slate-300 checked:border-indigo-500 checked:bg-indigo-500 indeterminate:border-indigo-500'
        }`}
      />
      {!disabled && state === 'all' && <Check size={12} strokeWidth={3.5} aria-hidden="true" className="pointer-events-none relative text-slate-50" />}
      {!disabled && state === 'some' && <Minus size={12} strokeWidth={3.5} aria-hidden="true" className="pointer-events-none relative text-indigo-500" />}
    </span>
  );
}

const fmtSize = (n: number) =>
  n < 1024 ? `${n} B` : n < 1024 * 1024 ? `${(n / 1024).toFixed(0)} KB` : `${(n / 1024 / 1024).toFixed(1)} MB`;

type Held = SharedEntry['on'][number];

/**
 * One tree of the space across devices, seen from this device (`device`): files that are
 * only elsewhere are dimmed with the devices that have them.
 */
export function FileTree({
  space,
  threadSpace = space,
  device = 'this device',
  chatNode = null,
  selected,
  onSelect,
  onDisabledPick,
  onAttach,
  autoSync,
  newRoot = false,
  onNewRootDone,
}: {
  space: Space;
  /** Active thread's space (null when no thread is open). */
  threadSpace?: Space | null;
  /** Name of this device (where "here" is). */
  device?: string;
  /** The device the open chat runs on (null = this one): only files it can read are attachable. */
  chatNode?: string | null;
  /** Picked file paths; with `onSelect` the rows get checkboxes. */
  selected?: Set<string>;
  onSelect?: (paths: string[], on: boolean) => void;
  /** Called when the user clicks a disabled checkbox to show the reason. */
  onDisabledPick?: (reason: string) => void;
  /** Offered in a file's menu when a chat can take it. */
  onAttach?: (e: SharedEntry) => void;
  /** This device's Public auto-sync. */
  autoSync?: { on: boolean; toggle: () => void };
  newRoot?: boolean;
  onNewRootDone?: () => void;
}) {
  const entries = useFilesStore((s) => s.entries[space]);
  const others = useFilesStore((s) => s.others?.[space] ?? EMPTY);
  const otherApps = useFilesStore((s) => s.otherApps[space]);
  const [expanded, setExpanded] = useState<Set<string>>(new Set(['']));
  const [menu, setMenuRaw] = useState<Menu | null>(null);
  /** The entry whose new folder the open menu asks for. */
  const [moving, setMoving] = useState<SharedEntry | null>(null);
  const [confirm, setConfirm] = useState<Confirm | null>(null);
  /** Files a Get asks about first (several, large, or more than fits here). */
  const [getting, setGetting] = useState<SharedEntry[] | null>(null);
  const [versions, setVersions] = useState<ShareDetails | null>(null);
  const [dialog, setDialog] = useState<ShareTarget | null>(null);
  /** Public: the deleted files, or the versions of a file. */
  const [past, setPast] = useState<{ versions: string | null } | null>(null);
  const setMenu = (m: Menu | null) => {
    setMenuRaw(m);
    setMoving(null);
    setConfirm(null);
    setGetting(null);
    setVersions(null);
    setNotice(null);
  };
  const [editing, setEditing] = useState<Editing | null>(null);
  /** Where the folder upload goes: a Private/Public folder, or a folder inside a shared unit. */
  const [uploadDir, setUploadDir] = useState<{ dir: string; unit?: string }>({ dir: '' });
  /** Why the last action did nothing (a holder does not answer). */
  const [notice, setNotice] = useState<string | null>(null);
  const inputId = useId();

  const menuRef = useRef<HTMLDivElement>(null);
  const closeMenu = useCallback(() => {
    setMenuRaw(null);
    setMoving(null);
    setConfirm(null);
    setGetting(null);
    setVersions(null);
  }, []);
  useClickOutside(menuRef, menu !== null, closeMenu);

  const transfers = useTransfersStore((s) => s.list);
  const free = useTransfersStore((s) => s.free[space]);
  /** The pull of a file to or from this row that is waiting, running, or failed. */
  const transferOf = (e: SharedEntry) => {
    if (e.kind !== 'file') return undefined;
    const mine = transfers.filter(
      (t) =>
        (t.state === 'queued' || t.state === 'running' || t.state === 'failed') &&
        ((t.to_space === space && t.to_path === e.path) || (t.space === space && t.path === e.path)),
    );
    // A pull on its way (a retry) stands before an earlier failure.
    return mine.find((t) => t.state !== 'failed') ?? mine[0];
  };
  /** Deletes on every device; a failed transfer to or from it goes with it. */
  const deleteEverywhere = async (e: SharedEntry) => {
    // A holder that was away still has it: keep the failed transfer and its Retry.
    if (await useFilesStore.getState().removeEverywhere(space, e)) await useTransfersStore.getState().forget(space, e.path);
  };
  const units = useSharesStore((s) => s.units);
  const unitFiles = useSharesStore((s) => s.files);
  const nodes = useNodesStore((s) => s.nodes);
  const trying = useNodesStore((s) => s.trying);
  const me = nodes.find((n) => n.is_self)?.node_id ?? null;
  const chatDeviceName = chatNode ? nodeName(chatNode, nodes) : device;
  // Private: the shared folders and files sit in place in the same tree.
  const merged = mergedSpaceEntries(space, device, entries, others, units, unitFiles, me, nodes);
  const sharedWith = (u: ShareUnit) => {
    const names = otherMembers(u, me, nodes).map((m) => m.name);
    return names.length ? `Shared with ${names.join(', ')}` : 'Shared with no other device';
  };
  const byPath = new Map(merged.map((e) => [e.path, e]));
  const label = space === 'private' ? 'Private' : 'Public';
  const root: SharedEntry = { path: '', kind: 'dir', size: 0, modified: 0, here: true, on: [] };

  const toggle = (path: string) =>
    setExpanded((prev) => {
      const next = new Set(prev);
      if (!next.delete(path)) next.add(path);
      return next;
    });

  const fileEntriesUnder = (dir: string) =>
    merged.filter((e) => e.kind === 'file' && (dir === '' || e.path.startsWith(dir + '/')));
  const filesUnder = (dir: string) => fileEntriesUnder(dir).map((e) => e.path);
  const attachableUnder = (dir: string) =>
    fileEntriesUnder(dir)
      .filter((e) => attachDisableReason(e, space, threadSpace, chatNode, chatDeviceName) === null)
      .map((e) => e.path);
  /** The unit an entry belongs to and its path inside it ('' = the shared folder itself). */
  const inUnit = (e: SharedEntry | undefined) => (e?.share ? { unit: e.share.unit, rel: e.share.file?.path ?? '' } : null);
  const pickState = (paths: string[]): 'all' | 'some' | 'none' => {
    const n = paths.filter((p) => selected?.has(p)).length;
    return n === 0 ? 'none' : n === paths.length ? 'all' : 'some';
  };

  const finish = async (name: string | null) => {
    const e = editing;
    setEditing(null);
    if (!name || !e) return;
    const st = useFilesStore.getState();
    const sh = useSharesStore.getState();
    if (e.kind === 'rename') {
      const next = join(parentOf(e.path), name);
      const entry = byPath.get(e.path);
      const u = inUnit(entry);
      if (next === e.path || !entry) return;
      if (u && entry.share?.file) await sh.renameFile(u.unit.id, entry.share.file.file_id, join(parentOf(u.rel), name));
      else if (u) await sh.renameUnit(u.unit, name);
      else await st.renameEverywhere(space, entry, next);
    } else {
      const u = inUnit(byPath.get(e.dir));
      if (u) await sh.mkdir(u.unit.id, join(u.rel, name));
      else await st.mkdir(space, join(e.dir, name));
    }
  };

  const openMenu = (el: HTMLElement, entry: SharedEntry) => {
    const r = el.getBoundingClientRect();
    setMenu({ x: r.left, y: r.bottom, entry });
  };

  /** Only holders that have not answered this session: their entries are last known, not confirmed. */
  const cachedOnly = (e: SharedEntry) => !e.here && e.on.every((h) => h.stale);
  /** Holders that do not answer and must be told of a change; the others learn it by themselves. */
  const silent = (e: SharedEntry) => e.on.filter((h) => h.stale && !h.synced);
  /** A copy can be fetched from a device that answered. */
  const fetchable = (e: SharedEntry) => e.on.some((h) => !h.stale);
  /** Does not answer and is not being tried either. */
  const isOffline = (h: Held) => h.stale === 'offline' && !(h.id && trying.includes(h.id));
  /** Devices that stand in the way: a message naming them, or null when nothing does. */
  const blocker = (hs: Held[]): string | null => {
    if (hs.length === 0) return null;
    const off = hs.filter(isOffline).map((h) => h.name);
    return off.length > 0 ? `${off.join(', ')} ${off.length === 1 ? 'is' : 'are'} offline` : `Connecting to ${hs.map((h) => h.name).join(', ')}`;
  };
  /** Runs `f` unless a device in `hs` is in the way; then says which. */
  const unless = (hs: Held[], f: () => void) => () => {
    const why = blocker(hs);
    if (!why) return f();
    closeMenu();
    setNotice(why);
  };
  /** The open chat holds this file on its device (for drag-and-drop). */
  const onChat = (e: SharedEntry) => (chatNode === null ? e.here : e.on.some((h) => h.id === chatNode));

  const elsewhere = (e: SharedEntry) => {
    if (e.here) return null;
    // Only an earlier version of it is left somewhere.
    if (e.on.length === 0) return e.kind === 'file' ? <span className="shrink-0 text-xs text-slate-400">on no device</span> : null;
    const names = e.on.map((h) => h.name).join(', ');
    const offline = cachedOnly(e) && e.on.every(isOffline);
    return (
      <span className="flex shrink-0 items-center gap-1 text-xs text-slate-400" title={`Only on ${names}`}>
        {!cachedOnly(e) ? (
          <Cloud size={13} role="img" aria-label="Only on other devices" />
        ) : offline ? (
          <CloudOff size={13} role="img" aria-label="Offline" />
        ) : (
          <Loader2 size={13} role="img" aria-label="Connecting" className="animate-spin" />
        )}
        <span className="max-w-24 truncate">{names}</span>
      </span>
    );
  };

  const actions = (entry: SharedEntry, name: string) => (
    <button
      aria-label={entry.path === '' ? `${name} actions` : 'Actions'}
      onClick={(e) => {
        e.stopPropagation();
        openMenu(e.currentTarget, entry);
      }}
      className={`ml-auto h-6 w-6 shrink-0 items-center justify-center rounded text-slate-400 hover:text-slate-700 max-md:flex max-md:h-10 max-md:w-10 ${
        entry.path === '' ? 'flex' : 'hidden group-hover:flex'
      }`}
    >
      <MoreHorizontal size={16} />
    </button>
  );

  const row = (n: TreeNode, depth: number) => {
    const entry = byPath.get(n.entry.path) ?? { ...n.entry, here: true, on: [] };
    const isDir = entry.kind === 'dir';
    const open = expanded.has(entry.path);
    const renaming = editing?.kind === 'rename' && editing.path === entry.path;
    const dirFiles = isDir ? fileEntriesUnder(entry.path) : [];
    const showPick = !!onSelect && (!isDir || dirFiles.length > 0);
    const inside = isDir ? attachableUnder(entry.path) : [entry.path];
    const disabledReason = isDir
      ? dirFiles.length > 0
        ? folderDisableReason(entry.path, dirFiles, space, threadSpace, chatNode, chatDeviceName)
        : null
      : attachDisableReason(entry, space, threadSpace, chatNode, chatDeviceName);
    const shareFile = entry.share?.file;
    const outdated = shareFile?.outdated;
    // The shared folder itself, or a shared single file: marked, members on hover.
    const unitRow = entry.share && (!shareFile || entry.share.unit.kind === 'file') ? entry.share.unit : null;
    const transfer = transferOf(entry);
    return (
      <li key={entry.path}>
        {/* The name is the button; the checkbox and actions sit beside it, never inside. */}
        <div
          draggable={!isDir && disabledReason === null && onChat(entry)}
          onDragStart={(e) =>
            e.dataTransfer.setData(
              DRAG_TYPE,
              JSON.stringify(
                entry.share && shareFile
                  ? { space, path: entry.path, unit: entry.share.unit.id, file_id: shareFile.file_id }
                  : { space, path: entry.path },
              ),
            )
          }
          onContextMenu={(e) => {
            e.preventDefault();
            setMenu({ x: e.clientX, y: e.clientY, entry });
          }}
          style={{ paddingLeft: depth * 14 + 4 }}
          className={`group relative flex items-center gap-1.5 rounded py-0.5 pr-1 text-sm hover:bg-slate-100 max-md:min-h-11 ${
            entry.here ? 'text-slate-600' : 'text-slate-400'
          } ${cachedOnly(entry) ? 'opacity-60' : ''} ${!isDir && selected?.has(entry.path) ? 'bg-indigo-50' : ''}`}
        >
          {showPick && (
            <Pick
              label={`Select ${n.name}`}
              state={pickState(inside)}
              disabledReason={disabledReason}
              onChange={(on) => onSelect(inside, on)}
              onDisabledClick={onDisabledPick}
            />
          )}
          {onSelect && !showPick && <span className="w-4 shrink-0 max-md:w-5" />}
          {renaming ? (
            <span className="flex min-w-0 flex-1 items-center gap-1.5">
              {isDir ? <ChevronRight size={14} className="shrink-0" /> : <span className="w-3.5 shrink-0" />}
              {isDir ? <Folder size={14} className="shrink-0" /> : <FileIcon size={14} className="shrink-0" />}
              <NameInput initial={n.name} onDone={(v) => void finish(v)} />
            </span>
          ) : (
            <button
              aria-expanded={isDir ? open : undefined}
              onClick={(e) => {
                setNotice(null);
                if (isDir) toggle(entry.path);
                else if (outdated) openMenu(e.currentTarget, entry); // the choice comes first
                else if (entry.here && shareFile && entry.share) void useSharesStore.getState().open(entry.share.unit.id, shareFile, entry.path);
                else if (entry.here) void useFilesStore.getState().open(space, entry.path);
                else if (entry.on.length > 0 && !fetchable(entry)) setNotice(blocker(entry.on)); // only offline devices have it
                else openMenu(e.currentTarget, entry); // not here: what can be done with it
              }}
              className="flex min-w-0 flex-1 items-center gap-1.5 self-stretch text-left"
            >
              {isDir ? (open ? <ChevronDown size={14} className="shrink-0" /> : <ChevronRight size={14} className="shrink-0" />) : <span className="w-3.5 shrink-0" />}
              {isDir ? <Folder size={14} className="shrink-0" /> : <FileIcon size={14} className="shrink-0" />}
              <span className="min-w-0 flex-1 truncate">{n.name}</span>
              {unitRow && (
                <span className="flex shrink-0 items-center gap-1 text-violet-400" title={sharedWith(unitRow)}>
                  {unitRow.autosync && <RefreshCw size={12} role="img" aria-label="Auto-sync on" />}
                  <Users size={13} role="img" aria-label="Shared" />
                </span>
              )}
              {outdated ? (
                // The row stays short so the name shows; the new name is on hover and in the menu.
                <span
                  className="min-w-0 max-w-[55%] shrink truncate text-xs text-amber-600"
                  title={outdated.renamed ? `Renamed on ${nodeName(outdated.by, nodes)} to ${outdated.path.slice(outdated.path.lastIndexOf('/') + 1)}` : undefined}
                >
                  {outdated.renamed ? `renamed on ${nodeName(outdated.by, nodes)}` : `newer on ${nodeName(outdated.by, nodes)}`}
                </span>
              ) : transfer ? null : (
                elsewhere(entry)
              )}
            </button>
          )}
          {transfer && <TransferStatus t={transfer} onRetry={() => void useTransfersStore.getState().retry(transfer.id)} />}
          {actions(entry, n.name)}
        </div>
        {isDir && open && (
          <ul>
            {editing?.kind === 'mkdir' && editing.dir === entry.path && (
              <li style={{ paddingLeft: (depth + 1) * 14 + 22 }} className="flex py-0.5">
                <NameInput initial="" onDone={(v) => void finish(v)} />
              </li>
            )}
            {n.children.map((c) => row(c, depth + 1))}
          </ul>
        )}
      </li>
    );
  };

  const menuRow = 'flex w-full items-center gap-2 px-3 py-1.5 max-md:py-3 text-left text-sm hover:bg-slate-100';
  const item = `${menuRow} text-slate-700`;
  // never both colours: the order in the stylesheet decides, not the one here
  const danger = `${menuRow} text-red-500`;
  const act = (f: () => void) => () => {
    f();
    setMenu(null);
  };
  const moveBody = (e: SharedEntry) => {
    const name = e.path.slice(e.path.lastIndexOf('/') + 1);
    const from = parentOf(e.path);
    const places = [
      '',
      ...merged
        .filter((d) => d.kind === 'dir' && !d.share)
        .map((d) => d.path)
        .sort((a, b) => a.localeCompare(b)),
    ].filter((d) => d !== from && d !== e.path && !d.startsWith(e.path + '/'));
    return (
      <>
        <div className="truncate border-b border-slate-200 px-3 pb-1.5 pt-1 text-xs text-slate-400">Move {name} to</div>
        <div className="max-h-64 overflow-y-auto">
          {places.map((d) => (
            <button
              key={d || '/'}
              role="menuitem"
              className={item}
              onClick={act(() => void useFilesStore.getState().renameEverywhere(space, e, join(d, name)))}
            >
              <Folder size={14} className="shrink-0 text-slate-400" />
              <span className="truncate">{d || label}</span>
            </button>
          ))}
          {places.length === 0 && <p className="px-3 py-2 text-sm text-slate-400">No other folders</p>}
        </div>
      </>
    );
  };

  /** Gets `items` here, asking first when they are several, large, or more than fits. */
  const askGet = (items: SharedEntry[]) => () => {
    const files = items.filter((e) => !e.here && e.kind === 'file' && fetchable(e));
    const bytes = files.reduce((n, e) => n + e.size, 0);
    if (files.length > 1 || bytes > GB || (free !== null && bytes > free)) {
      setGetting(files);
      return;
    }
    void useFilesStore.getState().getHere(space, items);
    setMenu(null);
  };

  /** Public: asks before a delete that reaches every device. */
  const askDelete = (e: SharedEntry, name: string) => async () => {
    // What only devices with an older Octo have is not kept.
    const kept = e.here || e.on.some((h) => h.synced);
    const days = kept ? await api.publicPeriod().catch(() => null) : 0;
    const after = days === 0 ? 'It cannot be restored.' : days === null ? '' : `You can restore it for ${days} days.`;
    setConfirm({
      text: `Deletes ${name} on every device. ${after}`.trim(),
      label: 'Delete everywhere',
      run: () => void deleteEverywhere(e),
    });
  };
  const removeHere = async (e: SharedEntry, name: string) => {
    const kept = await useFilesStore.getState().removeHere(e);
    if (!kept) return;
    if (e.kind === 'file') setNotice(`${name} stays: no other device that is on has it`);
    else setNotice(`${kept} ${kept === 1 ? 'file stays: no other device that is on has it' : 'files stay: no other device that is on has them'}`);
  };
  /** The end of the menu of a Public file or folder. */
  const publicEnd = (e: SharedEntry, name: string, hereToo: boolean) => (
    <>
      {hereToo && (
        <button role="menuitem" className={item} onClick={act(() => void removeHere(e, name))}>
          Remove from {device}
        </button>
      )}
      <button role="menuitem" className={danger} onClick={unless(silent(e), () => void askDelete(e, name)())}>
        Delete everywhere...
      </button>
    </>
  );

  const confirmBody = (c: Confirm) => (
    <>
      <p className="px-3 pb-1.5 pt-1 text-sm text-slate-600">{c.text}</p>
      <button role="menuitem" className={`${danger} font-medium`} onClick={act(c.run)}>
        {c.label}
      </button>
      <button role="menuitem" className={item} onClick={() => setConfirm(null)}>
        Cancel
      </button>
    </>
  );

  /** A device name, marked when it is offline. */
  const holderName = (h: Held) => (isOffline(h) ? `${h.name} (offline)` : h.name);

  /** The menu of a shared folder or file, or of an entry inside a shared folder. */
  const sharedBody = (e: SharedEntry, share: NonNullable<SharedEntry['share']>) => {
    const { unit, file } = share;
    const sh = useSharesStore.getState();
    const rel = file?.path ?? '';
    const name = e.path.slice(e.path.lastIndexOf('/') + 1);
    const isDir = e.kind === 'dir';
    const isUnit = !file || unit.kind === 'file';
    const what = isDir ? 'folder' : 'file';
    if (versions) {
      return (
        <>
          <div className="truncate border-b border-slate-200 px-3 pb-1.5 pt-1 text-xs text-slate-400">Versions of {name}</div>
          <ul aria-label="Versions" className="max-h-64 overflow-y-auto py-1">
            {[...versions.versions]
              .sort((a, b) => b.ver.ts - a.ver.ts)
              .map((v) => {
                const isHere = versions.here?.ts === v.ver.ts && versions.here.by === v.ver.by;
                const on = v.holders.map((h) => (h === me ? device : nodeName(h, nodes)));
                const vName = v.path.slice(v.path.lastIndexOf('/') + 1);
                return (
                  <li key={`${v.ver.ts}-${v.ver.by}`} className="flex flex-col px-3 py-1 text-xs text-slate-500">
                    <span className="text-sm text-slate-700">
                      {new Date(v.ver.ts).toLocaleString()}
                      {isHere && <span className="text-xs text-slate-400"> · here</span>}
                    </span>
                    {vName !== name && <span className="truncate text-slate-600">{vName}</span>}
                    <span>
                      {fmtSize(v.size)} · by {v.ver.by === me ? device : nodeName(v.ver.by, nodes)}
                      {on.length > 0 && ` · on ${on.join(', ')}`}
                    </span>
                  </li>
                );
              })}
          </ul>
        </>
      );
    }
    const missing = isDir ? missingUnder(merged, e.path) : [];
    const where = e.here
      ? e.on.length
        ? `on ${device} and ${e.on.map(holderName).join(', ')}`
        : `on ${device}`
      : `on ${e.on.map(holderName).join(', ')} · not on ${device}`;
    const out = file?.outdated;
    const by = out ? nodeName(out.by, nodes) : '';
    return (
      <>
        <div className="border-b border-slate-200 px-3 pb-1.5 pt-1 text-xs text-slate-400">
          <div className="truncate text-sm font-medium text-slate-700">{name}</div>
          <div className="truncate">
            {isDir ? `${filesUnder(e.path).length} files${missing.length > 0 ? ` · ${missing.length} not on ${device}` : ''}` : `${fmtSize(e.size)} · ${where}`}
          </div>
          {isUnit && <div className="truncate">{sharedWith(unit)}</div>}
        </div>
        {out && file && !out.renamed && (
          <>
            <div className="px-3 pt-1 text-xs text-amber-600">Newer on {by}</div>
            <button role="menuitem" className={item} onClick={act(() => void sh.update(unit.id, file))}>
              Update
            </button>
            <button role="menuitem" className={item} onClick={act(() => void sh.keep(unit.id, file))}>
              Keep mine
            </button>
            <button role="menuitem" className={item} onClick={act(() => void sh.saveCopy(unit.id, file))}>
              Save as copy
            </button>
          </>
        )}
        {out && file && out.renamed && (
          <>
            <div className="truncate px-3 pt-1 text-xs text-amber-600">
              Renamed on {by} to {out.path.slice(out.path.lastIndexOf('/') + 1)}
            </div>
            <button role="menuitem" className={item} onClick={act(() => void sh.update(unit.id, file))}>
              Apply
            </button>
            <button role="menuitem" className={item} onClick={act(() => void sh.keep(unit.id, file))}>
              Keep
            </button>
          </>
        )}
        {out && <div className="my-1 border-t border-slate-200" />}
        {!isDir && !e.here && file && (
          <button role="menuitem" className={item} onClick={unless(fetchable(e) ? [] : e.on, act(() => void sh.get(unit.id, file.file_id)))}>
            Get on {device}
          </button>
        )}
        {!isDir && e.here && file && otherApps && (
          <button role="menuitem" className={item} onClick={act(() => void useFilesStore.getState().openInApp(space, e.path, { id: unit.id, fid: file.file_id }))}>
            Open with
          </button>
        )}
        {!isDir && onAttach && attachDisableReason(e, space, threadSpace, chatNode, chatDeviceName) === null && (
          <button role="menuitem" className={item} onClick={act(() => onAttach(e))}>
            Attach to chat
          </button>
        )}
        {isDir && (
          <>
            <button
              role="menuitem"
              className={item}
              onClick={act(() => {
                setExpanded((p) => new Set(p).add(e.path));
                setEditing({ kind: 'mkdir', dir: e.path });
              })}
            >
              New folder
            </button>
            <button
              role="menuitem"
              className={item}
              onClick={act(() => {
                setUploadDir({ dir: rel, unit: unit.id });
                document.getElementById(inputId)?.click();
              })}
            >
              Upload here
            </button>
            {missing.length > 0 && (
              <button
                role="menuitem"
                className={item}
                onClick={unless(missing.some(fetchable) ? [] : missing.flatMap((m) => m.on), act(() => void sh.getDir(unit.id, rel)))}
              >
                Get all on {device}
              </button>
            )}
          </>
        )}
        {!isDir && file && (
          <button
            role="menuitem"
            className={item}
            onClick={() => {
              setNotice(null);
              api.shareDetails(unit.id, file.file_id).then(setVersions, () => {
                closeMenu();
                setNotice('Versions are not available');
              });
            }}
          >
            Versions
          </button>
        )}
        {isUnit && (
          <>
            <button
              role="menuitemcheckbox"
              aria-checked={unit.autosync}
              className={item}
              onClick={act(() => void sh.setAutosync(unit.id, !unit.autosync))}
            >
              <span className="flex-1">Auto-sync</span>
              <span className={`relative h-5 w-9 shrink-0 rounded-full ${unit.autosync ? 'bg-indigo-500' : 'bg-slate-200'}`}>
                <span className={`absolute top-0.5 h-4 w-4 rounded-full transition-[left] ${unit.autosync ? 'left-[18px] bg-slate-50' : 'left-0.5 bg-slate-400'}`} />
              </span>
            </button>
            <button role="menuitem" className={item} onClick={act(() => setDialog({ kind: 'unit', id: unit.id }))}>
              Share
            </button>
          </>
        )}
        {(e.here || !file) && (
          <button role="menuitem" className={item} onClick={act(() => setEditing({ kind: 'rename', path: e.path }))}>
            Rename
          </button>
        )}
        {file && e.here && (
          <button
            role="menuitem"
            className={danger}
            onClick={() =>
              setConfirm({
                text: e.on.length ? 'Removes the copy on this device' : `No other device has this ${what}`,
                label: 'Delete',
                run: () => void sh.remove(unit.id, file.file_id),
              })
            }
          >
            Delete
          </button>
        )}
        {isUnit && (
          <button
            role="menuitem"
            className={danger}
            onClick={() => setConfirm({ text: 'Files not on this device will no longer be listed', label: 'Leave', run: () => void sh.leave(unit.id) })}
          >
            Leave
          </button>
        )}
      </>
    );
  };

  const menuBody = (m: Menu) => {
    const e = m.entry;
    const isRoot = e.path === '';
    const name = isRoot ? label : e.path.slice(e.path.lastIndexOf('/') + 1);
    const st = useFilesStore.getState();
    if (moving) return moveBody(moving);
    if (confirm) return confirmBody(confirm);
    if (getting) {
      return (
        <GetConfirm
          count={getting.length}
          bytes={getting.reduce((n, x) => n + x.size, 0)}
          device={device}
          free={free}
          onCancel={() => setMenu(null)}
          onGet={act(() => void st.getHere(space, getting))}
        />
      );
    }
    if (e.share) return sharedBody(e, e.share);
    // Sharing in place (never a folder that already holds a shared one: no nested shares).
    const shareItem = space === 'private' && !isRoot && !merged.some((x) => x.share && x.path.startsWith(e.path + '/')) && (
      <button role="menuitem" className={item} onClick={act(() => setDialog({ kind: 'path', path: e.path, dir: e.kind === 'dir' }))}>
        Share
      </button>
    );
    const moveItem = (
      <button role="menuitem" className={item} onClick={unless(silent(e), () => setMoving(e))}>
        Move to folder
      </button>
    );
    if (e.kind === 'dir') {
      const missing = missingUnder(merged, e.path);
      return (
        <>
          <div className="border-b border-slate-200 px-3 pb-1.5 pt-1 text-xs text-slate-400">
            <div className="truncate text-sm font-medium text-slate-700">{name}</div>
            {filesUnder(e.path).length} files{missing.length > 0 && ` · ${missing.length} not on ${device}`}
          </div>
          <button
            role="menuitem"
            className={item}
            onClick={act(() => {
              setExpanded((p) => new Set(p).add(e.path));
              setEditing({ kind: 'mkdir', dir: e.path });
            })}
          >
            New folder
          </button>
          <button
            role="menuitem"
            className={item}
            onClick={act(() => {
              // The chooser must open synchronously inside the tap; closing the menu first would be too late.
              setUploadDir({ dir: e.path });
              document.getElementById(inputId)?.click();
            })}
          >
            Upload here
          </button>
          {missing.length > 0 && (
            <button
              role="menuitem"
              className={item}
              onClick={unless(missing.some(fetchable) ? [] : missing.flatMap((m) => m.on), askGet(missing))}
            >
              Get all on {device}
            </button>
          )}
          {isRoot && autoSync && (
            <button
              role="menuitemcheckbox"
              aria-checked={autoSync.on}
              className={item}
              onClick={act(autoSync.toggle)}
            >
              <span className="flex-1">Auto-sync {label}</span>
              <span className={`relative h-5 w-9 shrink-0 rounded-full ${autoSync.on ? 'bg-indigo-500' : 'bg-slate-200'}`}>
                <span className={`absolute top-0.5 h-4 w-4 rounded-full transition-[left] ${autoSync.on ? 'left-[18px] bg-slate-50' : 'left-0.5 bg-slate-400'}`} />
              </span>
            </button>
          )}
          {isRoot && space === 'public' && (
            <button role="menuitem" className={item} onClick={act(() => setPast({ versions: null }))}>
              Recently deleted
            </button>
          )}
          {shareItem}
          {!isRoot && (
            <>
              <button role="menuitem" className={item} onClick={unless(silent(e), act(() => setEditing({ kind: 'rename', path: e.path })))}>
                Rename
              </button>
              {moveItem}
              {space === 'public' ? (
                publicEnd(e, name, fileEntriesUnder(e.path).some((f) => f.here))
              ) : (
                <button role="menuitem" className={danger} onClick={act(() => void deleteEverywhere(e))}>
                  Delete
                </button>
              )}
            </>
          )}
        </>
      );
    }
    const names = e.on.map((h) => h.name).join(', ');
    const where = e.here ? (names ? `on ${device} and ${names}` : `on ${device}`) : names ? `on ${names} · not on ${device}` : 'on no device';
    return (
      <>
        <div className="border-b border-slate-200 px-3 pb-1.5 pt-1 text-xs text-slate-400">
          <div className="truncate text-sm font-medium text-slate-700">{name}</div>
          {fmtSize(e.size)} · {where}
        </div>
        {!e.here && e.on.length > 0 && (
          <button role="menuitem" className={item} onClick={unless(fetchable(e) ? [] : e.on, askGet([e]))}>
            Get on {device}
          </button>
        )}
        {e.here && otherApps && (
          <button role="menuitem" className={item} onClick={act(() => void useFilesStore.getState().openInApp(space, e.path))}>
            Open with
          </button>
        )}
        {onAttach && attachDisableReason(e, space, threadSpace, chatNode, chatDeviceName) === null && (
          <button role="menuitem" className={item} onClick={act(() => onAttach(e))}>
            Attach to chat
          </button>
        )}
        <button role="menuitem" className={item} onClick={unless(silent(e), act(() => setEditing({ kind: 'rename', path: e.path })))}>
          Rename
        </button>
        {moveItem}
        {shareItem}
        {space === 'public' && (e.here || e.on.length > 0) && (
          <button role="menuitem" className={item} onClick={unless(silent(e), act(() => void st.moveToPrivate(e)))}>
            Move to Private
          </button>
        )}
        {space === 'public' && e.version && (
          <button role="menuitem" className={item} onClick={act(() => setPast({ versions: e.path }))}>
            Previous versions
          </button>
        )}
        {space === 'public' ? (
          publicEnd(e, name, e.here)
        ) : (
          <button role="menuitem" className={danger} onClick={act(() => void deleteEverywhere(e))}>
            Delete
          </button>
        )}
      </>
    );
  };

  const rootFiles = fileEntriesUnder('');
  const all = attachableUnder('');
  const rootDisabled =
    rootFiles.length > 0 ? folderDisableReason('', rootFiles, space, threadSpace, chatNode, chatDeviceName) : null;
  const rootOpen = expanded.has('');
  return (
    <>
      <input
        id={inputId}
        type="file"
        multiple
        aria-label="Upload to folder"
        className="hidden"
        onChange={(e) => {
          const files = Array.from(e.target.files ?? []);
          e.target.value = '';
          if (!files.length) return;
          if (uploadDir.unit) void useSharesStore.getState().upload(uploadDir.unit, uploadDir.dir, files);
          else void useFilesStore.getState().upload(space, uploadDir.dir, files);
        }}
      />
      <div
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu({ x: e.clientX, y: e.clientY, entry: root });
        }}
        className="flex items-center gap-1.5 rounded border-b border-slate-200 py-1 pl-1 pr-1 text-sm max-md:min-h-11"
      >
        {onSelect && rootFiles.length > 0 && (
          <Pick
            label={`Select all in ${label}`}
            state={pickState(all)}
            disabledReason={rootDisabled}
            onChange={(on) => onSelect(all, on)}
            onDisabledClick={onDisabledPick}
          />
        )}
        <button aria-expanded={rootOpen} onClick={() => toggle('')} className="flex min-w-0 flex-1 items-center gap-1.5 self-stretch text-left">
          {rootOpen ? <ChevronDown size={14} className="shrink-0 text-slate-400" /> : <ChevronRight size={14} className="shrink-0 text-slate-400" />}
          {space === 'private' ? <Lock size={14} className="shrink-0 text-violet-400" /> : <HardDrive size={14} className="shrink-0 text-slate-500" />}
          <span className="font-semibold text-slate-800">{label}</span>
          {autoSync && <span className="min-w-0 flex-1 truncate text-xs text-slate-400">{autoSync.on ? 'Auto-sync on' : 'Auto-sync off'}</span>}
        </button>
        {actions(root, label)}
      </div>
      {notice && (
        <p role="status" className="px-1 py-1 text-xs text-slate-500">
          {notice}
        </p>
      )}
      {rootOpen && (
        <ul>
          {newRoot && (
            <li className="flex px-1 py-0.5">
              <NameInput
                initial=""
                onDone={(v) => {
                  onNewRootDone?.();
                  if (v) void useFilesStore.getState().mkdir(space, v);
                }}
              />
            </li>
          )}
          {editing?.kind === 'mkdir' && editing.dir === '' && (
            <li className="flex py-0.5 pl-6">
              <NameInput initial="" onDone={(v) => void finish(v)} />
            </li>
          )}
          {buildTree(merged as FileEntry[]).map((n) => row(n, 0))}
        </ul>
      )}
      {dialog && <ShareDialog target={dialog} onClose={() => setDialog(null)} />}
      {past && (past.versions === null ? <RecentlyDeleted onClose={() => setPast(null)} /> : <Versions path={past.versions} onClose={() => setPast(null)} />)}
      {menu && (
        <div
          ref={menuRef}
          role="menu"
          style={{ position: 'fixed', left: Math.max(8, Math.min(menu.x, window.innerWidth - 232)), top: Math.max(8, Math.min(menu.y, window.innerHeight - 300)) }}
          className="z-20 w-56 rounded-lg border border-slate-200 bg-white py-1 shadow-lg"
        >
          {menuBody(menu)}
        </div>
      )}
    </>
  );
}
