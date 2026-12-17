import { useEffect, useState } from 'react';
import { Check } from 'lucide-react';
import { api } from '../api/client';
import type { RestoreStatus, VaultSummary } from '../api/client';
import { errMsg } from '../lib/format';
import { fmtBytes } from './Transfers';

const POLL_MS = 500;
const smallBtn =
  'flex h-8 shrink-0 items-center rounded-lg border border-slate-300 px-3 text-xs text-slate-700 hover:bg-slate-100 disabled:opacity-40';
const quiet = 'flex h-8 items-center rounded px-2 text-xs text-slate-500 underline-offset-2 hover:text-slate-800 hover:underline';

/** `4 min ago`, `3 h ago`, `2 days ago`. */
export function ago(ts: number, now = Date.now()): string {
  const min = Math.floor(Math.max(0, now - ts) / 60_000);
  if (min < 1) return 'just now';
  if (min < 60) return `${min} min ago`;
  const h = Math.floor(min / 60);
  if (h < 48) return `${h} h ago`;
  return `${Math.floor(h / 24)} days ago`;
}

/** What a finished restore did: `190 files restored, 10 already here, 14 failed`. */
function done(s: RestoreStatus): string {
  const parts = [`${s.restored} files restored`];
  if (s.skipped > 0) parts.push(`${s.skipped} already here`);
  if (s.failed > 0) parts.push(`${s.failed} failed`);
  return parts.join(', ');
}

/** Why a restore stopped, in words for this screen. */
function why(s: RestoreStatus, keeperName: string): string {
  if (s.status === 502) return `${keeperName} went offline.`;
  const space = s.error?.match(/(\d+) bytes needed, (\d+) free/);
  if (space) {
    return `Not enough space on this device: needs ${fmtBytes(Number(space[1]))}, ${fmtBytes(Number(space[2]))} free.`;
  }
  return s.error ?? '';
}

/** The copies a store keeps, one line per device, each restorable into Private here; a
 * restore started here (or running when the row opened) shows its progress in its line. */
export function StoreCopies({
  keeper, keeperName, selfId, selfName,
}: {
  keeper: string;
  keeperName: string;
  selfId: string;
  selfName: string;
}) {
  const [owners, setOwners] = useState<VaultSummary[] | null>(null);
  // The restore watched here: started from this list, or running when it opened.
  const [run, setRun] = useState<RestoreStatus | null>(null);
  const [refused, setRefused] = useState<{ owner: string; text: string } | null>(null);
  // A start on its way: one at a time, every Restore waits for it.
  const [starting, setStarting] = useState(false);

  useEffect(() => {
    let live = true;
    api
      .vaultOwners(keeper)
      .then((o) => live && setOwners(o))
      .catch(() => live && setOwners(null));
    api
      .restoreStatus()
      .then((s) => live && s && s.keeper === keeper && s.state === 'running' && setRun(s))
      .catch(() => undefined);
    return () => {
      live = false;
    };
  }, [keeper]);

  const running = run?.state === 'running';
  const watched = run?.owner;
  useEffect(() => {
    if (!running) return;
    const t = setInterval(() => {
      api
        .restoreStatus()
        // Gone (the server restarted) or replaced by another restore: this one is over.
        .then((s) => setRun(s && s.keeper === keeper && s.owner === watched ? s : null))
        .catch(() => undefined);
    }, POLL_MS);
    return () => clearInterval(t);
  }, [running, watched, keeper]);

  const start = async (owner: string) => {
    if (starting) return;
    setStarting(true);
    setRefused(null);
    try {
      setRun(await api.restoreVault(keeper, owner));
    } catch (e) {
      setRefused({ owner, text: errMsg(e) });
    } finally {
      setStarting(false);
    }
  };
  const cancel = async () => {
    try {
      await api.cancelRestore();
      const s = await api.restoreStatus();
      if (s && s.keeper === keeper) setRun(s);
    } catch {
      // The next poll shows where it stands.
    }
  };

  if (owners === null) return null;
  if (owners.length === 0) return <span className="text-xs text-slate-600">Holds nothing yet</span>;

  return (
    <div className="flex flex-col gap-1.5">
      <span className="text-xs text-slate-500">Copies on {keeperName}</span>
      <ul className="m-0 flex list-none flex-col gap-1.5 p-0">
        {owners.map((o) => {
          // The store names members only; this device is not one of its own members.
          const name = o.owner === selfId ? selfName : (o.name ?? 'Removed device');
          const s = run?.owner === o.owner ? run : null;
          return (
            <li key={o.owner} className="flex flex-col gap-1.5 rounded-lg bg-slate-50 px-3 py-2">
              {s?.state === 'running' ? (
                <>
                  <span className="flex items-baseline gap-2 text-sm">
                    <span className="font-medium text-slate-800">{name}</span>
                    <span className="ml-auto text-xs text-slate-500">
                      {fmtBytes(s.bytes_done)} of {fmtBytes(s.bytes)}
                    </span>
                  </span>
                  <div
                    role="progressbar"
                    aria-label={`Restoring ${name}`}
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={s.bytes ? Math.round((s.bytes_done / s.bytes) * 100) : 0}
                    className="h-1.5 overflow-hidden rounded-full bg-slate-200"
                  >
                    <div
                      className="h-full bg-violet-400"
                      style={{ width: `${s.bytes ? (s.bytes_done / s.bytes) * 100 : 0}%` }}
                    />
                  </div>
                  <span className="flex items-center text-xs text-slate-500">
                    Files land in Private as they arrive.
                    <button onClick={() => void cancel()} className={`ml-auto ${quiet}`}>
                      Cancel
                    </button>
                  </span>
                </>
              ) : s?.state === 'done' ? (
                <span className="flex items-center gap-2 text-sm text-slate-800">
                  {s.failed === 0 && <Check size={14} className="text-emerald-500" />}
                  {name}: {done(s)}
                  {s.failed > 0 && (
                    <button disabled={starting} onClick={() => void start(o.owner)} className={`ml-auto ${smallBtn}`}>
                      Try again
                    </button>
                  )}
                </span>
              ) : s ? (
                <>
                  <span className="flex items-center gap-2 text-sm text-slate-800">
                    {s.files_done > 0 ? `${name}: ${s.restored} of ${s.files} files restored` : `${name}: not restored`}
                    <button disabled={starting} onClick={() => void start(o.owner)} className={`ml-auto ${smallBtn}`}>
                      Try again
                    </button>
                  </span>
                  {s.state === 'failed' && <span className="text-xs text-red-500">{why(s, keeperName)}</span>}
                </>
              ) : (
                <span className="flex items-center gap-2 text-sm">
                  <span className="min-w-0 truncate font-medium text-slate-800">{name}</span>
                  <span className="text-xs text-slate-500">
                    {fmtBytes(o.bytes)} · {ago(o.ts)}
                  </span>
                  {o.owner === selfId ? (
                    <span className="ml-auto text-xs text-slate-500">This device</span>
                  ) : (
                    <button
                      aria-label={`Restore ${name} here`}
                      disabled={running || starting}
                      onClick={() => void start(o.owner)}
                      className={`ml-auto ${smallBtn}`}
                    >
                      Restore here
                    </button>
                  )}
                </span>
              )}
              {refused?.owner === o.owner && <span className="text-xs text-red-500">{refused.text}</span>}
            </li>
          );
        })}
      </ul>
    </div>
  );
}
