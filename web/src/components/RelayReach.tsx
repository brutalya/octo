import { useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { Check, Copy } from 'lucide-react';
import { Spinner } from './Spinner';
import { api } from '../api/client';
import { errMsg } from '../lib/format';
import { btn, primary } from '../lib/styles';
import { useViewStore } from '../stores/view';
import type { SshDevice } from '../stores/ssh';
import type { ServerRelay } from '../api/types';

type Ours = Extract<ServerRelay, { state: 'ours' }>;
const code = 'font-mono text-xs break-all';

/** What has to be set so that the relay answers at its address. */
function Forward({ relay, host }: { relay: Ours; host: string }) {
  const { proxy, network } = relay;
  if (relay.https) return <>{relay.domain} must lead to this server, and ports 80 and 443 must be open. The certificate can take a minute.</>;
  // It has a loopback of its own.
  if (!network && proxy) {
    return (
      <>
        {proxy.name} runs in Docker and cannot reach the relay, which listens on <span className={code}>127.0.0.1:7443</span> of the server only.{' '}
        {proxy.network ? 'Remove the relay and install it again in Docker: it then joins the network of the proxy.'
          : 'Give the proxy a Docker network of its own, then remove the relay and install it again in Docker.'}
      </>
    );
  }
  return (
    <div className="flex flex-col gap-2">
      <span>{network ? `In ${proxy?.name ?? `the proxy in the Docker network ${network}`} add a proxy host:` : `In the web server on ${host} forward:`}</span>
      <dl className="m-0 grid grid-cols-[7rem_1fr] gap-y-1">
        <dt className="text-slate-500">Domain</dt><dd className={`m-0 ${code}`}>{relay.domain}</dd>
        <dt className="text-slate-500">Forward to</dt><dd className={`m-0 ${code}`}>{network ? 'http://octo-relay:7443' : 'http://127.0.0.1:7443'}</dd>
        <dt className="text-slate-500">WebSockets</dt><dd className="m-0">on</dd>
        <dt className="text-slate-500">SSL</dt><dd className="m-0">on</dd>
      </dl>
    </div>
  );
}

type Seen = { relay: Ours; answers: boolean } | { problem: string };

/** Whether the relay on `d` answers at its address: its code when it does, what is missing when not. */
export function RelayReach({ d, secret, onClose }: { d: SshDevice; secret?: string; onClose: () => void }) {
  const [seen, setSeen] = useState<Seen | null>(null);
  const [joined, setJoined] = useState(true);
  const [copied, setCopied] = useState(false);
  const [problem, setProblem] = useState<string | null>(null);
  const latest = useRef(0);
  const { id, name } = d.host;

  const check = useCallback(async () => {
    const mine = ++latest.current;
    const ask = async (): Promise<Seen> => {
      try {
        const [l, c, n] = await Promise.all([api.serverRelay(id, secret), api.serverRelayAsk(id, 'check', secret), api.network()]);
        if (mine === latest.current) setJoined(n.joined);
        if (l.state === 'ok' && l.relay.state === 'ours' && c.state === 'checked') return { relay: l.relay, answers: c.answers };
        return { problem: c.state === 'refused' ? c.why : 'The server gave another answer than expected' };
      } catch (e) {
        return { problem: errMsg(e) };
      }
    };
    const next = await ask();
    if (mine === latest.current) setSeen(next);
  }, [id, secret]);
  useEffect(() => {
    void check();
    return () => {
      latest.current += 1;
    };
  }, [check]);

  const withCode = async (take: (code: string) => unknown) => {
    setProblem(null);
    try {
      const a = await api.serverRelayAsk(id, 'code', secret);
      if (a.state === 'code') await take(a.code);
      else setProblem(a.state === 'refused' ? a.why : 'The server gave another answer than expected');
    } catch (e) {
      setProblem(errMsg(e));
    }
  };

  const row = 'flex items-center gap-2.5 text-sm text-slate-800';
  const mark = 'flex w-4 shrink-0 justify-center';
  const relay = seen && 'relay' in seen ? seen.relay : null;
  const answers = seen !== null && 'relay' in seen && seen.answers;
  let line: ReactNode;
  if (!seen) line = <><span className={mark}><Spinner /></span>Checking the address</>;
  else if (!relay) line = <span className="break-words text-red-500">{'problem' in seen && seen.problem}</span>;
  else if (answers) line = <><span className={mark}><Check size={16} className="text-emerald-500" /></span>{relay.domain} answers</>;
  else line = <><span className={mark}><span aria-hidden="true" className="h-2 w-2 rounded-full bg-amber-500" /></span>Nothing answers at {relay.domain} yet</>;
  return (
    <>
      <p role="status" className={`m-0 ${row}`}>{line}</p>
      {relay && !answers && <div className="rounded-lg border border-slate-200 bg-slate-50 p-3 text-sm text-slate-700"><Forward relay={relay} host={name} /></div>}
      {relay && answers && (
        <div className="flex flex-col gap-2 text-sm">
          <span className="text-slate-500">Relay code</span>
          <div className="flex items-center gap-2 rounded-lg border border-slate-200 bg-slate-50 py-1 pl-3 pr-1">
            <span className="min-w-0 flex-1 truncate font-mono text-xs text-slate-800">wss://{relay.domain}/relay?key=••••••••</span>
            <button
              aria-label="Copy relay code"
              onClick={() => void withCode(async (c) => {
                await navigator.clipboard.writeText(c);
                setCopied(true);
              })}
              className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg text-slate-700 hover:bg-slate-100 max-md:h-11 max-md:w-11"
            >
              {copied ? <Check size={16} /> : <Copy size={16} />}
            </button>
          </div>
        </div>
      )}
      {problem && <span role="alert" className="break-words text-sm text-red-500">{problem}</span>}
      <div className="flex justify-end gap-2">
        <button onClick={onClose} className={btn}>Close</button>
        {seen && !answers && (
          <button
            onClick={() => {
              setSeen(null);
              void check();
            }}
            className={primary}
          >
            Check again
          </button>
        )}
        {answers && !joined && (
          <button
            onClick={() => void withCode((c) => {
              onClose();
              useViewStore.getState().openCreate(c);
            })}
            className={primary}
          >
            Create a network
          </button>
        )}
      </div>
    </>
  );
}
