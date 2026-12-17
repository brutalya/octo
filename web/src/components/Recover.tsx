import { useRef, useState } from 'react';
import { api, ApiError } from '../api/client';
import { WORDS } from '../lib/bip39';
import { classifyCode, relayFromCode } from '../lib/relay';
import { errMsg } from '../lib/format';

const COUNT = 12;
const box =
  'h-10 w-full min-w-0 rounded-lg border border-slate-200 bg-slate-50 px-2 text-sm text-slate-800 outline-none focus:border-indigo-500';
const input =
  'h-10 w-full min-w-0 rounded-lg border border-slate-200 bg-slate-50 px-3 text-sm text-slate-800 outline-none placeholder:text-slate-400 focus:border-indigo-500';
const primary =
  'flex h-10 shrink-0 items-center justify-center gap-1.5 rounded-lg bg-indigo-500 px-3.5 text-sm font-semibold text-slate-50 hover:bg-indigo-400 disabled:opacity-40';
const card = 'rounded-xl border border-slate-200 bg-white';

type Problem = { title: string; detail: string };

/** Joins this device to its network with the 12 recovery words, through the relay given. */
export function Recover({ relay: known, onJoined }: { relay: string; onJoined: () => void }) {
  const [words, setWords] = useState<string[]>(() => Array<string>(COUNT).fill(''));
  const [relay, setRelay] = useState(known);
  const [looking, setLooking] = useState(false);
  const [failed, setFailed] = useState<Problem | null>(null);
  const stop = useRef<AbortController | null>(null);

  // Several words at once (a paste, or typed with spaces) spread from this box on.
  const put = (at: number, text: string) => {
    const parts = text.toLowerCase().split(/\s+/).filter(Boolean);
    setFailed(null);
    setWords((w) => {
      const next = [...w];
      if (parts.length <= 1) next[at] = parts[0] ?? '';
      else parts.slice(0, COUNT - at).forEach((p, i) => (next[at + i] = p));
      return next;
    });
  };

  const unknown = words.findIndex((w) => w !== '' && !WORDS.has(w));
  const problem: Problem | null =
    unknown >= 0 ? { title: 'These are not 12 recovery words', detail: `Word ${unknown + 1} is not in the word list.` } : failed;
  const ready = words.every((w) => w !== '') && unknown < 0 && classifyCode(relay) === 'relay';

  const go = async () => {
    const ctl = new AbortController();
    stop.current = ctl;
    setLooking(true);
    setFailed(null);
    try {
      await api.recoveryJoin(relayFromCode(relay), words.join(' '), ctl.signal);
      onJoined();
    } catch (e) {
      if (ctl.signal.aborted) return;
      setFailed(
        e instanceof ApiError && e.status === 404
          ? {
              title: 'No device of this network answered',
              detail: 'Check the relay address, or turn on a device of the network (a store counts) and try again.',
            }
          : e instanceof ApiError && e.status === 400 && /recovery phrase/.test(e.message)
            ? { title: 'These are not 12 recovery words', detail: 'A word is wrong or out of order.' }
            : { title: 'Could not get back in', detail: errMsg(e) },
      );
    } finally {
      if (stop.current === ctl) {
        stop.current = null;
        setLooking(false);
      }
    }
  };
  const cancel = () => {
    stop.current?.abort();
    stop.current = null;
    setLooking(false);
  };

  return (
    <>
      <p className="text-sm text-slate-500">Type the 12 words in order, or paste them all into the first box.</p>
      <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
        {words.map((w, i) => (
          <label key={i} className="flex items-center gap-2">
            <span className="w-5 shrink-0 text-right text-xs text-slate-400">{i + 1}</span>
            <input
              aria-label={`Word ${i + 1}`}
              value={w}
              disabled={looking}
              autoCapitalize="none"
              autoComplete="off"
              autoCorrect="off"
              spellCheck={false}
              onChange={(e) => put(i, e.target.value)}
              onPaste={(e) => {
                e.preventDefault();
                put(i, e.clipboardData.getData('text'));
              }}
              className={`${box} ${i === unknown ? 'border-red-500' : ''}`}
            />
          </label>
        ))}
      </div>
      <label className="flex flex-col gap-1.5 text-sm text-slate-500">
        Relay
        <input
          value={relay}
          disabled={looking}
          placeholder="relay.example.com?key=..."
          onChange={(e) => {
            setRelay(e.target.value);
            setFailed(null);
          }}
          className={input}
        />
      </label>
      <p className="-mt-2 text-xs text-slate-500">The relay your network uses. Filled in with the last relay this device knew, if any.</p>
      {looking ? (
        <div className={`${card} flex items-center gap-3 p-3 text-sm text-slate-600`}>
          <span className="min-w-0 flex-1">Looking for a device of your network...</span>
          <button onClick={cancel} className="flex h-8 items-center rounded px-2 text-xs text-slate-500 hover:text-slate-800">
            Cancel
          </button>
        </div>
      ) : (
        <button disabled={!ready} onClick={() => void go()} className={primary}>
          Get back in
        </button>
      )}
      {problem && (
        <div role="alert" className={`${card} flex flex-col gap-1 p-3`}>
          <span className="text-sm font-medium text-red-500">{problem.title}</span>
          <span className="text-sm text-slate-500">{problem.detail}</span>
        </div>
      )}
      <p className="text-xs text-slate-500">This device joins with full access to Private and can manage devices.</p>
    </>
  );
}
