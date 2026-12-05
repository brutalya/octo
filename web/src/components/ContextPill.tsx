import { useCallback, useEffect, useRef, useState } from 'react';
import { Loader2 } from 'lucide-react';
import { useClickOutside } from '../lib/useClickOutside';
import { useIsPhone } from '../lib/viewport';
import { api } from '../api/client';
import type { ContextBreakdown, ContextCategory, Thread } from '../api/types';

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

const CATEGORY_COLORS: Record<string, string> = {
  'System prompt': '#828290',
  'System tools': '#5b7fd0',
  'MCP tools': '#8fd0dc',
  'MCP server instructions': '#6fa3b0',
  'Custom agents': '#e08a4a',
  'Memory files': '#c39bd3',
  Skills: '#d97aa6',
  Messages: '#d4af37',
  'Autocompact buffer': '#44444e',
};
const OTHER_COLORS = ['#7fb27f', '#b8a27a', '#9a8fd6', '#c98f8f'];
const FREE = 'Free space';
const BUFFER = 'Autocompact buffer';

/** Used categories largest first, then the buffer, free space last. */
function ordered(cats: ContextCategory[]): ContextCategory[] {
  const rank = (c: ContextCategory) => (c.name === FREE ? 2 : c.name === BUFFER ? 1 : 0);
  return [...cats].sort((a, b) => rank(a) - rank(b) || b.tokens - a.tokens);
}

function pctText(p: number): string {
  return p > 0 && p < 1 ? `${p.toFixed(1)}%` : `${Math.round(p)}%`;
}

/** 100 cells, one per percent; free space takes whatever the others leave. */
function cellsOf(cats: ContextCategory[]): string[] {
  const out: string[] = [];
  for (const c of cats) {
    if (c.name === FREE) continue;
    const n = Math.min(Math.round(c.percent), 100 - out.length);
    for (let i = 0; i < n; i++) out.push(c.name);
  }
  while (out.length < 100) out.push(FREE);
  return out;
}

function Breakdown({ data }: { data: ContextBreakdown }) {
  const cats = ordered(data.categories);
  const colors = new Map<string, string>();
  let other = 0;
  for (const c of cats) {
    if (c.name === FREE) continue;
    colors.set(c.name, CATEGORY_COLORS[c.name] ?? OTHER_COLORS[other++ % OTHER_COLORS.length]);
  }
  const swatch = (name: string, size: string) =>
    colors.has(name)
      ? { className: `${size} shrink-0 rounded-[2px]`, style: { background: colors.get(name) } }
      : { className: `${size} shrink-0 rounded-[2px] border border-slate-300` };
  return (
    <>
      <div className="grid grid-cols-[repeat(20,minmax(0,1fr))] gap-[3px]" aria-hidden="true">
        {cellsOf(cats).map((name, i) => {
          const s = swatch(name, 'aspect-square');
          return <span key={i} data-cell={name} {...s} />;
        })}
      </div>
      <ul aria-label="Context by category" className="flex flex-col gap-[7px]">
        {cats.map((c) => (
          <li key={c.name} className="flex items-center gap-2 text-xs">
            <span {...swatch(c.name, 'h-2.5 w-2.5')} />
            <span className="flex-1 truncate text-slate-700">{c.name}</span>
            <span className="tabular-nums text-slate-500">{formatTokens(c.tokens)}</span>
            <span className="w-9 text-right tabular-nums text-slate-400">{pctText(c.percent)}</span>
          </li>
        ))}
      </ul>
    </>
  );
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
  const claude = thread.provider === 'claude';
  // the CLI reports the state after the last turn: asked again only when the thread changed
  const stamp = `${thread.id}:${thread.updated_at}:${thread.model ?? ''}:${thread.context?.used ?? ''}`;
  const [kept, setKept] = useState<{ stamp: string; data: ContextBreakdown } | null>(null);
  // the stamp the last ask came back without a breakdown for (cleared on every open)
  const [missed, setMissed] = useState<string | null>(null);
  const breakdown = kept?.stamp === stamp ? kept.data : null;
  const loading = open && claude && !breakdown && missed !== stamp;

  useEffect(() => {
    if (!open || !claude || kept?.stamp === stamp) return;
    api
      .contextBreakdown(thread.id)
      .then((b) => (b.categories.length ? setKept({ stamp, data: b }) : setMissed(stamp)))
      .catch(() => setMissed(stamp));
  }, [open, claude, stamp, kept?.stamp, thread.id]);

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
        <span className="flex items-center gap-1.5 text-[13px] font-semibold text-slate-800">
          Context
          {loading && (
            <Loader2
              role="status"
              aria-label="Loading breakdown"
              className="h-3.5 w-3.5 animate-spin text-slate-400"
            />
          )}
        </span>
        <span className="text-xs tabular-nums text-slate-600">{limit ? `${label} · ${pct}%` : used}</span>
      </div>
      {breakdown && <Breakdown data={breakdown} />}
      {limit && !breakdown && (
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
      {breakdown ? (
        <span className="truncate border-t border-slate-200 pt-2.5 text-xs text-slate-500">
          {`${breakdown.model ?? thread.model ?? 'Default'} · updated after the last turn`}
        </span>
      ) : (
        thread.model && <span className="truncate text-xs text-slate-500">{thread.model}</span>
      )}
    </>
  );

  return (
    <div ref={box} className="relative shrink-0">
      <button
        aria-label={limit ? `Context: ${used} of ${limit}, ${pct}%` : `Context: ${used}`}
        aria-haspopup="dialog"
        aria-expanded={open}
        onClick={() => {
          if (!open) setMissed(null);
          setOpen(!open);
        }}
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
          className={`absolute bottom-full left-0 z-20 mb-2 flex ${breakdown ? 'w-80' : 'w-64'} flex-col gap-3 rounded-xl border border-slate-200 bg-white p-4 shadow-lg`}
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
