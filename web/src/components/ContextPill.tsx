import { useCallback, useRef, useState } from 'react';
import { useClickOutside } from '../lib/useClickOutside';
import { useIsPhone } from '../lib/viewport';
import type { Thread } from '../api/types';

/** Tokens as the panel reads them: 950, 2.8k, 128k, 1.5M. */
export function formatTokens(n: number): string {
  const short = (v: number) => v.toFixed(1).replace(/\.0$/, '');
  if (n < 1000) return String(n);
  if (n < 100_000) return `${short(n / 1000)}k`;
  if (n < 999_500) return `${Math.round(n / 1000)}k`;
  return `${short(n / 1_000_000)}M`;
}

/** Gold while there is room, amber from 80%, red over 95%. */
function colorOf(fraction: number): string {
  if (fraction > 0.95) return '#f87171';
  if (fraction >= 0.8) return '#f5b438';
  return '#d4af37';
}

const R = 6;
const C = 2 * Math.PI * R;

/** How full the thread's context is, after its last turn; hidden until a turn reported it. */
export function ContextPill({ thread }: { thread: Thread }) {
  const phone = useIsPhone();
  const [open, setOpen] = useState(false);
  const box = useRef<HTMLDivElement>(null);
  const close = useCallback(() => setOpen(false), []);
  useClickOutside(box, open, close);

  const ctx = thread.context;
  if (!ctx) return null;
  const used = formatTokens(ctx.used);
  const limit = ctx.limit ? formatTokens(ctx.limit) : null;
  const fraction = ctx.limit ? Math.min(1, ctx.used / ctx.limit) : 0;
  const pct = Math.round(fraction * 100);
  const color = colorOf(fraction);
  const label = limit ? `${used} / ${limit}` : used;

  const panel = (
    <>
      <div className="flex items-baseline justify-between gap-3">
        <span className="text-[13px] font-semibold text-slate-800">Context</span>
        <span className="text-xs tabular-nums text-slate-600">{limit ? `${label} · ${pct}%` : used}</span>
      </div>
      {limit && (
        <div
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={pct}
          className="h-2 overflow-hidden rounded-full bg-slate-200"
        >
          <div className="h-full" style={{ width: `${pct}%`, background: color }} />
        </div>
      )}
      {thread.model && <span className="truncate text-xs text-slate-500">{thread.model}</span>}
    </>
  );

  return (
    <div ref={box} className="relative shrink-0">
      <button
        aria-label={limit ? `Context: ${used} of ${limit}, ${pct}%` : `Context: ${used}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
        className={`flex h-10 items-center gap-1.5 rounded-xl px-2.5 text-[13px] tabular-nums max-md:h-11 ${
          open ? 'bg-slate-100 text-slate-800' : 'text-slate-500 hover:bg-slate-100 hover:text-slate-800'
        }`}
      >
        {limit && (
          <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true" className="-rotate-90">
            <circle cx="8" cy="8" r={R} fill="none" strokeWidth="2.5" className="stroke-slate-200" />
            <circle
              data-ring="value"
              cx="8"
              cy="8"
              r={R}
              fill="none"
              strokeWidth="2.5"
              stroke={color}
              strokeDasharray={`${fraction * C} ${C}`}
            />
          </svg>
        )}
        <span>{label}</span>
      </button>
      {open && !phone && (
        <section
          role="dialog"
          aria-label="Context"
          className="absolute bottom-full left-0 z-20 mb-2 flex w-64 flex-col gap-3 rounded-xl border border-slate-200 bg-white p-4 shadow-lg"
        >
          {panel}
        </section>
      )}
      {open && phone && (
        <>
          <div className="fixed inset-0 z-30 bg-black/55" onClick={close} />
          <section
            role="dialog"
            aria-label="Context"
            className="fixed inset-x-0 bottom-0 z-40 flex flex-col gap-3 rounded-t-[20px] border-t border-slate-200 bg-white px-4 pb-[max(1.5rem,env(safe-area-inset-bottom))] pt-2"
          >
            <div className="h-1 w-9 self-center rounded-full bg-slate-300" />
            {panel}
          </section>
        </>
      )}
    </div>
  );
}
