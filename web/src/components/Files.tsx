import { useCallback, useEffect, useRef, useState } from 'react';
import { api } from '../api/client';
import { errMsg } from '../lib/format';
import { useFilesStore } from '../stores/files';
import type { FilesRootCheck, FilesView } from '../api/types';
import { useBack } from '../lib/back';
import { KeepPeriod } from './KeepPeriod';

const card = 'flex flex-col gap-2 rounded-xl border border-slate-200 bg-white p-4';
const btn =
  'h-10 shrink-0 rounded-lg border border-slate-300 px-3.5 text-sm text-slate-700 hover:bg-slate-100 disabled:opacity-40';
const primary =
  'h-10 shrink-0 rounded-lg bg-indigo-500 px-3.5 text-sm font-semibold text-slate-50 hover:bg-indigo-400 disabled:opacity-40';
const POLL_MS = 1000;

/** The Files panel shows the Public folder: reload it once the folder changed. */
const reloadPublic = () => void useFilesStore.getState().load('public');

export function formatSize(n: number): string {
  if (n < 1024) return `${n} B`;
  const units = ['KB', 'MB', 'GB', 'TB'];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${i === 0 ? v.toFixed(0) : String(Number(v.toFixed(1)))} ${units[i]}`;
}

const files = (n: number) => `${n} ${n === 1 ? 'file' : 'files'}`;

function MoveDialog({
  check, onCancel, onChoose,
}: {
  check: FilesRootCheck;
  onCancel: () => void;
  onChoose: (move: boolean) => void;
}) {
  useBack(true, onCancel);
  // Move is the default answer
  const moveBtn = useRef<HTMLButtonElement>(null);
  useEffect(() => moveBtn.current?.focus(), []);
  // Escape cancels this dialog only; capture on window runs before the Settings window's listener
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      onCancel();
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [onCancel]);
  const body =
    `The current folder has ${files(check.current.files)}, ${formatSize(check.current.bytes)}.` +
    (check.target.files > 0 ? ` The new folder already has ${files(check.target.files)}; they become Public.` : '');
  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center p-4">
      <div data-testid="files-move-scrim" className="absolute inset-0 bg-[rgba(0,0,0,0.4)]" onClick={onCancel} />
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="files-move-title"
        className="relative flex w-full max-w-md flex-col gap-3 rounded-xl border border-slate-200 bg-white p-5 shadow-xl"
      >
        <h2 id="files-move-title" className="break-all text-base font-semibold text-slate-800">
          {`Use ${check.display}?`}
        </h2>
        <p className="text-sm text-slate-600">{body}</p>
        <p className="text-xs text-slate-500">Name clashes are kept as "name (2)".</p>
        <div className="mt-2 flex flex-wrap justify-end gap-2">
          <button onClick={onCancel} className={btn}>Cancel</button>
          <button onClick={() => onChoose(false)} className={btn}>Leave files</button>
          <button ref={moveBtn} onClick={() => onChoose(true)} className={primary}>Move files</button>
        </div>
      </div>
    </div>
  );
}

/** Settings > Files: where the Public folder lives. */
export function Files() {
  const [view, setView] = useState<FilesView | null>(null);
  const [editing, setEditing] = useState(false);
  const [path, setPath] = useState('');
  const [pending, setPending] = useState<{ path: string; check: FilesRootCheck } | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [appsError, setAppsError] = useState<string | null>(null);
  const input = useRef<HTMLInputElement>(null);

  const load = useCallback(
    () =>
      api.filesView().then(
        (v) => {
          // older servers have no Files settings: the section stays empty
          if (typeof v?.public_dir !== 'string' || !v.status) return;
          setView(v);
          setPath(v.public_dir);
        },
        () => {},
      ),
    [],
  );

  useEffect(() => {
    void load();
  }, [load]);

  const moving = view?.status.state === 'moving';
  useEffect(() => {
    if (!moving) return;
    const t = setInterval(() => void load(), POLL_MS);
    return () => {
      clearInterval(t);
      // the move ended, or Settings closed while it runs: the store reloads Public once it ended
      useFilesStore.getState().watchMove();
    };
  }, [moving, load]);

  const ask = async (picked: string) => {
    setBusy(true);
    setError(null);
    try {
      setPending({ path: picked, check: await api.checkFilesRoot(picked) });
      setEditing(false);
    } catch (e) {
      setError(errMsg(e));
    } finally {
      setBusy(false);
    }
  };

  const change = async () => {
    if (!view) return;
    if (editing) {
      await ask(path.trim());
      return;
    }
    if (!view.can_pick) {
      setEditing(true);
      setError(null);
      input.current?.focus();
      return;
    }
    setError(null);
    try {
      const picked = await api.pickFolder();
      if (picked.path) await ask(picked.path);
    } catch (e) {
      setError(errMsg(e));
    }
  };

  const choose = async (move: boolean) => {
    if (!pending || !view) return;
    const target = pending.path;
    setPending(null);
    try {
      const status = await api.setFilesRoot(target, move);
      if (status.state === 'moving') setView({ ...view, status });
      else {
        await load();
        reloadPublic();
      }
    } catch (e) {
      setError(errMsg(e));
    }
  };

  const toggleOpenPrivate = async () => {
    setAppsError(null);
    try {
      await api.patchSettings({ open_private: !view?.open_private });
      await load();
      await useFilesStore.getState().loadOtherApps();
    } catch (e) {
      setAppsError(errMsg(e));
    }
  };

  const status = view?.status;
  const failed = status?.state === 'failed' ? status.error : null;

  return (
    <section aria-labelledby="settings-files" className="flex flex-col gap-4">
      <h2 id="settings-files" className="text-xl font-semibold text-slate-800">
        Files
      </h2>
      {view && (
        <>
          <section className={card}>
            <h3 className="text-sm font-semibold text-slate-800">Public folder</h3>
            <div className="flex items-center gap-2">
              <input
                ref={input}
                aria-label="Public folder"
                value={path}
                readOnly={!editing}
                autoComplete="off"
                spellCheck={false}
                onChange={(e) => setPath(e.target.value)}
                onKeyDown={(e) => {
                  if (!editing) return;
                  if (e.key === 'Enter') void ask(path.trim());
                  if (e.key === 'Escape') {
                    e.stopPropagation();
                    setEditing(false);
                    setPath(view.public_dir);
                  }
                }}
                className="h-10 min-w-0 flex-1 rounded-lg border border-slate-200 bg-slate-50 px-3 text-sm text-slate-800 outline-none placeholder:text-slate-400 focus:border-indigo-500"
              />
              <button disabled={busy || moving} onClick={() => void change()} className={btn}>
                Change
              </button>
              {view.can_open && (
                <button
                  onClick={() => api.openPublicFolder().catch((e: unknown) => setError(errMsg(e)))}
                  className={btn}
                >
                  Open
                </button>
              )}
            </div>
            {moving && status && (
              <span role="status" className="text-xs text-slate-500">
                {`Moving ${status.done} of ${files(status.total)}`}
              </span>
            )}
            {(error ?? failed) && <span className="text-xs text-red-500">{error ?? failed}</span>}
            <span className="text-xs text-slate-500">
              Seen by every device in the network and by agents in Public chats.
            </span>
          </section>
          <KeepPeriod />
          <section className={card}>
            <h3 className="text-sm font-semibold text-slate-800">Private files</h3>
            <span className="text-xs text-slate-500">
              Encrypted inside Octo.
            </span>
            {view.can_open_with && (
              <>
                <button
                  role="switch"
                  aria-checked={view.open_private}
                  onClick={() => void toggleOpenPrivate()}
                  className="flex min-h-11 items-center gap-3 text-left text-sm text-slate-700"
                >
                  <span className="flex-1">Open in other apps</span>
                  <span className={`relative h-5 w-9 shrink-0 rounded-full ${view.open_private ? 'bg-indigo-500' : 'bg-slate-200'}`}>
                    <span className={`absolute top-0.5 h-4 w-4 rounded-full transition-[left] ${view.open_private ? 'left-[18px] bg-slate-50' : 'left-0.5 bg-slate-400'}`} />
                  </span>
                </button>
                <span className="text-xs text-slate-500">The app you choose gets a decrypted copy.</span>
                {appsError && <span className="text-xs text-red-500">{appsError}</span>}
              </>
            )}
          </section>
        </>
      )}
      {pending && (
        <MoveDialog check={pending.check} onCancel={() => setPending(null)} onChoose={(m) => void choose(m)} />
      )}
    </section>
  );
}
