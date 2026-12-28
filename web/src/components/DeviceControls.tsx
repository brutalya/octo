import type React from 'react';
import { useEffect, useId, useRef, useState } from 'react';
import { Archive, Lock, SquareTerminal } from 'lucide-react';
import { api } from '../api/client';
import type { NodeInfo, PrivateLevel } from '../api/types';
import { useBack } from '../lib/back';
import { Permission } from './Permission';
import { useNodesStore } from '../stores/nodes';
import { atWork, useNodeRunsStore } from '../stores/nodeRuns';
import { sshOf, useSshStore, type SshDevice } from '../stores/ssh';

type Ask = 'give' | 'take' | 'agents' | 'remove';
type Tone = 'private' | 'agents' | 'remove' | 'plain';
type Act = (f: () => Promise<void>) => Promise<void>;

const askBtn = 'flex h-10 shrink-0 items-center rounded-lg border px-3.5 text-sm';
const tones = {
  private: { box: 'border-violet-400 bg-violet-500/10', yes: `${askBtn} border-violet-400 text-violet-300 hover:bg-violet-500/20` },
  agents: { box: 'border-indigo-700 bg-indigo-50', yes: `${askBtn} border-indigo-700 text-indigo-500 hover:bg-indigo-100` },
  plain: { box: 'border-slate-300 bg-slate-100/50', yes: '' },
  remove: { box: 'border-red-400 bg-red-50', yes: `${askBtn} border-red-500 bg-red-500 font-semibold text-white hover:bg-red-400` },
};

/** Inline "are you sure": Cancel takes the focus, so a stray Enter changes nothing. */
export function Confirm({
  tone, icon, title, yes, onYes, onNo, children,
}: {
  tone: Tone;
  icon?: React.ReactNode;
  title: string;
  /** Absent: there is nothing to say yes to, only Close. */
  yes?: string;
  onYes?: () => void;
  onNo: () => void;
  children: React.ReactNode;
}) {
  const id = useId();
  useBack(true, onNo);
  return (
    <div
      role="alertdialog"
      aria-labelledby={id}
      // Focusable, so a click on its text keeps Escape here instead of closing Settings.
      tabIndex={-1}
      onKeyDown={(e) => {
        // Escape cancels this confirm only, not the whole Settings page.
        if (e.key === 'Escape') {
          e.stopPropagation();
          onNo();
        }
      }}
      className={`flex flex-col gap-2.5 rounded-lg border p-3.5 outline-none ${tones[tone].box}`}
    >
      <span id={id} className="flex items-center gap-2 text-sm font-semibold text-slate-800">
        {icon}
        {title}
      </span>
      {children}
      <div className="flex justify-end gap-2">
        <button autoFocus onClick={onNo} className={`${askBtn} border-slate-300 bg-slate-100 text-slate-800 hover:bg-slate-200`}>
          {yes ? 'Cancel' : 'Close'}
        </button>
        {yes && (
          <button onClick={onYes} className={tones[tone].yes}>
            {yes}
          </button>
        )}
      </div>
    </div>
  );
}

export const list = 'm-0 list-disc pl-5 text-[13px] leading-relaxed text-slate-700';

function Flag({ on, label, children }: { on: boolean; label: string; children: React.ReactNode }) {
  return (
    <span role="img" aria-label={label} title={label} className={`flex ${on ? '' : 'text-slate-300'}`}>
      {children}
    </span>
  );
}

const levelOf = (n: NodeInfo): PrivateLevel => n.private ?? (n.trust === 'full' ? 'full' : 'none');

/** Short form of a member's access, for lists. */
export function AccessFlags({ n }: { n: NodeInfo }) {
  const level = levelOf(n);
  const full = level === 'full';
  const agents = n.agents === true;
  return (
    <span className="flex items-center gap-2.5">
      {level === 'stores' ? (
        <Flag on label="Keeps encrypted copies">
          <Archive size={16} className="text-violet-300" />
        </Flag>
      ) : (
        <Flag on={full} label={full ? 'Private access' : 'No Private access'}>
          <Lock size={16} className={full ? 'text-violet-300' : undefined} />
        </Flag>
      )}
      <Flag on={agents} label={agents ? 'Can run agents here' : 'Cannot run agents here'}>
        <SquareTerminal size={16} className={agents ? 'text-indigo-500' : undefined} />
      </Flag>
    </span>
  );
}

/** What one other device may do: Private access (network-wide), agents here (this device only),
 * and removal. A guest changes only its own choice (agents here). */
export function DeviceControls({
  n, selfName, guest, act,
}: {
  n: NodeInfo;
  selfName: string;
  guest: boolean;
  act: Act;
}) {
  const [asking, setAsk] = useState<Ask | null>(null);
  const [uninstall, setUninstall] = useState(false);
  /** The server has a node of ours, which can go with the device. */
  const [installed, setInstalled] = useState(false);
  const nodes = useNodesStore((s) => s.nodes);
  const server = sshOf(n.node_id, nodes, useSshStore((s) => s.hosts)).find((d) => d.from.is_self);
  // A confirm replaces the control that opened it; when it closes, the focus goes back there.
  const base = useId();
  const cid = (what: Ask | 'private') => `${base}-${what === 'give' || what === 'take' ? 'private' : what}`;
  const refocus = useRef<string | null>(null);
  useEffect(() => {
    if (refocus.current) {
      document.getElementById(refocus.current)?.focus();
      refocus.current = null;
    }
  });
  const close = () => {
    if (asking) refocus.current = cid(asking);
    setAsk(null);
  };
  const confirm = (f: () => Promise<void>) => {
    close();
    void act(f);
  };
  const look = async (d: SshDevice) => {
    const l = await api.serverNode(d.host.id).catch(() => null);
    setInstalled(l?.state === 'ok' && (l.node.state === 'running' || l.node.state === 'stopped'));
  };
  const removeBoth = async (d: SshDevice) => {
    const { runs, start } = useNodeRunsStore.getState();
    if (atWork(runs[d.host.id])) {
      await act(() => Promise.reject(new Error(`Octo is at work on ${d.host.name}. Try again when it is done`)));
      return;
    }
    const end = await start(d, { kind: 'uninstall' });
    // The node there was another device than this one: this one goes too, as was asked.
    if (end?.state === 'done' && useNodesStore.getState().nodes.some((x) => x.node_id === n.node_id)) await act(() => api.removeNode(n.node_id));
  };
  const full = levelOf(n) === 'full';
  const agents = n.agents === true;
  // Access changed elsewhere meanwhile: the question is answered, never turned around.
  const ask = asking === (full ? 'give' : 'take') ? null : asking;

  return (
    <div className="flex flex-col gap-2">
      {ask === 'give' ? (
        <Confirm
          tone="private"
          icon={<Lock size={16} className="text-violet-300" />}
          title={`Give ${n.name} access to Private?`}
          yes="Give access"
          onNo={close}
          onYes={() => confirm(() => api.setNodeAccess(n.node_id, true))}
        >
          <ul className={list}>
            <li>Sees your Private chats and files on all your devices</li>
            <li>Gets the Private key</li>
            <li>Can add, remove and trust devices</li>
          </ul>
          <span className="text-xs text-slate-500">
            Only for a device you own. Applies on every device in the network.
          </span>
        </Confirm>
      ) : ask === 'take' ? (
        <Confirm
          tone="remove"
          title={`Take Private access from ${n.name}?`}
          yes="Take access"
          onNo={close}
          onYes={() => confirm(() => api.setNodeAccess(n.node_id, false))}
        >
          <ul className={list}>
            <li>No longer sees Private on your other devices</li>
            <li>Loses the Private key</li>
            <li>Can no longer add, remove or trust devices</li>
            <li>Keeps its own Private files, and what it stores for others</li>
          </ul>
          <span className="text-xs text-slate-500">Applies on every device in the network.</span>
        </Confirm>
      ) : guest ? null : (
        <Permission
          icon={<Lock size={14} className="text-violet-300" />}
          title="Private access"
          detail={`${n.name} sees Private chats and files on all your devices and can add and remove devices. Applies on every device.`}
          id={cid('private')}
          label={`Private access for ${n.name}`}
          checked={full}
          disabled={ask !== null}
          onChange={() => setAsk(full ? 'take' : 'give')}
        />
      )}
      {ask === 'agents' ? (
        <Confirm
          tone="agents"
          icon={<SquareTerminal size={16} className="text-indigo-500" />}
          title={`Let ${n.name} run agents on ${selfName}?`}
          yes="Allow agents"
          onNo={close}
          onYes={() => confirm(() => api.setNodeAgents(n.node_id, true))}
        >
          <ul className={list}>
            <li>Starts Claude and Antigravity on this device</li>
            <li>Agents can read and change files here</li>
            <li>
              {full
                ? `Private chats too: ${n.name} has Private access`
                : `Public chats only: ${n.name} has no Private access`}
            </li>
          </ul>
        </Confirm>
      ) : (
        <Permission
          icon={<SquareTerminal size={14} className="text-indigo-500" />}
          title={`Run agents on ${selfName}`}
          detail={`${n.name} can start Claude and Antigravity on this device. They can read and change files here. Only this device.`}
          id={cid('agents')}
          label={`Run agents for ${n.name}`}
          checked={agents}
          disabled={ask !== null}
          onChange={(on) => (on ? setAsk('agents') : void act(() => api.setNodeAgents(n.node_id, false)))}
        />
      )}
      {ask === 'remove' ? (
        <Confirm
          tone="remove"
          title={`Remove ${n.name} from the network?`}
          yes="Remove"
          onNo={close}
          onYes={() => {
            setAsk(null);
            if (server && uninstall) void removeBoth(server);
            else void act(() => api.removeNode(n.node_id));
          }}
        >
          <span className="text-[13px] leading-relaxed text-slate-700">
            It disappears on every device and leaves all shared folders. Its own files stay on it. To bring it
            back you pair it again.
          </span>
          {server && installed && (
            <label className="flex min-h-9 items-center gap-2 text-sm text-slate-800 max-md:min-h-11">
              <input type="checkbox" checked={uninstall} onChange={(e) => setUninstall(e.target.checked)} />
              Also uninstall Octo from the server
            </label>
          )}
        </Confirm>
      ) : guest ? (
        <span className="text-xs text-slate-500">
          Only a device with full access to Private can change access or remove devices
        </span>
      ) : (
        <button
          id={cid('remove')}
          disabled={ask !== null}
          onClick={() => {
            setUninstall(false);
            setInstalled(false);
            setAsk('remove');
            if (server) void look(server);
          }}
          className="h-9 self-start rounded-lg border border-red-200 px-3 text-sm text-red-400 hover:bg-red-50 disabled:opacity-40 max-md:h-11"
        >
          Remove from network...
        </button>
      )}
    </div>
  );
}
