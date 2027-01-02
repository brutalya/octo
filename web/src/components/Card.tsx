import { useState, type ReactNode } from 'react';
import { errMsg } from '../lib/format';
import { btn } from '../lib/cardStyles';

export function Dot({ on }: { on: boolean }) {
  return <span aria-hidden="true" className={`h-1.5 w-1.5 shrink-0 rounded-full ${on ? 'bg-emerald-500' : 'bg-slate-300'}`} />;
}

export function Row({ label, children, action }: { label: string; children: ReactNode; action?: ReactNode }) {
  return (
    <div className="flex min-h-9 items-center gap-3">
      <span className="w-32 shrink-0 text-sm text-slate-500 max-md:w-24">{label}</span>
      <span className="flex min-w-0 flex-1 items-center gap-1.5 text-sm text-slate-800">{children}</span>
      {action}
    </div>
  );
}

/** Removal asks first, in place. */
export function RemoveButton({ label, question, onRemove, disabled = false }: { label: string; question: string; onRemove: () => Promise<void>; disabled?: boolean }) {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!asking) {
    return (
      <button disabled={disabled} onClick={() => setAsking(true)} className="flex h-9 w-fit items-center rounded-lg border border-slate-300 px-3.5 text-sm text-red-500 hover:bg-slate-100 disabled:opacity-40 max-md:h-11">
        {label}
      </button>
    );
  }
  return (
    <div className="flex flex-col gap-3 rounded-xl border border-red-400 bg-white p-4">
      <span className="text-sm text-slate-800">{question}</span>
      {error && <span role="alert" className="text-sm text-red-500">{error}</span>}
      <div className="flex justify-end gap-2">
        <button autoFocus onClick={() => setAsking(false)} className={btn}>Cancel</button>
        <button
          disabled={busy || disabled}
          onClick={() => {
            setBusy(true);
            onRemove().catch((e: unknown) => {
              setError(errMsg(e));
              setBusy(false);
            });
          }}
          className="flex h-9 items-center rounded-lg bg-red-500 px-3.5 text-sm font-semibold text-white hover:bg-red-400 disabled:opacity-40 max-md:h-11"
        >
          Remove
        </button>
      </div>
    </div>
  );
}
