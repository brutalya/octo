import { useState } from 'react';
import { Bar } from './Bar';
import { list } from './DeviceControls';
import { Dialog } from './Dialog';
import { ExternalLink } from './ExternalLink';
import { PROVIDER_NAMES } from '../lib/providers';
import { btn, card, main } from '../lib/cardStyles';
import { btn as dialogBtn, primary } from '../lib/styles';
import { useUpdateStore } from '../stores/update';
import type { UpdateView } from '../api/types';

const link = 'text-slate-600 underline underline-offset-2 hover:text-slate-800';
const mb = (n: number) => (n / 1e6).toFixed(1);

function Line({ version, update: u }: UpdateView) {
  switch (u.state) {
    case 'checking':
      return 'Checking';
    case 'current':
      return 'up to date';
    case 'available':
      return u.can_install ? (
        <>{u.next} is out · <ExternalLink href={u.page} className={link}>What is new</ExternalLink></>
      ) : (
        <>{u.next} is out · <ExternalLink href={u.page} className={link}>Download</ExternalLink>: this copy of Octo cannot update itself</>
      );
    case 'downloading':
      return `Downloading ${u.next}${u.done ? ` · ${mb(u.done)}${u.total ? ` of ${mb(u.total)}` : ''} MB` : ''}`;
    case 'waiting':
      return `${u.next} is ready · waits for ${u.provider ? `an answer from ${PROVIDER_NAMES[u.provider]}` : 'the work on a server'}`;
    case 'installing':
      return `Installing ${u.next}`;
    case 'failed':
      return u.next ? `${u.next} was not installed: ${u.error}. ${version} is unchanged.` : `Cannot check: ${u.error}`;
  }
}

/** The Updates section of the settings; shown only when this Octo can look for updates. */
export function Updates() {
  const view = useUpdateStore((s) => s.view);
  const { check, start, cancel } = useUpdateStore.getState();
  const [asking, setAsking] = useState(false);
  if (!view) return null;
  const { update: u, agents, terminals } = view;
  const next = 'next' in u ? u.next : null;
  const ask = () => {
    // The number of agents of this moment, not of the last minute.
    void useUpdateStore.getState().refresh();
    setAsking(true);
  };
  return (
    <section aria-labelledby="settings-updates" className="flex flex-col gap-4">
      <h2 id="settings-updates" className="text-xl font-semibold text-slate-800">Updates</h2>
      <section aria-label="Octo" className={card}>
        <div className="flex flex-wrap items-center gap-3">
          <div className="flex min-w-40 flex-1 flex-col">
            <h3 className="font-semibold text-slate-800">Octo {view.version}</h3>
            <span role="status" className={`break-words text-sm ${u.state === 'failed' ? 'text-red-500' : 'text-slate-500'}`}>
              <Line {...view} />
            </span>
          </div>
          {u.state === 'current' && <button onClick={() => void check()} className={btn}>Check</button>}
          {u.state === 'available' && u.can_install && <button onClick={ask} className={main}>Update to {u.next}</button>}
          {(u.state === 'downloading' || u.state === 'waiting') && <button onClick={() => void cancel()} className={btn}>Cancel</button>}
          {u.state === 'failed' && <button onClick={u.next ? ask : () => void check()} className={btn}>{u.next ? 'Try again' : 'Retry'}</button>}
        </div>
        {u.state === 'downloading' && <Bar label="Download" done={u.done} total={u.total ?? 0} color="bg-indigo-500" />}
      </section>
      {asking && next && (
        <Dialog title={`Update Octo to ${next}?`} onClose={() => setAsking(false)}>
          <ul className={list}>
            {agents > 0 && <li>{agents === 1 ? '1 agent is at work here and keeps working' : `${agents} agents are at work here and keep working`}</li>}
            {terminals > 0 && <li>{terminals === 1 ? '1 terminal is open and will be closed' : `${terminals} terminals are open and will be closed`}</li>}
            <li>Octo closes, installs the update and opens again</li>
            <li>Chats, files and settings stay</li>
          </ul>
          <div className="flex justify-end gap-2">
            <button onClick={() => setAsking(false)} className={dialogBtn}>Cancel</button>
            <button
              autoFocus
              onClick={() => {
                setAsking(false);
                void start();
              }}
              className={primary}
            >
              Update
            </button>
          </div>
        </Dialog>
      )}
    </section>
  );
}
