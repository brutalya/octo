import { useCallback, useEffect, useRef, useState } from 'react';
import { ChevronLeft } from 'lucide-react';
import { api } from '../api/client';
import { Apis } from './Apis';
import { clearModelCache } from './ModelPicker';
import { Network } from './Network';
import { Files } from './Files';
import { Updates } from './Updates';
import { errMsg } from '../lib/format';
import type { UIEvent } from 'react';
import type { ProviderKind, SettingsView, SettingsPatch } from '../api/types';
import { useThreadsStore } from '../stores/threads';
import { useBack } from '../lib/back';
import { useUpdateStore } from '../stores/update';

type Result = { ok: true; count: number } | { ok: false; error: string };

function Section({
  title, label, type, value, placeholder, onChange, onCheck,
}: {
  title: string;
  label: string;
  type: 'text' | 'password';
  value: string;
  placeholder?: string;
  onChange: (v: string) => void;
  onCheck: () => Promise<Result>;
}) {
  const [result, setResult] = useState<Result | null>(null);
  const [busy, setBusy] = useState(false);
  const check = async () => {
    setBusy(true);
    setResult(await onCheck());
    setBusy(false);
  };
  return (
    <section className="flex flex-col gap-2 rounded-xl border border-slate-200 bg-white p-4">
      <h3 className="text-sm font-semibold text-slate-800">{title}</h3>
      <div className="flex items-center gap-2">
        <input
          aria-label={label}
          type={type}
          value={value}
          placeholder={placeholder}
          autoComplete="off"
          onChange={(e) => onChange(e.target.value)}
          className="h-10 min-w-0 flex-1 rounded-lg border border-slate-200 bg-slate-50 px-3 text-sm text-slate-800 outline-none placeholder:text-slate-400 focus:border-indigo-500"
        />
        <button
          aria-label={`Check ${title}`}
          disabled={busy}
          onClick={() => void check()}
          className="h-10 shrink-0 rounded-lg border border-slate-300 px-3.5 text-sm text-slate-700 hover:bg-slate-100 disabled:opacity-40"
        >
          Check
        </button>
      </div>
      {result && (
        <span className={`text-xs ${result.ok ? 'text-slate-500' : 'text-red-500'}`}>
          {result.ok ? `${result.count} models` : result.error}
        </span>
      )}
    </section>
  );
}

const SECTIONS = [
  { id: 'settings-models', label: 'Models' },
  { id: 'settings-network', label: 'Network' },
  { id: 'settings-files', label: 'Files' },
];
const UPDATES = { id: 'settings-updates', label: 'Updates' };

export function SettingsModal({ onClose }: { onClose: () => void }) {
  useBack(true, onClose);
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [url, setUrl] = useState('');
  const [key, setKey] = useState('');
  const [error, setError] = useState<string | null>(null);
  const [active, setActive] = useState(SECTIONS[0].id);
  const updates = useUpdateStore((s) => s.view !== null);
  const sections = updates ? [...SECTIONS, UPDATES] : SECTIONS;
  const loaded = useRef(false);
  const inflight = useRef(0);

  const load = useCallback(() => {
    const id = ++inflight.current;
    api.settings().then((s) => {
      if (id !== inflight.current) return;
      loaded.current = true;
      setError(null);
      setSettings(s);
      setUrl(s.ollama_url);
    }).catch((e: unknown) => {
      if (id === inflight.current) setError(errMsg(e));
    });
  }, []);

  const retry = useCallback(() => {
    setError(null);
    load();
  }, [load]);

  useEffect(() => {
    load();
    const onVisible = () => {
      if (document.visibilityState !== 'hidden' && !loaded.current) retry();
    };
    document.addEventListener('visibilitychange', onVisible);
    return () => document.removeEventListener('visibilitychange', onVisible);
  }, [load, retry]);

  const onScroll = (e: UIEvent<HTMLDivElement>) => {
    const box = e.currentTarget;
    const top = box.getBoundingClientRect().top;
    let cur = SECTIONS[0].id;
    for (const x of sections) {
      const el = document.getElementById(x.id);
      if (el && el.getBoundingClientRect().top - top <= 80) cur = x.id;
    }
    // The last section may be too short to come to the top.
    if (box.scrollTop > 0 && box.scrollTop + box.clientHeight >= box.scrollHeight - 2) cur = sections[sections.length - 1].id;
    setActive(cur);
  };

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [onClose]);

  const apisSaved = (s: SettingsView) => {
    setSettings(s);
    // new chats and the model lists of open ones follow at once
    clearModelCache();
    void useThreadsStore.getState().loadProviders();
  };

  const run = async (patch: SettingsPatch, kind: ProviderKind): Promise<Result> => {
    try {
      if (Object.keys(patch).length) setSettings(await api.patchSettings(patch));
      return { ok: true, count: (await api.models(kind)).length };
    } catch (e) {
      return { ok: false, error: errMsg(e) };
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Settings"
      className="fixed inset-0 z-30 flex bg-slate-50 text-slate-800 max-md:flex-col"
    >
      <nav
        aria-label="Settings sections"
        className="flex w-60 shrink-0 flex-col gap-0.5 border-r border-slate-200 bg-white p-3 max-md:w-full max-md:flex-row max-md:items-center max-md:gap-1 max-md:overflow-x-auto max-md:border-b max-md:border-r-0 max-md:p-2"
      >
        <button
          aria-label="Close"
          onClick={onClose}
          className="mb-3 flex h-9 items-center gap-1.5 rounded-lg px-2 text-sm text-slate-600 hover:bg-slate-100 hover:text-slate-800 max-md:mb-0 max-md:h-11 max-md:shrink-0"
        >
          <ChevronLeft size={16} />
          <span className="max-md:hidden">Back to chats</span>
        </button>
        <span className="px-2 pb-2 text-lg font-semibold max-md:hidden">Settings</span>
        {sections.map((x) => (
          <a
            key={x.id}
            href={`#${x.id}`}
            aria-current={active === x.id ? 'true' : undefined}
            onClick={(e) => {
              e.preventDefault();
              setActive(x.id);
              document.getElementById(x.id)?.scrollIntoView?.({ behavior: 'smooth', block: 'start' });
            }}
            className="flex h-9 items-center rounded-lg px-2.5 text-sm text-slate-600 hover:bg-slate-100 hover:text-slate-800 aria-[current]:bg-slate-100 aria-[current]:text-slate-800 max-md:h-11 max-md:shrink-0"
          >
            {x.label}
          </a>
        ))}
      </nav>
      <div data-testid="settings-body" onScroll={onScroll} className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-3xl flex-col gap-10 px-8 py-8 max-md:px-4 max-md:py-5">
          <section aria-labelledby="settings-models" className="flex flex-col gap-4">
            <h2 id="settings-models" className="text-xl font-semibold text-slate-800">
              Models
            </h2>
            {settings && (
              <>
                <Section
                  title="Ollama"
                  label="Ollama URL"
                  type="text"
                  value={url}
                  onChange={setUrl}
                  onCheck={() => run(url !== settings?.ollama_url ? { ollama_url: url } : {}, 'ollama')}
                />
                <Section
                  title="OpenRouter"
                  label="OpenRouter key"
                  type="password"
                  value={key}
                  placeholder={settings?.openrouter_api_key ?? 'OpenRouter API key'}
                  onChange={setKey}
                  onCheck={async () => {
                    const r = await run(key ? { openrouter_api_key: key } : {}, 'openrouter');
                    if (r.ok) setKey('');
                    return r;
                  }}
                />
                <Apis apis={settings.apis ?? []} onSaved={apisSaved} />
              </>
            )}
            {!settings && !error && (
              <span role="status" className="text-sm text-slate-500">Loading</span>
            )}
            {!settings && error && (
              <div className="flex items-center gap-3">
                <span className="text-sm text-red-500">{error}</span>
                <button
                  onClick={retry}
                  className="h-9 shrink-0 rounded-lg border border-slate-300 px-3.5 text-sm text-slate-700 hover:bg-slate-100"
                >
                  Retry
                </button>
              </div>
            )}
          </section>
          <Network />
          <Files />
          {updates && <Updates />}
        </div>
      </div>
    </div>
  );
}
