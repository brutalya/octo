import { useEffect, useRef, useState, type FormEvent } from 'react';
import { ArrowDown, ArrowLeft, ArrowRight, ArrowUp } from 'lucide-react';
import { Dialog } from './Dialog';
import { Spinner } from './Spinner';
import { SshForm } from './SshForm';
import { btn, input, primary } from '../lib/styles';
import { arrow, NO_MODS, typed, type Arrow, type Mods } from '../lib/termKeys';
import { screenOf } from '../lib/termScreen';
import { useIsPhone } from '../lib/viewport';
import { useSshStore, type SshDevice } from '../stores/ssh';
import { useTerminalsStore, type Term, type TerminalState } from '../stores/terminals';
import type { TerminalSize } from '../api/client';

const store = useTerminalsStore.getState;

/** A terminal on the server `d`: its screen, the keys a phone lacks, and how it is connected. */
export default function TerminalView({ term, d }: { term: Term; d: SshDevice }) {
  const { key, state } = term;
  const phone = useIsPhone();
  const touch = phone || /Android/.test(navigator.userAgent);
  const box = useRef<HTMLDivElement>(null);
  const [size, setSize] = useState<TerminalSize | null>(null);
  const [mods, setMods] = useState<Mods>(NO_MODS);
  const [editing, setEditing] = useState(false);

  const held = useRef(mods);
  useEffect(() => {
    held.current = mods;
  });
  useEffect(() => {
    if (!box.current) return;
    const s = screenOf(key);
    s.mount(box.current);
    s.onData = (data) => {
      store().type(key, typed(data, held.current));
      if (held.current !== NO_MODS) setMods(NO_MODS);
    };
    const leave = store().attach(key, s, s.fit());
    const sizes = new ResizeObserver(() => {
      const now = s.fit();
      setSize(now);
      store().resize(key, now);
    });
    sizes.observe(box.current);
    return () => {
      sizes.disconnect();
      leave();
      s.unmount();
    };
  }, [key]);

  // On a phone this would open the keyboard before the user asks for it.
  useEffect(() => {
    if (!touch && state.kind === 'open') screenOf(key).focus();
  }, [key, touch, state.kind]);

  const press = (data: string) => {
    store().type(key, data);
    setMods(NO_MODS);
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="min-h-0 flex-1 overflow-hidden px-4 pt-3 max-md:px-2 max-md:pt-2">
        <div ref={box} className="h-full" />
      </div>
      {touch && (
        <Keys mods={mods} onMods={setMods} onPress={press} onArrow={(a) => press(arrow(a, mods, screenOf(key).application()))} />
      )}
      <Status term={term} d={d} size={size} onEdit={() => setEditing(true)} />
      {state.kind === 'secret' && <Secret key={`${state.what}-${String(state.wrong)}`} asked={state} d={d} term={key} />}
      {editing && (
        <SshForm
          title={`SSH access to ${d.host.name}`}
          edit={d}
          onClose={() => {
            setEditing(false);
            void useSshStore.getState().loadFrom(d.from);
          }}
          onSaved={() => {
            setEditing(false);
            void store().connect(key);
          }}
        />
      )}
    </div>
  );
}

const small = 'shrink-0 rounded-md border border-slate-300 px-2.5 py-1 text-xs text-slate-700 hover:bg-slate-100 max-md:min-h-11 max-md:px-3.5 max-md:text-sm';

function describe(s: TerminalState, d: SshDevice): string {
  switch (s.kind) {
    case 'connecting':
    case 'secret':
      return `Connecting to ${d.host.name}`;
    case 'open':
      return `Connected from ${d.from.name}`;
    case 'taken':
      return 'Open in another window';
    case 'failed':
      return s.problem;
    case 'ended':
      return s.end.reason === 'lost' ? 'Connection lost' : s.end.code ? `Exited with code ${s.end.code}` : 'Exited';
  }
}

function Status({ term, d, size, onEdit }: { term: Term; d: SshDevice; size: TerminalSize | null; onEdit: () => void }) {
  const s = term.state;
  return (
    <div className="flex min-h-7 shrink-0 items-center gap-2 border-t border-slate-200 bg-white px-3.5 py-1 text-xs text-slate-500">
      {s.kind === 'connecting' ? (
        <Spinner />
      ) : (
        <span aria-hidden="true" className={`h-1.5 w-1.5 shrink-0 rounded-full ${s.kind === 'open' ? 'bg-emerald-500' : 'bg-slate-300'}`} />
      )}
      <span role="status" className={`min-w-0 break-words ${s.kind === 'failed' ? 'text-red-500' : ''}`}>{describe(s, d)}</span>
      {s.kind === 'taken' && <button onClick={() => store().take(term.key)} className={small}>Use here</button>}
      {s.kind === 'failed' && s.access && <button onClick={onEdit} className={small}>Edit SSH access</button>}
      {(s.kind === 'failed' || s.kind === 'ended') && (
        <button onClick={() => void store().connect(term.key)} className={small}>Reconnect</button>
      )}
      {s.kind === 'open' && size && <span className="ml-auto shrink-0 font-mono">{size.cols}×{size.rows}</span>}
    </div>
  );
}

function Secret({ asked, d, term }: { asked: Extract<TerminalState, { kind: 'secret' }>; d: SshDevice; term: string }) {
  const [value, setValue] = useState('');
  const phrase = asked.what === 'passphrase';
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (value) void store().connect(term, value);
  };
  return (
    <Dialog title={phrase ? 'Passphrase for the key' : `Password for ${d.host.user}@${d.host.name}`} onClose={() => store().dismiss(term)}>
      <form onSubmit={submit} className="flex flex-col gap-4">
        <label className="flex min-w-0 flex-col gap-1.5">
          <span className="text-xs text-slate-500">{phrase ? 'Passphrase' : 'Password'}</span>
          <input
            type="password"
            autoFocus
            autoComplete="off"
            value={value}
            onChange={(e) => setValue(e.target.value)}
            className={`${input} max-md:h-12 max-md:text-base`}
          />
        </label>
        {asked.wrong && (
          <p role="alert" className="text-sm text-red-500">
            {phrase ? 'This passphrase does not open the key' : 'The server did not accept this password'}
          </p>
        )}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={() => store().dismiss(term)} className={`${btn} max-md:h-12`}>Cancel</button>
          <button type="submit" disabled={value === ''} className={`${primary} max-md:h-12`}>Connect</button>
        </div>
      </form>
    </Dialog>
  );
}

const ARROWS: [Arrow, string, typeof ArrowUp][] = [
  ['left', 'Left', ArrowLeft], ['up', 'Up', ArrowUp], ['down', 'Down', ArrowDown], ['right', 'Right', ArrowRight],
];

/** Keys a phone's keyboard does not have. Ctrl and Alt hold for the next key. */
function Keys({ mods, onMods, onPress, onArrow }: {
  mods: Mods; onMods: (m: Mods) => void; onPress: (data: string) => void; onArrow: (a: Arrow) => void;
}) {
  const cap = (on = false) =>
    `flex h-10 min-w-0 flex-1 items-center justify-center rounded-lg border font-mono text-xs ${
      on ? 'border-indigo-500 text-indigo-500' : 'border-slate-200 text-slate-800 active:bg-slate-200'
    }`;
  return (
    // The keyboard stays: a press must not take the focus from the terminal.
    <div role="toolbar" aria-label="Terminal keys" onMouseDown={(e) => e.preventDefault()} className="flex shrink-0 gap-1 border-t border-slate-200 bg-white p-1.5">
      <button onClick={() => onPress(typed('\x1b', mods))} className={cap()}>Esc</button>
      <button onClick={() => onPress(typed('\t', mods))} className={cap()}>Tab</button>
      <button aria-pressed={mods.ctrl} onClick={() => onMods({ ...mods, ctrl: !mods.ctrl })} className={cap(mods.ctrl)}>Ctrl</button>
      <button aria-pressed={mods.alt} onClick={() => onMods({ ...mods, alt: !mods.alt })} className={cap(mods.alt)}>Alt</button>
      {ARROWS.map(([a, label, Icon]) => (
        <button key={a} aria-label={label} onClick={() => onArrow(a)} className={cap()}><Icon size={14} /></button>
      ))}
      {['|', '~', '/'].map((c) => (
        <button key={c} onClick={() => onPress(typed(c, mods))} className={cap()}>{c}</button>
      ))}
    </div>
  );
}
