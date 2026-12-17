import type React from 'react';
import { useEffect, useId, useRef, useState } from 'react';
import { Archive, ChevronDown, ChevronRight, Lock, SquareTerminal } from 'lucide-react';
import { api } from '../api/client';
import type { NodeInfo, PrivateLevel } from '../api/types';
import { Permission } from './Permission';
import { fmtBytes } from './Transfers';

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

/** `4 min ago`, `3 h ago`, `2 days ago`. */
function ago(ts: number, now = Date.now()): string {
  const min = Math.floor(Math.max(0, now - ts) / 60_000);
  if (min < 1) return 'just now';
  if (min < 60) return `${min} min ago`;
  const h = Math.floor(min / 60);
  if (h < 48) return `${h} h ago`;
  return `${Math.floor(h / 24)} days ago`;
}

/** What a store holds, in one line; null while unknown or out of reach. `key` names one
 * opening of the row, so a reopened row never shows the line of an earlier fetch. */
function useHoldings(keeper: string | null, key: string): string | null {
  const [line, setLine] = useState<{ key: string; text: string } | null>(null);
  useEffect(() => {
    if (!keeper) return;
    let live = true;
    api
      .vaultOwners(keeper)
      .then((owners) => {
        if (!live) return;
        const bytes = owners.reduce((a, o) => a + o.bytes, 0);
        const last = Math.max(0, ...owners.map((o) => o.ts));
        const text = owners.length === 0 ? 'Holds nothing yet' : `Holds ${fmtBytes(bytes)} · last copy ${ago(last)}`;
        setLine({ key, text });
      })
      .catch(() => {
        if (live) setLine(null);
      });
    return () => {
      live = false;
    };
  }, [keeper, key]);
  return keeper && line?.key === key ? line.text : null;
}

/** Other devices of the network, one line each; a tap opens what it may do. A guest changes
 * only its own choice (agents here). */
export function DeviceList({
  members, selfName, guest, act,
}: {
  members: NodeInfo[];
  selfName: string;
  guest: boolean;
  act: Act;
}) {
  const [open, setOpen] = useState<string | null>(null);
  const [opened, setOpened] = useState(0);
  const [ask, setAsk] = useState<Ask | null>(null);
  const openStore = members.find((m) => m.node_id === open && levelOf(m) === 'stores');
  const holds = useHoldings(!guest && openStore ? openStore.node_id : null, `${open}:${opened}`);
  // A confirm replaces the control that opened it; when it closes, the focus goes back there.
  const base = useId();
  const cid = (node: string, what: Ask | 'row') => `${base}-${node}-${what}`;
  const refocus = useRef<string | null>(null);
  useEffect(() => {
    if (refocus.current) {
      document.getElementById(refocus.current)?.focus();
      refocus.current = null;
    }
  });
  const toggle = (id: string) => {
    setOpen((o) => (o === id ? null : id));
    setOpened((c) => c + 1);
    setAsk(null);
  };
  const close = (node: string, what: Ask | 'row' = ask ?? 'row') => {
    refocus.current = cid(node, what);
    setAsk(null);
  };
  const confirm = (node: string, f: () => Promise<void>) => {
    close(node);
    void act(f);
  };

  return (
    <ul className="divide-y divide-slate-200 rounded-xl border border-slate-200 bg-white">
      {members.map((n) => {
        const level = levelOf(n);
        const full = level === 'full';
        const agents = n.agents === true;
        const isOpen = open === n.node_id;
        return (
          <li key={n.node_id} className={isOpen ? 'bg-slate-100/30' : undefined}>
            <button
              id={cid(n.node_id, 'row')}
              aria-expanded={isOpen}
              onClick={() => toggle(n.node_id)}
              className="flex h-14 w-full items-center gap-3 px-4 text-left hover:bg-slate-100/50"
            >
              <span
                aria-hidden="true"
                className={`h-2 w-2 shrink-0 rounded-full ${n.online ? 'bg-emerald-500' : 'bg-slate-300'}`}
              />
              <span className="flex min-w-0 flex-1 items-baseline gap-2">
                <span className="truncate font-semibold text-slate-800">{n.name}</span>{' '}
                {n.online ? (
                  <span className="sr-only">Online</span>
                ) : (
                  <span className="text-xs text-slate-500">Offline</span>
                )}
              </span>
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
              {isOpen ? (
                <ChevronDown size={16} className="shrink-0 text-slate-500" />
              ) : (
                <ChevronRight size={16} className="shrink-0 text-slate-500" />
              )}
            </button>
            {isOpen && (
              <div className="flex flex-col gap-2 px-4 pb-4">
                {ask === 'private' ? (
                  <Confirm
                    tone="private"
                    icon={<Lock size={16} className="text-violet-300" />}
                    title={`Give ${n.name} access to Private?`}
                    yes="Give access"
                    onNo={() => close(n.node_id)}
                    onYes={() => confirm(n.node_id, () => api.setNodePrivate(n.node_id, 'full'))}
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
                          id={l.level === 'full' ? cid(n.node_id, 'private') : undefined}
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
                    {level === 'stores' && holds && <span className="text-xs text-slate-600">{holds}</span>}
                  </div>
                )}
                {ask === 'agents' ? (
                  <Confirm
                    tone="agents"
                    icon={<SquareTerminal size={16} className="text-indigo-500" />}
                    title={`Let ${n.name} run agents on ${selfName}?`}
                    yes="Allow agents"
                    onNo={() => close(n.node_id)}
                    onYes={() => confirm(n.node_id, () => api.setNodeAgents(n.node_id, true))}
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
                    id={cid(n.node_id, 'agents')}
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
                    onNo={() => close(n.node_id)}
                    onYes={() => {
                      // The row closes: a removed device must not come back already open.
                      setOpen(null);
                      close(n.node_id, 'row');
                      void act(() => api.removeNode(n.node_id));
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
                    id={cid(n.node_id, 'remove')}
                    disabled={ask !== null}
                    onClick={() => setAsk('remove')}
                    className="h-9 self-end rounded-lg border border-red-200 px-3 text-sm text-red-400 hover:bg-red-50 disabled:opacity-40 max-md:h-11"
                  >
                    Remove from network...
                  </button>
                )}
              </div>
            )}
          </li>
        );
      })}
    </ul>
  );
}
