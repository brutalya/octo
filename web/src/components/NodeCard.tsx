import { useCallback, useEffect, useRef, useState, type ReactNode, type RefObject } from 'react';
import { MoreHorizontal } from 'lucide-react';
import { Confirm, list } from './DeviceControls';
import { Dialog } from './Dialog';
import { Output } from './NodeRun';
import { SecretDialog } from './SecretDialog';
import { SshForm } from './SshForm';
import { api, type NodeAction } from '../api/client';
import { btn, card } from '../lib/cardStyles';
import { errMsg } from '../lib/format';
import { failure, type NotSignedIn } from '../lib/sshFailure';
import { btn as dialogBtn, primary } from '../lib/styles';
import { useClickOutside } from '../lib/useClickOutside';
import { atWork, useNodeRunsStore } from '../stores/nodeRuns';
import { useNodesStore } from '../stores/nodes';
import { useSshStore, type SshDevice } from '../stores/ssh';
import { usePortsStore } from '../stores/ports';
import { portTab, useViewStore } from '../stores/view';
import type { NodeAnswer, NodeInfo, PrivateLevel, ServerNode } from '../api/types';

type State = { kind: 'loading' } | { kind: 'found'; node: ServerNode } | NotSignedIn;
/** `after`: the last run there when the server was asked. */
type Seen = { state: State; after?: number };
type Joining = Extract<NodeAction, { name: string }>['kind'];

const main = 'flex h-9 shrink-0 items-center justify-center rounded-lg bg-indigo-500 px-3.5 text-sm font-semibold text-slate-50 hover:bg-indigo-400 max-md:h-11';
const item = 'flex h-10 items-center rounded-lg px-3 text-left text-sm max-md:h-11';
const code = 'font-mono text-xs';

const LEVELS: { level: PrivateLevel; label: string }[] = [
  { level: 'none', label: 'None' },
  { level: 'stores', label: 'Stores copies' },
  { level: 'full', label: 'Full' },
];

/** What will be done on the server, before anything runs. */
function Plan({ what, node, name, onGo, onClose }: {
  what: Joining;
  node: ServerNode;
  name: string;
  onGo: (a: NodeAction) => void;
  onClose: () => void;
}) {
  const [level, setLevel] = useState<PrivateLevel>('stores');
  const self = useNodesStore((s) => s.nodes.find((n) => n.is_self)?.name) ?? 'this device';
  const linger = node.state === 'none' && node.linger;
  const other = node.state === 'running' && node.network.kind === 'other' ? node.network.relay_host : null;
  const [title, go] = {
    install: [`Install Octo node on ${name}`, 'Install'],
    add: [`Add ${name} to this network`, 'Add'],
    move: [`Move ${name} to this network`, 'Move'],
  }[what];
  return (
    <Dialog title={title} onClose={onClose}>
      <div className="flex flex-col gap-2 text-sm text-slate-700">
        <span>Octo will:</span>
        <ul className="m-0 flex list-disc flex-col gap-1.5 pl-5">
          {what === 'install' && node.state === 'none' && (
            <>
              <li>put octo-server {node.version} in <span className={code}>~/.local/bin</span>, data in <span className={code}>~/.local/share/octo-node</span></li>
              <li>start it as a user service that runs after reboot{linger && <> (<span className={code}>loginctl enable-linger</span>)</>}</li>
            </>
          )}
          {what === 'move' && <li>take it out of the network it is in{other && <> (<span className="break-all">{other}</span>)</>}</li>}
          <li>add it to this network as <b className="break-words text-slate-800">{name}</b></li>
          <li>let <b className="break-words text-slate-800">{self}</b> run agents on it</li>
          {level === 'full' && (
            <>
              <li>let it see Private chats and files on all your devices</li>
              <li>give it the Private key</li>
              <li>let it add, remove and trust devices</li>
            </>
          )}
        </ul>
        {what === 'install' && <span className="text-slate-500">SSH settings, users and the firewall stay as they are.</span>}
      </div>
      <fieldset className="m-0 flex flex-col gap-2 border-0 p-0">
        <legend className="mb-2 p-0 text-sm text-slate-500">Private on this device</legend>
        <div className="flex w-fit overflow-hidden rounded-lg border border-slate-300">
          {LEVELS.map((l) => (
            <label
              key={l.level}
              className={`flex h-9 cursor-pointer items-center px-3.5 text-sm has-focus-visible:underline max-md:h-11 ${level === l.level ? 'bg-slate-200 text-slate-800' : 'text-slate-500 hover:text-slate-800'}`}
            >
              <input type="radio" name="private" checked={level === l.level} onChange={() => setLevel(l.level)} className="sr-only" />
              {l.label}
            </label>
          ))}
        </div>
      </fieldset>
      <div className="flex justify-end gap-2">
        <button onClick={onClose} className={dialogBtn}>Cancel</button>
        <button onClick={() => onGo(what === 'install' ? { kind: what, name, private: level, linger } : { kind: what, name, private: level })} className={primary}>{go}</button>
      </div>
    </Dialog>
  );
}

/** `button`: gets the focus back when the menu, or what it opened, closes. */
function Menu({ button, items }: { button: RefObject<HTMLButtonElement | null>; items: { label: string; danger?: boolean; run: () => void }[] }) {
  const ref = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const close = useCallback(() => {
    if (ref.current?.contains(document.activeElement)) button.current?.focus();
    setOpen(false);
  }, [button]);
  useClickOutside(ref, open, close);
  return (
    <div ref={ref} className="relative">
      <button ref={button} aria-label="Node actions" aria-haspopup="menu" aria-expanded={open} onClick={() => setOpen(!open)} className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border border-slate-300 text-slate-700 hover:bg-slate-100 max-md:h-11 max-md:w-11">
        <MoreHorizontal size={16} />
      </button>
      {open && (
        <div role="menu" aria-label="Node actions" className="absolute right-0 top-full z-20 mt-1 flex w-52 flex-col rounded-xl border border-slate-200 bg-white p-1 shadow-lg">
          {items.map((i) => (
            <button
              key={i.label}
              role="menuitem"
              onClick={() => {
                close();
                i.run();
              }}
              className={`${item} ${i.danger ? 'text-red-400 hover:bg-red-50' : 'text-slate-800 hover:bg-slate-100'}`}
            >
              {i.label}
            </button>
          ))}
        </div>
      )}
    </div>
  );
}

/** The Octo node on the server `d`, which this device installs, updates and removes. `member`: the device it is here. */
export function NodeCard({ d, member }: { d: SshDevice; member?: NodeInfo }) {
  const { host } = d;
  const [seen, setSeen] = useState<Seen>({ state: { kind: 'loading' } });
  const [guest, setGuest] = useState(false);
  /** The user asked whether there is an update. */
  const [checked, setChecked] = useState(false);
  const [open, setOpen] = useState<Joining | 'secret' | 'edit' | 'remove' | 'log' | null>(null);
  const [log, setLog] = useState<string[] | null>(null);
  const [problem, setProblem] = useState<string | null>(null);
  /** Given for this page only, so that each step does not ask again. */
  const secret = useRef<string | undefined>(undefined);
  const latest = useRef(0);
  const [opening, setOpening] = useState(false);
  /** The card is on screen. */
  const here = useRef(true);
  useEffect(() => {
    here.current = true;
    return () => {
      here.current = false;
    };
  }, []);
  const menu = useRef<HTMLButtonElement>(null);
  const work = useNodeRunsStore((s) => atWork(s.runs[host.id]));
  const lastRun = useNodeRunsStore((s) => s.runs[host.id]?.no);
  // What was there before a run says nothing about now.
  const state: State = seen.after === lastRun ? seen.state : { kind: 'loading' };
  const nodes = useNodesStore((s) => s.nodes);
  const byKey = host.auth.kind === 'key';

  const look = useCallback(async () => {
    const mine = ++latest.current;
    const after = useNodeRunsStore.getState().runs[host.id]?.no;
    let next: State;
    try {
      const l = await api.serverNode(host.id, secret.current);
      next = l.state === 'ok' ? { kind: 'found', node: l.node } : failure(l.check, secret.current !== undefined && !byKey, 'The connection was lost');
    } catch (e) {
      next = { kind: 'failed', problem: errMsg(e), access: false };
    }
    if (mine !== latest.current) return;
    if (next.kind === 'secret') secret.current = undefined;
    else setOpen((o) => (o === 'secret' ? null : o));
    setSeen({ state: next, after });
  }, [host.id, byKey]);

  const way = useRef(d);
  useEffect(() => void useNodeRunsStore.getState().resume(way.current), []);
  // Also when a run ends, whatever it did.
  useEffect(() => {
    if (work) return;
    void look();
    return () => {
      latest.current += 1;
    };
  }, [look, work, lastRun]);
  useEffect(() => {
    let live = true;
    api.network().then((v) => live && setGuest(v.guest)).catch(() => {});
    return () => {
      live = false;
    };
  }, []);

  const again = () => {
    setProblem(null);
    setSeen({ state: { kind: 'loading' }, after: lastRun });
    void useNodeRunsStore.getState().resume(d);
    void look();
  };
  const run = (a: NodeAction) => {
    setOpen(null);
    setProblem(null);
    setChecked(false);
    void useNodeRunsStore.getState().start(d, a, secret.current);
  };
  /** Why the server did not answer, or null when `take` had what it wanted. */
  const ask = async (question: Promise<NodeAnswer>, take: (a: NodeAnswer) => boolean): Promise<string | null> => {
    try {
      const a = await question;
      if (take(a)) return null;
      if (a.state === 'failed') {
        const f = failure(a.check, secret.current !== undefined && !byKey, 'The connection was lost');
        return f.kind === 'failed' ? f.problem : 'The server asks to sign in again';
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
    const why = await ask(api.serverNodeLog(host.id, secret.current), (a) => {
      if (a.state !== 'log') return false;
      setLog(a.lines);
      return true;
    });
    if (why === null) return;
    setOpen((o) => (o === 'log' ? null : o));
    setProblem(why);
  };
  const openPage = async () => {
    setProblem(null);
    setOpening(true);
    const why = await ask(api.serverNodePage(host.id, secret.current), (a) => {
      if (a.state !== 'page') return false;
      const key = usePortsStore.getState().open(d, a.port, { token: a.token, secret: secret.current });
      // Not when the user went elsewhere meanwhile.
      if (here.current) useViewStore.getState().setTab(portTab(key));
      return true;
    });
    setOpening(false);
    setProblem(why);
  };

  const node = state.kind === 'found' ? state.node : null;
  const has = node?.state === 'stopped' || node?.state === 'running' ? node : null;
  const name = [...(member?.name ?? host.name)].slice(0, 64).join('');

  const line = ((): { text: string; tone: string } => {
    const quiet = 'text-slate-500';
    if (work) return { text: 'Octo is at work on this server', tone: quiet };
    if (state.kind === 'loading') return { text: 'Checking the device...', tone: quiet };
    if (state.kind === 'secret') return { text: 'Sign in to see the node', tone: quiet };
    if (state.kind === 'failed') return { text: `Cannot connect: ${state.problem}`, tone: 'text-red-500' };
    const f = state.node;
    // Such as the desktop app, or a container.
    if (member && (f.state === 'none' || f.state === 'impossible')) {
      return { text: member.online ? 'Runs, but not as a service that Octo installed' : 'Not installed, but still in this network', tone: quiet };
    }
    if (f.state === 'none') return { text: 'Not installed', tone: quiet };
    if (f.state === 'impossible') return { text: `Cannot be installed: ${f.why}`, tone: quiet };
    const version = f.version ?? 'Unknown version';
    if (f.state === 'stopped') return { text: `${version} · stopped`, tone: 'text-amber-500' };
    const net = f.network;
    const where = net.kind === 'none' ? 'not in a network'
      : net.kind === 'other' ? `in another network${net.relay_host ? `, ${net.relay_host}` : ''}`
        : `in this network as ${nodes.find((n) => n.node_id === net.device_id)?.name ?? name}`;
    return { text: `${version} · ${where}${checked && !f.update ? ' · up to date' : ''}`, tone: quiet };
  })();

  const buttons = ((): ReactNode => {
    if (work) return <button onClick={() => useNodeRunsStore.getState().show(host.id)} className={btn}>Show</button>;
    if (state.kind === 'secret') return <button onClick={() => setOpen('secret')} className={btn}>Connect</button>;
    if (state.kind === 'failed') {
      return (
        <>
          <button aria-label="Edit SSH access" onClick={() => setOpen('edit')} className={btn}>Edit</button>
          <button onClick={again} className={main}>Retry</button>
        </>
      );
    }
    // A second node beside the one of a member would be another device.
    if (node?.state === 'none') return !member && !guest && <button onClick={() => setOpen('install')} className={main}>Install</button>;
    if (!has) return null;
    const joins = !guest && has.state === 'running' && has.network.kind !== 'here' ? has.network.kind : null;
    // One thing to do next stands out.
    const second = has.state === 'stopped' || joins === 'none';
    return (
      <>
        {has.update && <button onClick={() => run({ kind: 'update' })} className={second ? btn : main}>Update to {has.update}</button>}
        {has.state === 'stopped' && <button onClick={() => run({ kind: 'restart' })} className={main}>Start</button>}
        {joins === 'none' && <button onClick={() => setOpen('add')} className={main}>Add to this network</button>}
        {joins === 'other' && <button onClick={() => setOpen('move')} className={btn}>Move to this network</button>}
        {has.state === 'running' && <button disabled={opening} onClick={() => void openPage()} className={`${btn} disabled:opacity-40`}>Open page</button>}
        <Menu
          button={menu}
          items={[
            ...(has.state === 'running' ? [{ label: 'Restart', run: () => run({ kind: 'restart' }) }] : []),
            { label: 'Show log', run: () => void showLog() },
            {
              label: 'Check for updates',
              run: () => {
                setChecked(true);
                again();
              },
            },
            // A guest removes no devices.
            ...(guest && member ? [] : [{ label: 'Remove node...', danger: true, run: () => setOpen('remove') }]),
          ]}
        />
      </>
    );
  })();

  return (
    <section aria-label="Octo node" className={card}>
      <div className="flex flex-wrap items-center gap-3">
        <div className="flex min-w-40 flex-1 flex-col">
          <h2 className="font-semibold text-slate-800">Octo node</h2>
          <span role="status" className={`break-words text-sm ${line.tone}`}>{line.text}</span>
        </div>
        {buttons && <div className="flex flex-wrap items-center gap-2">{buttons}</div>}
      </div>
      {problem && <span role="alert" className="break-words text-sm text-red-500">{problem}</span>}
      {open === 'remove' && has && (
        <Confirm tone="remove" title={`Remove the node from ${host.name}?`} yes="Remove" onNo={() => {
          setOpen(null);
          menu.current?.focus();
        }} onYes={() => run({ kind: 'uninstall' })}>
          <ul className={list}>
            {member && <li>{member.name} leaves this network</li>}
            <li>The program and its service are deleted</li>
            <li>Its chats and files stay on the server in <span className={code}>~/.local/share/octo-node</span></li>
          </ul>
        </Confirm>
      )}
      {(open === 'install' || open === 'add' || open === 'move') && node && <Plan what={open} node={node} name={name} onGo={run} onClose={() => setOpen(null)} />}
      {open === 'log' && (
        <Dialog title={`Log of the node on ${host.name}`} onClose={() => setOpen(null)}>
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
      {open === 'edit' && (
        <SshForm
          title={`SSH access to ${host.name}`}
          edit={d}
          onClose={() => {
            setOpen(null);
            void useSshStore.getState().loadFrom(d.from);
          }}
          onSaved={() => {
            setOpen(null);
            void useSshStore.getState().loadFrom(d.from);
            again();
          }}
        />
      )}
    </section>
  );
}
