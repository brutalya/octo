import { X } from 'lucide-react';
import { active, sizeOf, useTransfersStore } from '../stores/transfers';
import type { TransferView } from '../api/transfers';

const KB = 1024;
const MB = KB * 1024;
export const GB = MB * 1024;

const unitOf = (n: number): [string, number] => (n >= GB ? ['GB', GB] : n >= MB ? ['MB', MB] : ['KB', KB]);
const fixed = (n: number, d: number) => (n / d).toFixed(n / d >= 100 ? 0 : 1);

/** `441 MB`, `12.4 MB`, `2.4 GB`. */
export function fmtBytes(n: number): string {
  const [u, d] = unitOf(n);
  return `${fixed(n, d)} ${u}`;
}

/** `12.4 / 61.0 MB`: one unit, picked by the total. */
function fmtPair(done: number, total: number): string {
  const [u, d] = unitOf(total);
  const digits = total / d >= 100 ? 0 : 1;
  return `${(done / d).toFixed(digits)} / ${(total / d).toFixed(digits)} ${u}`;
}

const percent = (done: number, total: number) => (total > 0 ? Math.min(100, Math.floor((done / total) * 100)) : 0);

function Bar({ value, className = '' }: { value: number; className?: string }) {
  return (
    <span role="progressbar" aria-valuenow={value} aria-valuemin={0} aria-valuemax={100} className={`block h-1 overflow-hidden rounded-full bg-slate-200 ${className}`}>
      <span className="block h-full rounded-full bg-indigo-500 transition-[width]" style={{ width: `${value}%` }} />
    </span>
  );
}

/** How a file's transfer stands, at the end of its row (the row is `relative`: the bar runs along its bottom). */
export function TransferStatus({ t, onRetry }: { t: TransferView; onRetry: () => void }) {
  const total = sizeOf(t);
  if (t.state === 'queued') return <span className="shrink-0 text-xs text-slate-400">waiting</span>;
  if (t.state === 'failed') {
    const text = `Failed at ${fmtPair(t.bytes_done, total)}: ${t.reason ?? 'unknown error'}`;
    return (
      <>
        {/* Grows from zero like the name beside it: the two share the free width, so the name stays readable. */}
        <span className="min-w-0 flex-1 basis-0 truncate text-xs text-red-500" title={text}>
          {text}
        </span>
        <button onClick={onRetry} className="shrink-0 rounded px-1 text-xs font-medium text-indigo-500 hover:text-indigo-600 max-md:min-h-11 max-md:px-2">
          Retry
        </button>
      </>
    );
  }
  const p = percent(t.bytes_done, total);
  return (
    <>
      <span className="shrink-0 text-xs tabular-nums text-slate-500">
        {fmtPair(t.bytes_done, total)} · {p}%
      </span>
      <Bar value={p} className="absolute inset-x-1 bottom-0" />
    </>
  );
}

/** The current run of transfers and uploads, above the drop area; hidden while nothing moves. */
export function TransferStrip() {
  const batch = useTransfersStore((s) => s.batch);
  const list = useTransfersStore((s) => s.list);
  const uploads = useTransfersStore((s) => s.uploads);
  const cancelAll = useTransfersStore((s) => s.cancelAll);
  if (batch.length === 0) return null;
  let done = 0;
  let total = 0;
  let finished = 0;
  let getting = false;
  for (const id of batch) {
    const t = list.find((x) => x.id === id);
    if (t) {
      const size = sizeOf(t);
      total += size;
      done += t.state === 'done' ? size : t.bytes_done;
      if (active(t)) getting = true;
      else finished++;
      continue;
    }
    const u = uploads.find((x) => x.id === id);
    if (u) {
      total += u.total;
      done += u.done;
      if (u.state === 'done') finished++;
    }
  }
  const n = batch.length;
  const p = percent(done, total);
  const cancel = () => void cancelAll();
  return (
    <div className="mx-3 mt-3 flex items-center gap-2">
      <div className="min-w-0 flex-1">
        <div className="truncate text-xs tabular-nums text-slate-500">
          {getting ? 'Getting' : 'Uploading'} {Math.min(finished + 1, n)} of {n} · {fmtBytes(done)} / {fmtBytes(total)}
        </div>
        <Bar value={p} className="mt-1" />
      </div>
      <button
        aria-label="Cancel all transfers"
        title="Cancel all transfers"
        onClick={cancel}
        className="flex h-7 w-7 shrink-0 items-center justify-center rounded-md text-slate-400 hover:bg-slate-100 hover:text-slate-700 max-md:hidden"
      >
        <X size={14} />
      </button>
      <button onClick={cancel} className="hidden shrink-0 items-center rounded-md px-3 text-sm text-slate-600 hover:bg-slate-100 max-md:flex max-md:min-h-11">
        Cancel
      </button>
    </div>
  );
}

/** Asked before a Get of several files, of over 1 GB, or of more than fits here. */
export function GetConfirm({
  count,
  bytes,
  device,
  free,
  onGet,
  onCancel,
}: {
  count: number;
  bytes: number;
  device: string;
  /** Bytes free here; null = not known. */
  free: number | null;
  onGet: () => void;
  onCancel: () => void;
}) {
  const short = free !== null && bytes > free;
  const item = 'flex w-full items-center gap-2 px-3 py-1.5 max-md:py-3 text-left text-sm hover:bg-slate-100 disabled:opacity-40 disabled:hover:bg-transparent';
  return (
    <>
      <div className="px-3 pb-1.5 pt-1">
        <p className="flex items-baseline gap-2 text-sm text-slate-700">
          <span className="font-medium">{`Get ${count} ${count === 1 ? 'file' : 'files'} here?`}</span>
          <span className="ml-auto shrink-0 text-xs tabular-nums text-slate-400">{fmtBytes(bytes)}</span>
        </p>
        {free !== null && (
          <p className={`text-xs ${short ? 'text-red-500' : 'text-slate-400'}`}>
            {`${device} has ${fmtBytes(free)} free.${short ? ' Not enough space.' : ''}`}
          </p>
        )}
      </div>
      <button role="menuitem" className={`${item} text-slate-700`} onClick={onCancel}>
        Cancel
      </button>
      <button role="menuitem" disabled={short} className={`${item} font-medium text-indigo-600`} onClick={onGet}>
        Get
      </button>
    </>
  );
}
