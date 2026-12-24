import { useEffect, useMemo, useRef, useState, type FormEvent } from 'react';
import { SecretDialog } from './SecretDialog';
import { Spinner } from './Spinner';
import { api } from '../api/client';
import { btn, card } from '../lib/cardStyles';
import { errMsg } from '../lib/format';
import { failure, type NotSignedIn } from '../lib/sshFailure';
import { viaOf, type SshDevice } from '../stores/ssh';
import { usePortsStore } from '../stores/ports';
import { portTab, useViewStore } from '../stores/view';
import type { ListeningPort } from '../api/types';

type State = { kind: 'loading' } | { kind: 'done' } | NotSignedIn;
interface Look { state: State; ports?: ListeningPort[] }

async function ask(via: string | null, host: string, key: boolean, secret?: string): Promise<Look> {
  try {
    const l = await api.sshPorts(via, host, secret);
    if (l.state === 'ok') return { state: { kind: 'done' }, ports: l.ports };
    return { state: failure(l.check, secret !== undefined && !key, 'The connection was lost') };
  } catch (e) {
    return { state: { kind: 'failed', problem: errMsg(e), access: false } };
  }
}

/** The ports the server `d` listens on, each to open in a tab. */
export function WebPorts({ d }: { d: SshDevice }) {
  const [found, setFound] = useState<ListeningPort[] | null>(null);
  const [state, setState] = useState<State>({ kind: 'loading' });
  const [asking, setAsking] = useState(false);
  const [other, setOther] = useState('');
  const { from, host } = d;
  const via = viaOf(from);
  const auth = host.auth.kind;
  const latest = useRef(0);

  const { show, look } = useMemo(() => {
    const show = (r: Look) => {
      setState(r.state);
      if (r.ports) setFound(r.ports);
      if (r.state.kind !== 'secret') setAsking(false);
    };
    /** Only the newest answer counts. */
    const look = async (secret?: string) => {
      const mine = ++latest.current;
      const r = await ask(via, host.id, auth === 'key', secret);
      return mine === latest.current ? r : null;
    };
    return { show, look };
  }, [via, host.id, auth]);
  useEffect(() => {
    void look().then((r) => r && show(r));
    return () => {
      latest.current += 1;
    };
  }, [look, show]);

  const again = () => {
    setState({ kind: 'loading' });
    void look().then((r) => r && show(r));
  };
  const open = (port: number) => useViewStore.getState().setTab(portTab(usePortsStore.getState().open(d, port)));
  const typed = /^\d{1,5}$/.test(other) ? Number(other) : 0;
  const valid = typed >= 1 && typed <= 65535;
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (valid) open(typed);
  };

  return (
    <section aria-label="Web ports" className={card}>
      <h2 className="font-semibold text-slate-800">Web ports</h2>
      {found && found.length > 0 && (
        <ul className="flex flex-col divide-y divide-slate-200 border-t border-slate-200">
          {found.map((p) => (
            <li key={p.port} className="flex min-h-12 items-center gap-3 py-1.5">
              <span className="w-14 shrink-0 font-mono text-xs text-slate-800">{p.port}</span>
              <span className="min-w-0 flex-1 truncate text-sm text-slate-500">{p.process}</span>
              <button aria-label={`Open ${p.port} in tab`} onClick={() => open(p.port)} className={btn}>Open in tab</button>
            </li>
          ))}
        </ul>
      )}
      {state.kind === 'loading' && !found && <span className="flex items-center gap-2 text-sm text-slate-500"><Spinner />Looking for ports</span>}
      {state.kind === 'done' && found?.length === 0 && <span className="text-sm text-slate-500">No web ports found</span>}
      {state.kind === 'secret' && (
        <div className="flex items-center gap-3">
          <span className="min-w-0 flex-1 text-sm text-slate-500">Sign in to see the ports</span>
          <button onClick={() => setAsking(true)} className={btn}>Connect</button>
        </div>
      )}
      {state.kind === 'failed' && (
        <div className="flex items-center gap-3">
          <span role="status" className="min-w-0 flex-1 break-words text-sm text-red-500">{state.problem}</span>
          <button onClick={() => again()} className={btn}>Try again</button>
        </div>
      )}
      <form onSubmit={submit} className="flex items-center gap-3 border-t border-slate-200 pt-3">
        <input
          aria-label="Other port"
          placeholder="Other port"
          inputMode="numeric"
          value={other}
          onChange={(e) => setOther(e.target.value.trim())}
          className="h-9 w-32 rounded-lg border border-slate-200 bg-white px-3 text-sm text-slate-800 outline-none placeholder:text-slate-400 focus:border-indigo-500 max-md:h-11"
        />
        <button type="submit" disabled={!valid} className={`${btn} ml-auto disabled:opacity-40`}>Open in tab</button>
      </form>
      {asking && state.kind === 'secret' && (
        <SecretDialog
          key={`${state.what}-${String(state.wrong)}`}
          asked={state}
          d={d}
          onSubmit={(v) => void look(v).then((r) => r && show(r))}
          onClose={() => setAsking(false)}
        />
      )}
    </section>
  );
}
