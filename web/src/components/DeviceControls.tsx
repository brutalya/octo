import type React from 'react';
import { useEffect, useId, useRef, useState } from 'react';
import { Archive, Lock, SquareTerminal } from 'lucide-react';
import { api } from '../api/client';
import type { NodeInfo, PrivateLevel } from '../api/types';
import { useBack } from '../lib/back';
import { Permission } from './Permission';
import { StoreCopies } from './StoreCopies';

type Ask = 'private' | 'agents' | 'remove';
type Act = (f: () => Promise<void>) => Promise<void>;

const askBtn = 'flex h-10 shrink-0 items-center rounded-lg border px-3.5 text-sm';
const tones = {
  private: { box: 'border-violet-400 bg-violet-500/10', yes: `${askBtn} border-violet-400 text-violet-300 hover:bg-violet-500/20` },
  agents: { box: 'border-indigo-700 bg-indigo-50', yes: `${askBtn} border-indigo-700 text-indigo-500 hover:bg-indigo-100` },
  remove: { box: 'border-red-400 bg-red-50', yes: `${askBtn} border-red-500 bg-red-500 font-semibold text-white hover:bg-red-400` },
};

/** Inline "are you sure": Cancel takes the focus, so a stray Enter changes nothing. */
export function Confirm({
  tone, icon, title, yes, onYes, onNo, children,
}: {
  tone: Ask;
  icon?: React.ReactNode;
  title: string;
  yes: string;
  onYes: () => void;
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
          Cancel
        </button>
        <button onClick={onYes} className={tones[tone].yes}>
          {yes}
        </button>
      </div>
    </div>
  );
}

const list = 'm-0 list-disc pl-5 text-[13px] leading-relaxed text-slate-700';

function Flag({ on, label, children }: { on: boolean; label: string; children: React.ReactNode }) {
  return (
    <span role="img" aria-label={label} title={label} className={`flex ${on ? '' : 'text-slate-300'}`}>
      {children}
    </span>
  );
}

const levels: { level: PrivateLevel; label: string }[] = [
  { level: 'none', label: 'No access' },
  { level: 'stores', label: 'Keeps encrypted copies' },
  { level: 'full', label: 'Full access' },
];

const levelDetail = (name: string, level: PrivateLevel) =>
  ({
    none: `${name} sees Public only.`,
    stores: `${name} keeps sealed copies of the Private files of your devices, to restore them later. It cannot open them and sees no names. Applies on every device.`,
    full: `${name} sees Private chats and files on all your devices, holds the Private key, and can add, remove and trust devices. Applies on every device.`,
  })[level];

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

/** What one other device may do: Private level (network-wide), agents here (this device only),
 * and removal. A guest changes only its own choice (agents here). */
export function DeviceControls({
  n, selfId, selfName, guest, act, keeper, onRemove,
}: {
  n: NodeInfo;
  selfId: string;
  selfName: string;
  guest: boolean;
  act: Act;
  /** The device is seen to hold copies, though not (yet) known here as a store. */
  keeper?: boolean;
  /** Called once the device is removed. */
  onRemove?: () => void;
}) {
  const [ask, setAsk] = useState<Ask | null>(null);
  // A confirm replaces the control that opened it; when it closes, the focus goes back there.
  const base = useId();
  const cid = (what: Ask) => `${base}-${what}`;
  const refocus = useRef<string | null>(null);
  useEffect(() => {
    if (refocus.current) {
      document.getElementById(refocus.current)?.focus();
      refocus.current = null;
    }
  });
  const close = () => {
    if (ask) refocus.current = cid(ask);
    setAsk(null);
  };
  const confirm = (f: () => Promise<void>) => {
    close();
    void act(f);
  };
  const level = levelOf(n);
  const full = level === 'full';
  const agents = n.agents === true;

  return (
    <div className="flex flex-col gap-2">
      {ask === 'private' ? (
        <Confirm
          tone="private"
          icon={<Lock size={16} className="text-violet-300" />}
          title={`Give ${n.name} access to Private?`}
          yes="Give access"
          onNo={close}
          onYes={() => confirm(() => api.setNodePrivate(n.node_id, 'full'))}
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
      ) : guest ? null : (
        <div role="radiogroup" aria-label={`Private for ${n.name}`} className="flex flex-col gap-2.5 rounded-lg bg-slate-100/50 p-3">
          <span className="flex items-center gap-1.5 text-sm font-medium text-slate-800">
            <Lock size={14} className="text-violet-300" />
            Private
          </span>
          <div className="grid grid-cols-1 gap-1 rounded-lg border border-slate-200 bg-white p-1 sm:grid-cols-3">
            {levels.map((l) => (
              // Buttons, not native radios: arrow keys must not change a device's
              // network-wide access on their own; a level applies on click, Enter or Space.
              <button
                key={l.level}
                type="button"
                role="radio"
                aria-checked={level === l.level}
                id={l.level === 'full' ? cid('private') : undefined}
                disabled={ask !== null}
                onClick={() => {
                  if (level === l.level) return;
                  if (l.level === 'full') setAsk('private');
                  else void act(() => api.setNodePrivate(n.node_id, l.level));
                }}
                className={`flex h-8 items-center justify-center rounded-md px-2 text-center text-[13px] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-indigo-300 disabled:opacity-40 max-md:h-11 ${
                  level === l.level ? 'bg-slate-200 font-semibold text-slate-800' : 'text-slate-600 hover:bg-slate-100'
                }`}
              >
                {l.label}
              </button>
            ))}
          </div>
          <span className="text-xs text-slate-500">{levelDetail(n.name, level)}</span>
          {(level === 'stores' || n.stores || keeper) && (
            <StoreCopies keeper={n.node_id} keeperName={n.name} selfId={selfId} selfName={selfName} />
          )}
        </div>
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
            void act(async () => {
              await api.removeNode(n.node_id);
              onRemove?.();
            });
          }}
        >
          <span className="text-[13px] leading-relaxed text-slate-700">
            It disappears on every device and leaves all shared folders. Its own files stay on it. To bring it
            back you pair it again.
          </span>
        </Confirm>
      ) : guest ? (
        <span className="text-xs text-slate-500">
          Only a device with full access to Private can change access or remove devices
        </span>
      ) : (
        <button
          id={cid('remove')}
          disabled={ask !== null}
          onClick={() => setAsk('remove')}
          className="h-9 self-start rounded-lg border border-red-200 px-3 text-sm text-red-400 hover:bg-red-50 disabled:opacity-40 max-md:h-11"
        >
          Remove from network...
        </button>
      )}
    </div>
  );
}
