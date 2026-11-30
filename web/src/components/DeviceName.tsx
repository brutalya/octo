import { useEffect, useId, useRef, useState } from 'react';
import type { FormEvent } from 'react';
import { api } from '../api/client';
import { errMsg } from '../lib/format';
import { nameError } from '../lib/deviceName';

/**
 * One text field and a Save button. Enter submits. `onSave` gets the trimmed name; a
 * rejection is shown under the field.
 */
export function NameForm({
  initial, label, submit, onSave, onlyWhenChanged, autoFocus,
}: {
  initial: string;
  label: string;
  submit: string;
  onSave: (name: string) => Promise<void>;
  /** Show the button only once the text differs from `initial`. */
  onlyWhenChanged?: boolean;
  autoFocus?: boolean;
}) {
  const [value, setValue] = useState(initial);
  const [tried, setTried] = useState(false);
  const [failure, setFailure] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const errId = useId();

  useEffect(() => {
    if (autoFocus) field.current?.select();
  }, [autoFocus]);

  const invalid = nameError(value);
  const shown = failure ?? (value.trim() === '' ? (tried ? invalid : null) : invalid);
  const changed = value.trim() !== initial;

  const send = async (e: FormEvent) => {
    e.preventDefault();
    setTried(true);
    if (invalid || busy) return;
    if (onlyWhenChanged && !changed) return;
    setBusy(true);
    try {
      await onSave(value.trim());
      setFailure(null);
    } catch (err) {
      setFailure(errMsg(err));
    } finally {
      setBusy(false);
    }
  };

  return (
    <form onSubmit={(e) => void send(e)} className="flex flex-col gap-2" noValidate>
      <div className="flex gap-2">
        <input
          ref={field}
          aria-label={label}
          aria-invalid={shown ? true : undefined}
          aria-describedby={shown ? errId : undefined}
          autoComplete="off"
          spellCheck={false}
          value={value}
          onChange={(e) => {
            setValue(e.target.value);
            setFailure(null);
          }}
          className="h-11 w-full min-w-0 flex-1 rounded-lg border border-slate-200 bg-slate-50 px-3 text-base text-slate-800 outline-none placeholder:text-slate-400 focus:border-indigo-500 md:h-10 md:text-sm"
        />
        {(!onlyWhenChanged || changed) && (
          <button
            type="submit"
            aria-label={submit}
            disabled={busy || (value.trim() !== '' && invalid !== null)}
            className="flex h-11 shrink-0 items-center justify-center rounded-lg bg-indigo-500 px-4 text-sm font-semibold text-slate-50 hover:bg-indigo-400 disabled:opacity-40 md:h-10"
          >
            Save
          </button>
        )}
      </div>
      {shown && (
        <p id={errId} role="alert" className="text-sm text-red-500">
          {shown}
        </p>
      )}
    </form>
  );
}

/** Asks for this device's name as long as the user has not chosen one. */
export function NamePrompt() {
  const [suggested, setSuggested] = useState<string | null>(null);
  const title = useId();

  useEffect(() => {
    let alive = true;
    api.settings().then((s) => {
      if (alive && s.node_name === null) setSuggested(s.suggested_name);
    }).catch(() => {});
    return () => {
      alive = false;
    };
  }, []);

  if (suggested === null) return null;
  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-slate-900/20 p-4 backdrop-blur-sm">
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby={title}
        className="flex w-full max-w-sm flex-col gap-5 rounded-2xl border border-slate-200 bg-white p-6 shadow-xl"
      >
        <h2 id={title} className="text-xl font-semibold text-slate-800">
          Name this device
        </h2>
        <NameForm
          initial={suggested}
          label="Device name"
          submit="Save"
          autoFocus
          onSave={async (n) => {
            await api.patchSettings({ node_name: n });
            setSuggested(null);
          }}
        />
      </div>
    </div>
  );
}
