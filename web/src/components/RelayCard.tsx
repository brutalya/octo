import { useCallback, useEffect, useId, useRef, useState, type ReactNode } from 'react';
import { Confirm, list } from './DeviceControls';
import { Dialog } from './Dialog';
import { Menu } from './NodeCard';
import { Output } from './NodeRun';
import { RelayReach } from './RelayReach';
import { SecretDialog } from './SecretDialog';
import { api, type NodeAction } from '../api/client';
import { btn, card, main } from '../lib/cardStyles';
import { errMsg } from '../lib/format';
import { failure, type NotSignedIn } from '../lib/sshFailure';
import { btn as dialogBtn, input, primary } from '../lib/styles';
import { atWork, useNodeRunsStore } from '../stores/nodeRuns';
import { useNodesStore } from '../stores/nodes';
import type { SshDevice } from '../stores/ssh';
import type { RelayAnswer, ServerRelay } from '../api/types';

type State = { kind: 'loading' } | { kind: 'found'; relay: ServerRelay } | NotSignedIn;
type None = Extract<ServerRelay, { state: 'none' }>;
const code = 'font-mono text-xs';

function Choice({ label, options, value, onPick }: { label: string; options: string[]; value: string; onPick: (v: string) => void }) {
  return (
    <fieldset className="m-0 flex flex-col gap-2 border-0 p-0">
      <legend className="mb-2 p-0 text-sm text-slate-500">{label}</legend>
      <div className="flex w-fit overflow-hidden rounded-lg border border-slate-300">
        {options.map((o) => (
          <label key={o} className={`flex h-9 cursor-pointer items-center px-3.5 text-sm has-focus-visible:underline max-md:h-11 ${value === o ? 'bg-slate-200 text-slate-800' : 'text-slate-500 hover:text-slate-800'}`}>
            <input type="radio" name={label} checked={value === o} onChange={() => onPick(o)} className="sr-only" />
            {o}
          </label>
        ))}
      </div>
    </fieldset>
  );
}

/** Where, how and what will be done on the server, before anything runs. */
function Plan({ relay, name, onGo, onClose }: { relay: None; name: string; onGo: (a: NodeAction) => void; onClose: () => void }) {
  const id = useId();
  const [domain, setDomain] = useState('');
  const [way, setWay] = useState(relay.docker ? 'Docker' : 'Service');
  const [front, setFront] = useState(relay.https && !relay.proxy ? 'Set up by Octo' : 'My proxy');
  const docker = way === 'Docker';
  const https = docker && front === 'Set up by Octo';
  const { proxy } = relay;
  const linger = !docker && relay.service === true;
  const shown = domain.trim() || 'the address';
  return (
    <Dialog title={`Install a relay on ${name}`} onClose={onClose}>
      <form
        className="flex flex-col gap-4"
        onSubmit={(e) => {
          e.preventDefault();
          if (domain.trim()) onGo({ kind: 'relay_install', domain: domain.trim(), docker, https, linger });
        }}
      >
        <div className="flex flex-col gap-2">
          <label htmlFor={id} className="text-sm text-slate-500">Address</label>
          <input id={id} autoFocus autoCapitalize="none" autoCorrect="off" spellCheck={false} placeholder="relay.example.com" value={domain} onChange={(e) => setDomain(e.target.value)} className={`${input} max-md:h-11`} />
        </div>
        {relay.docker && relay.service !== null && <Choice label="Run as" options={['Docker', 'Service']} value={way} onPick={setWay} />}
        {docker && relay.https && <Choice label="HTTPS" options={['My proxy', 'Set up by Octo']} value={front} onPick={setFront} />}
        <div className="flex flex-col gap-2 text-sm text-slate-700">
          <span>Octo will:</span>
          <ul className="m-0 flex list-disc flex-col gap-1.5 pl-5">
            {docker ? (
              <>
                <li>write <span className={code}>docker-compose.yml</span> to <span className={code}>~/octo-relay</span></li>
                <li>start relay {relay.version} with a key of its own</li>
                {https && <li>start Caddy next to it, which gets the certificate</li>}
                {!https && proxy?.network && <li>connect it to the Docker network <span className={code}>{proxy.network}</span> of {proxy.name}</li>}
              </>
            ) : (
              <>
                <li>put octo-server {relay.version} and the relay&apos;s key in <span className={code}>~/.local/share/octo-relay</span></li>
                <li>start it as a user service on <span className={code}>127.0.0.1:7443</span> that runs after reboot{linger && <> (<span className={code}>loginctl enable-linger</span>)</>}</li>
              </>
            )}
          </ul>
          <span className="text-slate-500">SSH settings, users and the firewall stay as they are.</span>
        </div>
        {(https || !docker || !proxy?.network) && (
          <div className="break-words rounded-lg border border-slate-200 bg-slate-50 p-3 text-sm text-slate-700">
            {https ? <>{domain.trim() || 'The address'} must lead to this server, and ports 80 and 443 must be open.</>
              : proxy ? <>{proxy.name} runs in Docker and will not reach the relay {docker ? 'until it is in a Docker network of its own' : 'as a service'}.</>
              : <>HTTPS needs a web server of yours on {name} that forwards {shown} to <span className={code}>127.0.0.1:7443</span>.</>}
          </div>
        )}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={onClose} className={dialogBtn}>Cancel</button>
          <button disabled={!domain.trim()} className={primary}>Install</button>
        </div>
      </form>
    </Dialog>
  );
}

/** The relay on the server `d`, which this device installs, updates and removes. */
export function RelayCard({ d }: { d: SshDevice }) {
  const { host } = d;
  const [seen, setSeen] = useState<{ state: State; after?: number }>({ state: { kind: 'loading' } });
  /** Whether it answers at its address; null while that is not known. */
  const [answers, setAnswers] = useState<boolean | null>(null);
  const [checked, setChecked] = useState(false);
  const [open, setOpen] = useState<'install' | 'secret' | 'remove' | 'log' | 'reach' | null>(null);
  /** The secret the address is checked with. */
  const [reachWith, setReachWith] = useState<string | undefined>(undefined);
  const [log, setLog] = useState<string[] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  /** The code, where the browser gives no clipboard. */
  const [shownCode, setShownCode] = useState<string | null>(null);
  const secret = useRef<string | undefined>(undefined);
  const latest = useRef(0);
  const menu = useRef<HTMLButtonElement>(null);
  const work = useNodeRunsStore((s) => atWork(s.runs[host.id]));
  const lastRun = useNodeRunsStore((s) => s.runs[host.id]?.no);
  /** The window of a run may have found the address to answer meanwhile. */
  const shown = useNodeRunsStore((s) => s.shown === host.id);
  const devices = useNodesStore((s) => s.nodes.length);
  // What was there before a run says nothing about now.
  const state: State = seen.after === lastRun ? seen.state : { kind: 'loading' };
  const byKey = host.auth.kind === 'key';

  const look = useCallback(async () => {
    const mine = ++latest.current;
    const after = useNodeRunsStore.getState().runs[host.id]?.no;
    let next: State;
    try {
      const l = await api.serverRelay(host.id, secret.current);
      next = l.state === 'ok' ? { kind: 'found', relay: l.relay } : failure(l.check, secret.current !== undefined && !byKey, 'The connection was lost');
    } catch (e) {
      next = { kind: 'failed', problem: errMsg(e), access: false };
    }
    if (mine !== latest.current) return;
    if (next.kind === 'secret') secret.current = undefined;
    else setOpen((o) => (o === 'secret' ? null : o));
    setAnswers(null);
    setSeen({ state: next, after });
    if (next.kind !== 'found' || next.relay.state !== 'ours' || !next.relay.running) return;
    const a = await api.serverRelayAsk(host.id, 'check', secret.current).catch(() => null);
    if (mine === latest.current && a?.state === 'checked') setAnswers(a.answers);
  }, [host.id, byKey]);

  useEffect(() => {
    if (work || shown) return;
    void look();
    return () => {
      latest.current += 1;
    };
  }, [look, work, shown, lastRun]);

  const again = () => {
    setProblem(null);
    setSeen({ state: { kind: 'loading' }, after: lastRun });
    void look();
  };
  const run = (a: NodeAction) => {
    setOpen(null);
    setProblem(null);
    setShownCode(null);
    setChecked(false);
    void useNodeRunsStore.getState().start(d, a, secret.current);
  };
  /** Why the server did not answer, or null when it did. */
  const ask = async (what: 'log' | 'code', take: (a: RelayAnswer) => Promise<void> | void): Promise<string | null> => {
    try {
      const a = await api.serverRelayAsk(host.id, what, secret.current);
      if (a.state === what) {
        await take(a);
        return null;
      }
      if (a.state === 'failed') {
        const x = failure(a.check, secret.current !== undefined && !byKey, 'The connection was lost');
        return x.kind === 'failed' ? x.problem : 'The server asks to sign in again';
      }
      return a.state === 'refused' ? a.why : 'The server gave another answer than expected';
    } catch (e) {
      return errMsg(e);
    }
  };
  const showLog = async () => {
    setProblem(null);
    setLog(null);
    setOpen('log');
    const why = await ask('log', (a) => {
      if (a.state === 'log') setLog(a.lines);
    });
    if (why === null) return;
    setOpen((o) => (o === 'log' ? null : o));
    setProblem(why);
  };
  const copy = async () => {
    setShownCode(null);
    setProblem(await ask('code', async (a) => {
      if (a.state !== 'code') return;
      try {
        await navigator.clipboard.writeText(a.code);
      } catch {
        setShownCode(a.code);
      }
    }));
  };

  const relay = state.kind === 'found' ? state.relay : null;
  const has = relay?.state === 'ours' ? relay : null;

  const line = ((): { text: string; tone: string } => {
    const quiet = 'text-slate-500';
    if (work) return { text: 'Octo is at work on this server', tone: quiet };
    if (state.kind === 'loading') return { text: 'Checking the device...', tone: quiet };
    if (state.kind === 'secret') return { text: 'Sign in to see the relay', tone: quiet };
    if (state.kind === 'failed') return { text: `Cannot connect: ${state.problem}`, tone: 'text-red-500' };
    const r = state.relay;
    if (r.state === 'none') return { text: 'Not installed', tone: quiet };
    if (r.state === 'impossible') return { text: `Cannot be installed: ${r.why}`, tone: quiet };
    const version = r.version ?? 'Unknown version';
    if (r.state === 'by_hand') return { text: `${version} · set up by hand${r.update ? ` · ${r.update} is out` : ''}`, tone: quiet };
    if (!r.running) return { text: `${version} · stopped`, tone: 'text-amber-500' };
    if (answers === false) return { text: `${version} · ${r.domain} does not answer`, tone: 'text-amber-500' };
    return { text: `${version} · ${r.domain} · ${r.used ? '' : 'not '}used by this network${checked && !r.update ? ' · up to date' : ''}`, tone: quiet };
  })();

  const buttons = ((): ReactNode => {
    if (work) return <button onClick={() => useNodeRunsStore.getState().show(host.id)} className={btn}>Show</button>;
    if (state.kind === 'secret') return <button onClick={() => setOpen('secret')} className={btn}>Connect</button>;
    if (state.kind === 'failed') return <button onClick={again} className={btn}>Retry</button>;
    if (relay?.state === 'none') return <button onClick={() => setOpen('install')} className={btn}>Install</button>;
    if (!has) return null;
    const lost = has.running && answers === false;
    return (
      <>
        {has.update && <button onClick={() => run({ kind: 'relay_update' })} className={has.running && !lost ? main : btn}>Update to {has.update}</button>}
        {!has.running && <button onClick={() => run({ kind: 'relay_restart' })} className={main}>Start</button>}
        {lost && <button onClick={() => {
          setReachWith(secret.current);
          setOpen('reach');
        }} className={main}>How to connect it</button>}
        <Menu
          label="Relay actions"
          button={menu}
          items={[
            ...(has.running ? [{ label: 'Copy relay code', run: () => void copy() }, { label: 'Restart', run: () => run({ kind: 'relay_restart' }) }] : []),
            { label: 'Show log', run: () => void showLog() },
            {
              label: 'Check for updates',
              run: () => {
                setChecked(true);
                again();
              },
            },
            { label: 'Remove relay...', danger: true, run: () => setOpen('remove') },
          ]}
        />
      </>
    );
  })();

  return (
    <section aria-label="Relay" className={card}>
      <div className="flex flex-wrap items-center gap-3">
        <div className="flex min-w-40 flex-1 flex-col">
          <h2 className="font-semibold text-slate-800">Relay</h2>
          <span role="status" className={`break-words text-sm ${line.tone}`}>{line.text}</span>
        </div>
        {buttons && <div className="flex flex-wrap items-center gap-2">{buttons}</div>}
      </div>
      {problem && <span role="alert" className="break-words text-sm text-red-500">{problem}</span>}
      {shownCode && <span className={`${code} select-all break-all text-slate-800`}>{shownCode}</span>}
      {open === 'remove' && has && (
        <Confirm tone="remove" title={`Remove the relay from ${host.name}?`} yes="Remove" onNo={() => {
          setOpen(null);
          menu.current?.focus();
        }} onYes={() => run({ kind: 'relay_remove' })}>
          <ul className={list}>
            <li>
              {has.used && devices > 1 ? `Your ${devices} devices lose their connection through it. At home they still connect over Wi-Fi.`
                : 'Devices that use it lose their connection through it'}
            </li>
            <li>The relay and its key are deleted, so its relay code stops working for good</li>
          </ul>
        </Confirm>
      )}
      {open === 'install' && relay?.state === 'none' && <Plan relay={relay} name={host.name} onGo={run} onClose={() => setOpen(null)} />}
      {open === 'reach' && (
        <Dialog title={`Connect the relay on ${host.name}`} onClose={() => setOpen(null)}>
          <RelayReach d={d} secret={reachWith} onClose={() => {
            setOpen(null);
            again();
          }} />
        </Dialog>
      )}
      {open === 'log' && (
        <Dialog title={`Log of the relay on ${host.name}`} onClose={() => setOpen(null)}>
          {log ? <Output label="Log" lines={log} /> : <span className="text-sm text-slate-500">Loading</span>}
        </Dialog>
      )}
      {open === 'secret' && state.kind === 'secret' && (
        <SecretDialog
          key={`${state.what}-${String(state.wrong)}`}
          asked={state}
          d={d}
          onSubmit={(v) => {
            secret.current = v;
            void look();
          }}
          onClose={() => setOpen(null)}
        />
      )}
    </section>
  );
}
