import { useEffect, useRef } from 'react';
import { Check, X } from 'lucide-react';
import { Dialog } from './Dialog';
import { RelayReach } from './RelayReach';
import { SecretDialog } from './SecretDialog';
import { Spinner } from './Spinner';
import { btn, primary } from '../lib/styles';
import { useNodeRunsStore, type NodeRunState } from '../stores/nodeRuns';
import type { NodeStep, RunEnd } from '../api/types';

type Kind = 'install' | 'update' | 'restart' | 'add' | 'uninstall' | 'relay_install' | 'relay_update' | 'relay_restart' | 'relay_remove';

function kindOf(r: NodeRunState): Kind {
  if (r.action) return r.action.kind === 'move' ? 'add' : r.action.kind;
  const steps = r.run?.steps ?? [];
  // Which of the two it is only this window's own action tells.
  if (r.run?.relay) return steps.includes('download') ? 'relay_update' : 'relay_restart';
  if (steps.includes('download')) return steps.includes('network') ? 'install' : 'update';
  if (steps.includes('service')) return steps.includes('network') ? 'uninstall' : 'restart';
  return 'add';
}

function titleOf(kind: Kind, name: string): string {
  switch (kind) {
    case 'install': return `Installing on ${name}`;
    case 'update': return `Updating the node on ${name}`;
    case 'restart': return `Starting the node on ${name}`;
    case 'add': return `Adding ${name} to this network`;
    case 'uninstall': return `Removing the node from ${name}`;
    case 'relay_install': return `Installing a relay on ${name}`;
    case 'relay_update': return `Updating the relay on ${name}`;
    case 'relay_restart': return `Starting the relay on ${name}`;
    case 'relay_remove': return `Removing the relay from ${name}`;
  }
}

/** A step before, during and after it. */
function wordsOf(step: NodeStep, kind: Kind): [string, string, string] {
  const off = kind === 'uninstall';
  if (kind.startsWith('relay_') && step === 'download') return ['Download the relay', 'Downloading the relay', 'Downloaded the relay'];
  if (kind === 'relay_remove') return ['Remove the relay', 'Removing the relay', 'Removed the relay'];
  if (kind.startsWith('relay_') && step === 'service') return ['Start the relay', 'Starting the relay', 'Started the relay'];
  switch (step) {
    case 'check': return ['Check the system', 'Checking the system', 'Checked the system'];
    case 'download': return ['Download octo-server', 'Downloading octo-server', 'Downloaded octo-server'];
    case 'service': return off
      ? ['Remove the service', 'Removing the service', 'Removed the service']
      : ['Start the service', 'Starting the service', 'Started the service'];
    case 'network': return off
      ? ['Remove from the network', 'Removing from the network', 'Removed from the network']
      : ['Add to this network', 'Adding to this network', 'Added to this network'];
  }
}

function endLine(end: RunEnd): string {
  switch (end.state) {
    case 'done': return 'Done';
    case 'cancelled': return end.undone ? 'Cancelled. The changes were taken back.' : 'Cancelled';
    case 'failed': return end.undone ? `${end.why}. The changes were taken back.` : end.why;
  }
}

function Steps({ r, kind }: { r: NodeRunState; kind: Kind }) {
  const { run } = r;
  if (!run) return <span className="flex items-center gap-2.5 text-sm text-slate-800"><Spinner />Connecting</span>;
  const done = run.end?.state === 'done';
  return (
    <ol aria-label="Steps" className="flex flex-col gap-2.5 text-sm">
      {run.steps.map((step, i) => {
        const [before, during, after] = wordsOf(step, kind);
        const past = done || i < run.at;
        const here = !past && i === run.at;
        return (
          <li key={step} aria-current={here && !run.end ? 'step' : undefined} className={`flex items-center gap-2.5 ${past || here ? 'text-slate-800' : 'text-slate-500'}`}>
            <span className="flex w-4 shrink-0 justify-center">
              {past ? <Check size={16} className="text-emerald-500" />
                : here && !run.end ? <Spinner />
                  : here ? <X size={16} className="text-red-500" />
                    : <span aria-hidden="true" className="h-1.5 w-1.5 rounded-full bg-slate-300" />}
            </span>
            {past ? after : here && !run.end ? during : before}
          </li>
        );
      })}
    </ol>
  );
}

/** Lines of output, the newest in sight. */
export function Output({ label, lines }: { label: string; lines: string[] }) {
  const ref = useRef<HTMLPreElement>(null);
  /** Not while the user reads further up. */
  const end = useRef(true);
  useEffect(() => {
    if (ref.current && end.current) ref.current.scrollTop = ref.current.scrollHeight;
  }, [lines]);
  return (
    <pre
      ref={ref}
      aria-label={label}
      tabIndex={0}
      onScroll={(e) => {
        const { scrollTop, clientHeight, scrollHeight } = e.currentTarget;
        end.current = scrollTop + clientHeight >= scrollHeight - 8;
      }}
      className="m-0 h-40 shrink-0 overflow-y-auto whitespace-pre-wrap break-words rounded-lg border border-slate-200 bg-slate-50 p-3 font-mono text-xs leading-relaxed text-slate-600 outline-none focus-visible:border-indigo-500"
    >
      {lines.join('\n')}
    </pre>
  );
}

/** What is being done on a server. It goes on when this is closed; the node's card opens it again. */
export function NodeRunDialog() {
  const r = useNodeRunsStore((s) => (s.shown === null ? undefined : s.runs[s.shown]));
  if (!r) return null;
  const { show, start, cancel } = useNodeRunsStore.getState();
  const close = () => show(null);
  const { problem, run, action, d } = r;
  const again = (secret?: string) => action && void start(d, action, secret);
  if (problem?.kind === 'secret') {
    return <SecretDialog key={`${problem.what}-${String(problem.wrong)}`} asked={problem} d={d} onSubmit={again} onClose={close} />;
  }
  const kind = kindOf(r);
  const end = run?.end ?? null;
  const reach = kind === 'relay_install' && end?.state === 'done';
  return (
    <Dialog title={titleOf(kind, d.host.name)} onClose={close}>
      {problem ? <p role="alert" className="m-0 break-words text-sm text-red-500">{problem.problem}</p> : <Steps r={r} kind={kind} />}
      {r.log.length > 0 && !reach && <Output label="Output" lines={r.log} />}
      {reach ? <RelayReach d={d} secret={r.secret} onClose={close} /> : <>
      {end && <p role={end.state === 'failed' ? 'alert' : 'status'} className={`m-0 break-words text-sm ${end.state === 'failed' ? 'text-red-500' : 'text-slate-800'}`}>{endLine(end)}</p>}
      <div className="flex items-center justify-end gap-2">
        {problem || end ? (
          <>
            <button onClick={close} className={btn}>Close</button>
            {problem && <button onClick={() => again()} className={primary}>Try again</button>}
          </>
        ) : r.cancelling ? (
          <span role="status" className="flex h-10 items-center gap-2 text-sm text-slate-500"><Spinner />Cancelling</span>
        ) : (
          run?.cancellable && <button onClick={() => void cancel(d.host.id)} className={btn}>Cancel</button>
        )}
      </div>
      </>}
    </Dialog>
  );
}
