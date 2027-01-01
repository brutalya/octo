import { useId, useState } from 'react';
import { Plus } from 'lucide-react';
import { api } from '../api/client';
import { errMsg } from '../lib/format';
import type { ApiInput, ApiView, SettingsView } from '../api/types';

const secondary = 'h-10 rounded-lg border border-slate-300 px-3.5 text-sm text-slate-700 hover:bg-slate-100 disabled:opacity-40 max-md:h-11';

function Field({ label, value, placeholder, type = 'text', onChange }: {
  label: string;
  value: string;
  placeholder?: string;
  type?: 'text' | 'password';
  onChange: (v: string) => void;
}) {
  const id = useId();
  return (
    <div className="flex min-w-0 flex-col gap-1.5">
      <label htmlFor={id} className="text-xs text-slate-500">{label}</label>
      <input
        id={id}
        type={type}
        value={value}
        placeholder={placeholder}
        autoComplete="off"
        onChange={(e) => onChange(e.target.value)}
        className="h-10 min-w-0 rounded-lg border border-slate-200 bg-slate-50 px-3 text-sm text-slate-800 outline-none placeholder:text-slate-400 focus:border-indigo-500 max-md:h-11 max-md:text-base"
      />
    </div>
  );
}

/** Adds an API, or changes `old`. */
function ApiForm({ old, onSaved, onClose }: { old?: ApiView; onSaved: (s: SettingsView) => void; onClose: () => void }) {
  const [name, setName] = useState(old?.name ?? '');
  const [url, setUrl] = useState(old?.url ?? '');
  const [key, setKey] = useState('');
  const [model, setModel] = useState(old?.model ?? '');
  const [busy, setBusy] = useState(false);
  const [result, setResult] = useState<{ ok: boolean; text: string } | null>(null);
  const [removing, setRemoving] = useState(false);

  // an empty key field means the stored key, which belongs to its address
  const input: ApiInput = { id: old?.id, name, url, key: key || undefined, model };
  const moved = old && url.trim().replace(/\/+$/, '') !== old.url;
  const keyHint = !old?.key ? 'Optional' : moved ? 'Enter the key again' : old.key;
  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setResult(null);
    try {
      await action();
    } catch (e) {
      setResult({ ok: false, text: errMsg(e) });
    }
    setBusy(false);
  };
  const store = (request: () => Promise<SettingsView>) => run(async () => {
    onSaved(await request());
    onClose();
  });
  const test = () => run(async () => {
    const found = await api.checkApi({ ...input, name: name.trim() || 'the API' });
    setResult({ ok: true, text: `${found.length} models` });
  });

  return (
    <form
      aria-label={old ? old.name : 'New API'}
      onSubmit={(e) => {
        e.preventDefault();
        void store(() => api.saveApi(input));
      }}
      className="flex flex-col gap-3 rounded-xl border border-slate-200 bg-white p-4"
    >
      <div className="grid grid-cols-2 gap-3 max-md:grid-cols-1">
        <Field label="Name" value={name} onChange={setName} />
        <Field label="Address" value={url} placeholder="http://127.0.0.1:11434/v1" onChange={setUrl} />
        <Field label="Key" type="password" value={key} placeholder={keyHint} onChange={setKey} />
        <Field label="Model" value={model} onChange={setModel} />
      </div>
      {result && (
        <span role={result.ok ? 'status' : 'alert'} className={`text-xs ${result.ok ? 'text-slate-500' : 'text-red-500'}`}>
          {result.text}
        </span>
      )}
      <div className="flex flex-wrap items-center gap-2">
        <button
          type="submit"
          disabled={busy || !name.trim() || !url.trim() || !model.trim()}
          className="h-10 rounded-lg bg-indigo-500 px-5 text-sm font-semibold text-slate-50 hover:bg-indigo-400 disabled:opacity-40 max-md:h-11"
        >
          Save
        </button>
        <button type="button" disabled={busy || !url.trim()} onClick={() => void test()} className={secondary}>Test</button>
        <button type="button" onClick={onClose} className={secondary}>Cancel</button>
        {old && (
          <button
            type="button"
            disabled={busy}
            onClick={() => (removing ? void store(() => api.removeApi(old.id)) : setRemoving(true))}
            className="ml-auto h-10 rounded-lg px-3.5 text-sm text-red-500 hover:bg-slate-100 disabled:opacity-40 max-md:h-11"
          >
            {removing ? 'Remove for good' : 'Remove'}
          </button>
        )}
      </div>
    </form>
  );
}

/** Direct connections to OpenAI-compatible APIs. */
export function Apis({ apis, onSaved }: { apis: ApiView[]; onSaved: (s: SettingsView) => void }) {
  /** The id of the open one, or `new`. */
  const [open, setOpen] = useState<string | null>(null);
  const close = () => setOpen(null);
  return (
    <>
      {apis.map((a) =>
        open === a.id ? (
          <ApiForm key={a.id} old={a} onSaved={onSaved} onClose={close} />
        ) : (
          <button
            key={a.id}
            onClick={() => setOpen(a.id)}
            className="flex min-h-14 items-center gap-3 rounded-xl border border-slate-200 bg-white p-4 text-left hover:border-slate-300"
          >
            <span className="flex min-w-0 flex-1 flex-col gap-0.5">
              <span className="truncate text-sm font-semibold text-slate-800">{a.name}</span>
              <span className="truncate text-xs text-slate-500">{`${a.model} · ${a.url}`}</span>
            </span>
            <span className="shrink-0 text-xs text-slate-500">{a.is_local ? 'Public, Private' : 'Public'}</span>
          </button>
        ),
      )}
      {open === 'new' ? (
        <ApiForm onSaved={onSaved} onClose={close} />
      ) : (
        <button onClick={() => setOpen('new')} className={`flex w-fit items-center gap-2 ${secondary}`}>
          <Plus size={16} />
          Add an API
        </button>
      )}
    </>
  );
}
