import { Fragment, useCallback, useEffect, useRef, useState } from 'react';
import { create } from 'zustand';
import { Check, ChevronDown, ChevronRight } from 'lucide-react';
import { api, currentNodeId } from '../api/client';
import { useThreadsStore } from '../stores/threads';
import { useClickOutside } from '../lib/useClickOutside';
import { isHttp } from '../lib/provider';
import { useIsPhone } from '../lib/viewport';
import type { Effort, ModelInfo, ProviderKind, Thread } from '../api/types';

const EFFORT_LABEL: Record<Effort, string> = { low: 'Low', medium: 'Medium', high: 'High', xhigh: 'XHigh', max: 'Max' };
const ALL_EFFORTS: Effort[] = ['low', 'medium', 'high', 'xhigh', 'max'];

/** Model lists per device and provider, for the page's lifetime (asking agy takes seconds). */
const cache = new Map<string, Promise<ModelInfo[]>>();
const useCacheVersion = create(() => 0);
/** Also makes the pickers on screen ask again. */
export const clearModelCache = () => {
  cache.clear();
  useCacheVersion.setState((n) => n + 1, true);
};

function loadModels(kind: ProviderKind, connection?: string): Promise<ModelInfo[]> {
  const key = `${currentNodeId() ?? ''}:${kind}:${connection ?? ''}`;
  let p = cache.get(key);
  if (!p) {
    p = api.models(kind, connection).catch(() => {
      cache.delete(key);
      return [];
    });
    cache.set(key, p);
  }
  return p;
}

interface Row {
  /** null: the CLI's own default. */
  id: string | null;
  name: string;
  note?: string;
  efforts: Effort[];
}

function rowsFor(thread: Thread, models: ModelInfo[]): Row[] {
  const rows: Row[] = models.map((m) => ({ id: m.id, name: m.name, efforts: m.efforts }));
  if (thread.model && !rows.some((r) => r.id === thread.model)) {
    rows.unshift({ id: thread.model, name: thread.model, efforts: [] });
  }
  if (isHttp(thread.provider)) return rows;
  const note = thread.provider === 'claude' ? 'Claude Code decides' : 'Antigravity decides';
  // Claude takes an effort without a model; agy's effort is part of the model id.
  const efforts = thread.provider === 'claude' ? ALL_EFFORTS : [];
  return [{ id: null, name: 'Default', note, efforts }, ...rows];
}

/** Model (and reasoning effort) of a thread, for its next turns. */
export function ModelPicker({ thread }: { thread: Thread }) {
  const setModel = useThreadsStore((s) => s.setModel);
  const phone = useIsPhone();
  const version = useCacheVersion();
  const [models, setModels] = useState<ModelInfo[]>([]);
  const [open, setOpen] = useState(false);
  /** The row whose efforts are shown (undefined: none). */
  const [sub, setSub] = useState<string | null | undefined>(undefined);
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let live = true;
    void loadModels(thread.provider, thread.connection).then((m) => live && setModels(m));
    return () => {
      live = false;
    };
  }, [thread.provider, thread.connection, version]);

  const close = useCallback(() => {
    setOpen(false);
    setSub(undefined);
  }, []);
  useClickOutside(box, open, close);

  const rows = rowsFor(thread, models);
  const current = rows.find((r) => r.id === thread.model);
  const name = thread.model === null ? 'Default' : (current?.name ?? thread.model);
  const label = thread.effort ? `${name} · ${EFFORT_LABEL[thread.effort]}` : name;

  const pick = (model: string | null, effort: Effort | null) => {
    close();
    if (model === thread.model && effort === thread.effort) return;
    void setModel(thread.id, model, effort);
  };
  const choose = (r: Row) => {
    if (!r.efforts.length) pick(r.id, null);
    else setSub(sub === r.id ? undefined : r.id);
  };

  const effortList = (r: Row) => {
    const isSel = r.id === thread.model;
    return (
      <div
        role="listbox"
        aria-label="Reasoning effort"
        className={
          phone
            ? 'grid grid-cols-5 gap-1 px-1 pb-2 pt-1'
            : 'absolute bottom-0 left-full ml-1.5 flex w-36 flex-col gap-0.5 rounded-xl border border-slate-200 bg-white p-1.5 shadow-lg'
        }
      >
        {!phone && <span className="px-2.5 pb-1 pt-1.5 text-[11px] text-slate-500">Effort</span>}
        {r.efforts.map((e) => {
          const on = isSel && e === thread.effort;
          return (
            <button
              key={e}
              role="option"
              aria-selected={on}
              onClick={() => pick(r.id, e)}
              className={
                phone
                  ? `h-11 rounded-lg border border-slate-200 text-[13px] ${on ? 'bg-indigo-100 text-slate-800' : 'text-slate-700'}`
                  : `flex items-center justify-between rounded-md px-2.5 py-2 text-left text-[13px] ${
                      on ? 'bg-indigo-100 text-slate-800' : 'text-slate-700 hover:bg-slate-100'
                    }`
              }
            >
              {EFFORT_LABEL[e]}
              {on && !phone && <Check size={14} className="text-indigo-500" />}
            </button>
          );
        })}
      </div>
    );
  };

  const subRow = rows.find((r) => r.id === sub);
  const list = (
    <div role="listbox" aria-label="Model" className="flex flex-col gap-0.5">
      {rows.map((r) => {
        const isSel = r.id === thread.model;
        const isOpen = r.id === sub && sub !== undefined;
        return (
          <Fragment key={r.id ?? ''}>
            <button
              role="option"
              aria-selected={isSel}
              aria-expanded={r.efforts.length ? isOpen : undefined}
              onClick={() => choose(r)}
              className={`flex items-center gap-2 text-left ${
                phone ? 'min-h-12 rounded-lg px-3 py-1.5 text-[15px]' : 'rounded-md px-2.5 py-2 text-[13px]'
              } ${isSel ? 'bg-indigo-100 text-slate-800' : isOpen ? 'bg-slate-200 text-slate-800' : 'text-slate-700 hover:bg-slate-100'}`}
            >
              <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="truncate">{r.name}</span>
                {r.note && <span className="text-[11px] text-slate-500">{r.note}</span>}
              </span>
              {isSel && thread.effort && r.efforts.length > 0 && (
                <span className="text-xs text-slate-500">{EFFORT_LABEL[thread.effort]}</span>
              )}
              {r.efforts.length > 0 && !phone && <ChevronRight size={14} className="text-slate-400" />}
              {isSel && !r.efforts.length && <Check size={14} className="text-indigo-500" />}
            </button>
            {phone && isOpen && effortList(r)}
          </Fragment>
        );
      })}
    </div>
  );

  return (
    <div ref={box} className="relative min-w-0">
      <button
        aria-label={`Model: ${label}`}
        aria-haspopup="listbox"
        aria-expanded={open}
        onClick={() => (open ? close() : setOpen(true))}
        className={`flex h-10 min-w-0 max-w-full items-center gap-1.5 rounded-xl px-2.5 text-[13px] max-md:h-11 ${
          open ? 'bg-slate-100 text-slate-800' : 'text-slate-500 hover:bg-slate-100 hover:text-slate-800'
        }`}
      >
        <span className="truncate">{label}</span>
        <ChevronDown size={14} className="shrink-0" />
      </button>
      {open && !phone && (
        <div className="absolute bottom-full left-0 z-20 mb-2">
          <div className="max-h-[60vh] w-60 overflow-y-auto rounded-xl border border-slate-200 bg-white p-1.5 shadow-lg">
            {list}
          </div>
          {subRow && effortList(subRow)}
        </div>
      )}
      {open && phone && (
        <>
          <div className="fixed inset-0 z-30 bg-black/55" onClick={close} />
          <section
            aria-label="Model"
            className="fixed inset-x-0 bottom-0 z-40 flex max-h-[80vh] flex-col gap-2.5 overflow-y-auto rounded-t-[20px] border-t border-slate-200 bg-white px-4 pb-[max(1.5rem,env(safe-area-inset-bottom))] pt-2"
          >
            <div className="h-1 w-9 self-center rounded-full bg-slate-300" />
            <span className="px-1 pt-1 text-[13px] font-semibold">Model</span>
            {list}
          </section>
        </>
      )}
    </div>
  );
}
