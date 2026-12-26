import { useCallback, useEffect, useState, type ReactNode } from 'react';
import { File as FileIcon, Folder } from 'lucide-react';
import { api } from '../api/client';
import type { DeletedFile, FileVersion, Space } from '../api/types';
import { errMsg } from '../lib/format';
import { useFilesStore } from '../stores/files';
import { Dialog } from './Dialog';
import { formatSize } from './Files';
import { Spinner } from './Spinner';

const DAY = 86_400_000;

function daysLeft(ms: number): string {
  const n = Math.max(1, Math.ceil(ms / DAY));
  return `${n} day${n === 1 ? '' : 's'} left`;
}

function when(ms: number, now = new Date()): string {
  const at = new Date(ms);
  const time = at.toLocaleTimeString('en-GB', { hour: '2-digit', minute: '2-digit' });
  if (at.toDateString() === now.toDateString()) return `Today, ${time}`;
  const year = at.getFullYear() === now.getFullYear() ? undefined : ('numeric' as const);
  return `${at.toLocaleDateString('en-GB', { day: 'numeric', month: 'short', year })}, ${time}`;
}

const only = (names: string[]) => `nly on ${names.join(', ')}, offline`;

/** What `load` gives, and a restore that reloads it; one restore at a time. */
function useRestore<T>(space: Space, load: () => Promise<T[]>) {
  const [rows, setRows] = useState<T[] | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const reload = useCallback(
    () =>
      load().then(setRows, (e: unknown) => {
        setRows((r) => r ?? []);
        setError(errMsg(e));
      }),
    [load],
  );
  useEffect(() => {
    void reload();
  }, [reload]);
  const restore = async (key: string, f: () => Promise<void>) => {
    setBusy(key);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError(errMsg(e));
    }
    await Promise.all([reload(), useFilesStore.getState().load(space)]);
    setBusy(null);
  };
  return { rows, busy, error, restore };
}

function Line({ icon, name, children, end }: { icon?: ReactNode; name: string; children: ReactNode; end: ReactNode }) {
  return (
    <li className="flex items-center gap-3 border-t border-slate-200 py-2.5">
      {icon}
      <div className="flex min-w-0 flex-1 flex-col text-xs text-slate-500">
        <span className="break-words text-sm text-slate-800">{name}</span>
        {children}
      </div>
      {end}
    </li>
  );
}

function RestoreButton({ of, busy, disabled, onClick }: { of: string; busy: boolean; disabled: boolean; onClick: () => void }) {
  return (
    <button
      aria-label={`Restore ${of}`}
      disabled={disabled}
      onClick={onClick}
      className="flex h-8 shrink-0 items-center gap-1.5 rounded-lg border border-slate-300 px-3 text-xs text-slate-700 hover:bg-slate-100 disabled:opacity-40 max-md:h-11"
    >
      {busy && <Spinner />}
      Restore
    </button>
  );
}

function List({ label, error, none, children }: { label: string; error: string | null; none: string | null; children: ReactNode }) {
  return (
    <>
      {none && !error && <p className="text-sm text-slate-500">{none}</p>}
      <ul aria-label={label} className="flex flex-col">
        {children}
      </ul>
      {error && (
        <p role="alert" className="text-sm text-red-500">
          {error}
        </p>
      )}
    </>
  );
}

/** Files deleted everywhere, each with Restore; a folder deleted as a whole is one row. */
export function RecentlyDeleted({ space, onClose }: { space: Space; onClose: () => void }) {
  const load = useCallback(() => api.spaceDeleted(space), [space]);
  const { rows, busy, error, restore } = useRestore<DeletedFile>(space, load);
  return (
    <Dialog title="Recently deleted" onClose={onClose}>
      <List label="Recently deleted" error={error} none={rows?.length === 0 ? 'Nothing deleted' : null}>
        {rows?.map((f) => {
          const at = f.path.lastIndexOf('/');
          const name = f.path.slice(at + 1);
          const dir = f.kind === 'dir';
          const Icon = dir ? Folder : FileIcon;
          const what = dir
            ? `${f.files} file${f.files === 1 ? '' : 's'}, ${formatSize(f.size)}`
            : [at > 0 && f.path.slice(0, at), formatSize(f.size)].filter(Boolean).join(' · ');
          const key = f.versions[0];
          return (
            <Line
              key={key}
              icon={<Icon size={15} aria-hidden="true" className="shrink-0 text-slate-500" />}
              name={name}
              end={
                <RestoreButton
                  of={name}
                  busy={busy === key}
                  disabled={!f.available || busy !== null}
                  onClick={() => void restore(key, () => api.spaceRestore(space, f.versions))}
                />
              }
            >
              <span className="break-words">
                {what}
                {!f.available && ` · o${only(f.only_on)}`}
              </span>
              <span>
                Deleted on {f.device} · {daysLeft(f.left)}
              </span>
            </Line>
          );
        })}
      </List>
    </Dialog>
  );
}

/** The versions of a file; restoring one keeps the current one as a version. */
export function Versions({ space, path, onClose }: { space: Space; path: string; onClose: () => void }) {
  const load = useCallback(() => api.spaceVersions(space, path), [space, path]);
  const { rows, busy, error, restore } = useRestore<FileVersion>(space, load);
  const current = rows?.find((v) => v.left === null);
  return (
    <Dialog title={`Versions of ${path.slice(path.lastIndexOf('/') + 1)}`} onClose={onClose}>
      <List label="Versions" error={error} none={null}>
        {rows?.map((v) => {
          const made = when(v.made_at);
          return (
            <Line
              key={v.version}
              name={made}
              end={
                v.left === null ? (
                  <span className="px-3 text-xs text-slate-500">Current</span>
                ) : (
                  <RestoreButton
                    of={made}
                    busy={busy === v.version}
                    disabled={!v.available || !current || busy !== null}
                    onClick={() =>
                      current && void restore(v.version, () => api.spaceRestore(space, [v.version], { path, version: current.version }))
                    }
                  />
                )
              }
            >
              <span>
                {[formatSize(v.size), v.device, v.left !== null && daysLeft(v.left)].filter(Boolean).join(' · ')}
              </span>
              {!v.available && <span>O{only(v.only_on)}</span>}
            </Line>
          );
        })}
      </List>
    </Dialog>
  );
}
