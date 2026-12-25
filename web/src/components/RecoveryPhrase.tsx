import { useEffect, useRef, useState } from 'react';
import { Copy, KeyRound } from 'lucide-react';
import { useBack } from '../lib/back';
import { api } from '../api/client';
import type { NodeInfo } from '../api/types';
import type { PhraseMade } from '../api/client';
import { errMsg } from '../lib/format';
import { Confirm } from './DeviceControls';

const btn =
  'flex h-10 shrink-0 items-center justify-center gap-1.5 rounded-lg border border-slate-300 px-3.5 text-sm text-slate-700 hover:bg-slate-100 disabled:opacity-40';
const primary =
  'flex h-10 shrink-0 items-center justify-center gap-1.5 rounded-lg bg-indigo-500 px-3.5 text-sm font-semibold text-slate-50 hover:bg-indigo-400 disabled:opacity-40';
const card = 'flex flex-col gap-3 rounded-xl border border-slate-200 bg-white p-4';
const title = 'text-sm font-medium text-slate-800';
const note = 'text-xs leading-relaxed text-slate-500';
const why = 'Gets you back in if every device is lost.';

type Step =
  | { kind: 'idle' }
  | { kind: 'ask' }
  | { kind: 'words'; words: string[]; replace: boolean }
  | { kind: 'check'; words: string[]; replace: boolean; at: number[] };

/** Three different word positions (0-based, in order) to type back. */
function pick(): number[] {
  const all = Array.from({ length: 12 }, (_, i) => i);
  for (let i = all.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1));
    [all[i], all[j]] = [all[j], all[i]];
  }
  return all.slice(0, 3).sort((a, b) => a - b);
}

/** Only makes the network's first phrase, from words already asked for: a step of something else
 * that needs one. */
type Create = { words: string[]; onEnd: (saved: boolean) => void };

/** The network's recovery phrase: made in two steps (write the words down, type three back),
 * saved only then; replaced the same way. For a device with full access to Private. */
export function RecoveryPhrase({ nodes, selfName, create }: { nodes: NodeInfo[]; selfName: string; create?: Create }) {
  // `made`: the network's phrase (who, when); `held`: whether this device has its key.
  const [state, setState] = useState<{ made: PhraseMade | null; held: boolean } | undefined>(undefined);
  const [step, setStep] = useState<Step>(create ? { kind: 'words', words: create.words, replace: false } : { kind: 'idle' });
  // As the buttons: from typing back to the words, from the words out.
  useBack(step.kind === 'words' || step.kind === 'check', () => {
    setStep({ kind: 'idle' });
    create?.onEnd(false);
  });
  useBack(step.kind === 'check', () => {
    if (step.kind === 'check') setStep({ kind: 'words', words: step.words, replace: step.replace });
  });
  const [typed, setTyped] = useState<string[]>(['', '', '']);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const drafting = useRef(false);

  const load = () =>
    api
      .recovery()
      .then((r) => setState({ made: r.made ?? r.key, held: r.key !== null }))
      .catch(() => setState(undefined));
  useEffect(() => {
    void load();
  }, []);

  // One request for words at a time: the server keeps only the last, so words from an earlier
  // answer arriving late could never be saved.
  const start = async (replace: boolean) => {
    if (drafting.current) return;
    drafting.current = true;
    setBusy(true);
    setError(null);
    try {
      setStep({ kind: 'words', words: await api.draftPhrase(), replace });
    } catch (e) {
      setStep({ kind: 'idle' });
      setError(errMsg(e));
    } finally {
      drafting.current = false;
      setBusy(false);
    }
  };
  const save = async (words: string[], replace: boolean) => {
    setBusy(true);
    try {
      await api.savePhrase(words.join(' '), replace);
      setError(null);
      setStep({ kind: 'idle' });
      create?.onEnd(true);
      await load();
    } catch (e) {
      setError(errMsg(e));
    } finally {
      setBusy(false);
    }
  };

  const cancel = () => {
    setStep({ kind: 'idle' });
    create?.onEnd(false);
  };

  // Unknown (not loaded or refused): nothing to show.
  if (state === undefined && !create) return null;
  const { made, held } = state ?? { made: null, held: false };
  const errorLine = error && <span className="text-sm text-red-500">{error}</span>;

  if (step.kind === 'words') {
    return (
      <div className={card}>
        <span className={title}>Write these words down</span>
        <span className={note}>
          On paper, in this order. Anyone with them can get into your Private. Octo will not show them again.
        </span>
        <ol aria-label="Recovery phrase" className="m-0 grid list-none grid-cols-2 gap-2 p-0 sm:grid-cols-4">
          {step.words.map((w, i) => (
            <li key={i} className="flex items-baseline gap-2 rounded-lg bg-slate-50 px-3 py-2 font-mono text-sm text-slate-800">
              <span className="w-5 text-right text-xs text-slate-500">{i + 1}</span>
              <span>{w}</span>
            </li>
          ))}
        </ol>
        <div className="flex flex-wrap items-center gap-2">
          <button onClick={() => void navigator.clipboard?.writeText(step.words.join(' ')).catch(() => undefined)} className={btn}>
            <Copy size={14} />
            Copy
          </button>
          <span className="ml-auto flex gap-2">
            <button onClick={cancel} className={btn}>
              Cancel
            </button>
            <button
              onClick={() => {
                setTyped(['', '', '']);
                setStep({ kind: 'check', words: step.words, replace: step.replace, at: pick() });
              }}
              className={primary}
            >
              I wrote them down
            </button>
          </span>
        </div>
        {errorLine}
      </div>
    );
  }

  if (step.kind === 'check') {
    const wrong = step.at.filter((p, i) => typed[i].trim() !== '' && typed[i].trim().toLowerCase() !== step.words[p]);
    const ok = step.at.every((p, i) => typed[i].trim().toLowerCase() === step.words[p]);
    return (
      <div className={card}>
        <span className={title}>Type words {step.at.map((p) => p + 1).join(', ').replace(/, (\d+)$/, ' and $1')}</span>
        <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
          {step.at.map((p, i) => (
            <label key={p} className="flex flex-col gap-1 text-xs text-slate-500">
              Word {p + 1}
              <input
                aria-label={`Word ${p + 1}`}
                value={typed[i]}
                autoComplete="off"
                spellCheck={false}
                onChange={(e) => setTyped((t) => t.map((v, j) => (j === i ? e.target.value : v)))}
                className="h-10 rounded-lg border border-slate-200 bg-slate-50 px-3 font-mono text-sm text-slate-800 outline-none focus:border-indigo-500"
              />
            </label>
          ))}
        </div>
        {wrong.map((p) => (
          <span key={p} className="text-xs text-red-500">
            Word {p + 1} does not match.
          </span>
        ))}
        <div className="flex flex-wrap justify-end gap-2">
          <button onClick={() => setStep({ kind: 'words', words: step.words, replace: step.replace })} className={btn}>
            Show words again
          </button>
          <button disabled={!ok || busy} onClick={() => void save(step.words, step.replace)} className={primary}>
            Save phrase
          </button>
        </div>
        {errorLine}
      </div>
    );
  }

  if (create) return errorLine || null;

  if (step.kind === 'ask') {
    return (
      <Confirm
        tone="private"
        title="Replace the recovery phrase?"
        yes="Replace"
        onNo={() => setStep({ kind: 'idle' })}
        onYes={() => void start(true)}
      >
        <span className="text-[13px] leading-relaxed text-slate-700">
          The old words stop working on every device that is online now. Copies on a store sealed under the old words
          can no longer be restored, so restore a lost device first.
        </span>
      </Confirm>
    );
  }

  const maker = made && (nodes.find((n) => n.node_id === made.by && !n.is_self)?.name ?? selfName);
  const date = made && new Date(made.ts).toLocaleDateString('en-GB', { day: 'numeric', month: 'short' });
  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-center gap-3 rounded-xl border border-slate-200 bg-white px-4 py-3.5">
        <KeyRound size={18} className="shrink-0 text-violet-300" />
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className={title}>Recovery phrase</span>
          <span className={note}>
            {made ? `Made ${date} on ${maker}. ${why}` : '12 words that get you back in if every device is lost.'}
          </span>
        </span>
        {/* A phrase made elsewhere is replaced only once its key is here. */}
        {(held || !made) && (
          <button
            disabled={busy}
            onClick={() => (held ? setStep({ kind: 'ask' }) : void start(false))}
            className={btn}
          >
            {held ? 'Replace...' : 'Create...'}
          </button>
        )}
      </div>
      {errorLine}
    </div>
  );
}
