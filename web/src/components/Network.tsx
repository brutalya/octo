import { useCallback, useEffect, useId, useRef, useState } from 'react';
import { ChevronDown, ChevronLeft, ChevronRight, Eye, EyeOff, KeyRound, LogIn, Monitor, MoreHorizontal, Network as NetworkIcon, Plus, X } from 'lucide-react';
import { api, ApiError } from '../api/client';
import { useNodesStore } from '../stores/nodes';
import { NameForm } from './DeviceName';
import { AccessFlags, DeviceControls } from './DeviceControls';
import { useViewStore } from '../stores/view';
import { errMsg } from '../lib/format';
import { AddDevice, type Way } from './AddDeviceDialog';
import { JoinForm, PairingCard } from './Pairing';
import { RecoveryPhrase } from './RecoveryPhrase';
import { Recover } from './Recover';
import { classifyCode, codeHost, joinRelay, relayFromCode, splitRelay } from '../lib/relay';
import { useClickOutside } from '../lib/useClickOutside';
import type { NetworkView, RelayStatus, SettingsView } from '../api/types';
import { useBack } from '../lib/back';
import { usePairing } from '../lib/usePairing';
import { GUEST_NOTE } from '../lib/pairing';
import { area, btn, card, input, primary } from '../lib/styles';

/** Result of the last "Check", shown until the relay fields change. */
type Checked = { ok: boolean; error: string | null } | 'checking' | null;

const h2 = 'text-xl font-semibold text-slate-800';
const choice = 'flex min-h-[76px] w-full items-center gap-3.5 rounded-xl border p-3.5 text-left';
const menuItem = 'flex h-11 w-full items-center rounded-lg px-3 text-left text-sm hover:bg-slate-100';

type View = 'choose' | 'join' | 'create' | 'recover';

export function Network() {
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [net, setNet] = useState<NetworkView | null>(null);
  const guestNote = useId();
  // The Add device dialog sends here to create a network, with the relay code it was given.
  const [sent] = useState(() => useViewStore.getState().relayCode);
  useEffect(() => useViewStore.setState({ relayCode: null }), []);
  const [view, setView] = useState<View>(sent === null ? 'choose' : 'create');
  // Just got back in with the recovery phrase: offer the stores to restore from.
  const [backIn, setBackIn] = useState(false);
  // The device it came in through, once it is seen to hold copies: a store whose level no
  // full device has told this one yet (it may be the only one online).
  const [keeper, setKeeper] = useState<string | null>(null);
  const [address, setAddress] = useState('');
  const [relayKey, setRelayKey] = useState('');
  const [showKey, setShowKey] = useState(false);
  const [status, setStatus] = useState<RelayStatus | null>(null);
  const [checked, setChecked] = useState<Checked>(null);
  const [relayCode, setRelayCode] = useState(sent ?? '');
  const [netName, setNetName] = useState('');
  const [creating, setCreating] = useState(false);
  const [menu, setMenu] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const [rename, setRename] = useState('');
  const [showRelay, setShowRelay] = useState(false);
  const [confirmLeave, setConfirmLeave] = useState(false);
  const nodes = useNodesStore((s) => s.nodes);
  const [error, setError] = useState<string | null>(null);
  const [adding, setAdding] = useState(false);
  const [way, setWay] = useState<Way>('relay');

  const menuRef = useRef<HTMLDivElement>(null);
  /** The device whose row is open. */
  const [opened, setOpened] = useState<string | null>(null);
  const closeMenu = useCallback(() => setMenu(false), []);
  useClickOutside(menuRef, menu, closeMenu);
  useBack(renaming, () => setRenaming(false));
  useBack(confirmLeave, () => setConfirmLeave(false));
  const pairing = usePairing({
    setError,
    // A joiner's outcome (a failure) belongs on the join form; a host in a network ignores it.
    onJoining: () => setView('join'),
    onEnd: (failed) => {
      void loadNet();
      void loadSettings();
      if (!failed && way === 'relay') setAdding(false);
    },
  });
  const toChoice = () => {
    setView('choose');
    setError(null);
  };
  useBack(net !== null && !net.joined && view !== 'choose' && !pairing.active, toChoice);

  const reload = () => void useNodesStore.getState().load();
  const loadNet = () =>
    api.network().then(setNet).catch((e: unknown) => setError(errMsg(e)));
  const loadSettings = () =>
    api.settings().then((s) => {
      setSettings(s);
      const r = splitRelay(s.relay_url);
      setAddress(r.address);
      setRelayKey(r.key);
    }).catch((e: unknown) => setError(errMsg(e)));

  useEffect(() => {
    void loadSettings();
    void loadNet();
    void useNodesStore.getState().load();
  }, []);

  // A new member is listed only once the host stored it: count it when the device list does.
  const memberIds = nodes.map((n) => n.node_id).join(',');
  useEffect(() => {
    if (memberIds) void loadNet();
  }, [memberIds]);

  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      const s = await api.relayStatus().catch(() => null);
      if (stopped) return;
      setStatus(s);
      timer = setTimeout(() => void poll(), 3000);
    };
    void poll();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, []);

  const relayUrl = joinRelay(address, relayKey);

  const saveRelay = () => {
    if (!settings || relayUrl === (settings.relay_url ?? '')) return;
    setChecked(null);
    void save({ relay_url: relayUrl });
  };

  const check = async () => {
    setChecked('checking');
    try {
      const c = await api.relayCheck(relayUrl || undefined);
      setChecked({ ok: c.ok, error: c.error });
    } catch (e) {
      setChecked({ ok: false, error: errMsg(e) });
    }
  };
  const save = async (patch: { node_name?: string; relay_url?: string; network_name?: string }) => {
    try {
      setSettings(await api.patchSettings(patch));
      setError(null);
    } catch (e) {
      setError(errMsg(e));
    }
  };

  // Its copies list fails (502) while the session to the way in still comes up: keep asking
  // for as long as the server may need; any other answer is final.
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);
  const findCopies = async (via: string) => {
    for (let i = 0; i < 45 && alive.current; i++) {
      try {
        if ((await api.vaultOwners(via)).length > 0 && alive.current) setKeeper(via);
        return;
      } catch (e) {
        if (e instanceof ApiError && e.status !== 502) return;
        await new Promise((r) => setTimeout(r, 1000));
      }
    }
  };

  const create = async () => {
    const url = relayFromCode(relayCode);
    setCreating(true);
    try {
      const c = await api.relayCheck(url);
      if (!c.ok) {
        setError(c.error ?? 'The relay did not answer');
        return;
      }
      setNet(await api.networkCreate(url, netName.trim()));
      setRelayCode('');
      setNetName('');
      setView('choose');
      setError(null);
      void loadSettings();
      reload();
    } catch (e) {
      setError(errMsg(e));
    } finally {
      setCreating(false);
    }
  };

  const leave = async () => {
    try {
      await api.networkLeave();
      setError(null);
    } catch (e) {
      setError(errMsg(e));
    }
    setConfirmLeave(false);
    setShowRelay(false);
    pairing.reset();
    setView('choose');
    void loadNet();
    void loadSettings();
    reload();
  };

  const saveName = async () => {
    setRenaming(false);
    if (rename.trim() === (net?.name ?? '')) return;
    await save({ network_name: rename });
    void loadNet();
  };

  const act = async (f: () => Promise<void>) => {
    try {
      await f();
      setError(null);
    } catch (e) {
      setError(errMsg(e));
    }
    reload();
  };

  const self = nodes.find((n) => n.is_self);
  const selfName = settings?.node_name || self?.name || 'this device';
  const members = nodes.filter((n) => !n.is_self);
  const stores = members.filter((n) => n.private === 'stores' || n.stores || n.node_id === keeper);
  const named = settings?.node_name != null;
  const deviceCard = settings && (
    <div className={`${card} flex items-center gap-3 p-3`}>
      <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-slate-100 text-slate-600">
        <Monitor size={18} />
      </span>
      <div className="flex min-w-0 flex-1 flex-col gap-1">
        <span className="text-xs text-slate-500">This device, as others see it</span>
        <NameForm
          key={settings.node_name ?? ''}
          initial={settings.node_name ?? settings.suggested_name}
          label="Node name"
          submit="Save name"
          onlyWhenChanged={named}
          onSave={async (n) => {
            setSettings(await api.patchSettings({ node_name: n }));
            setError(null);
          }}
        />
      </div>
    </div>
  );
  const errorLine = error && <span className="text-sm text-red-500">{error}</span>;

  if (!net) return <section aria-labelledby="settings-network" className="flex flex-col gap-4">{errorLine}</section>;

  if (!net.joined) {
    const back = (
      <button
        aria-label="Back"
        onClick={toChoice}
        className="-ml-2 flex h-10 w-fit items-center gap-1 rounded-lg px-2 text-sm text-slate-500 hover:text-slate-800"
      >
        <ChevronLeft size={16} />
        Back
      </button>
    );
    if (view === 'join' || pairing.active) {
      return (
        <section aria-labelledby="settings-network" className="flex max-w-xl flex-col gap-4">
          {!pairing.active && back}
          <h2 id="settings-network" className={h2}>
            Join a network
          </h2>
          {pairing.active ? (
            <PairingCard pairing={pairing} selfName={selfName} members={members} />
          ) : (
            <JoinForm
              onJoin={(c) => pairing.join(c, settings?.node_name ?? '')}
              onRelayCode={(c) => {
                setRelayCode(c);
                setView('create');
              }}
            />
          )}
          {errorLine}
        </section>
      );
    }
    if (view === 'recover') {
      return (
        <section aria-labelledby="settings-network" className="flex max-w-xl flex-col gap-4">
          {back}
          <h2 id="settings-network" className={h2}>
            Get back in
          </h2>
          <Recover
            relay={settings?.relay_url ?? ''}
            onJoined={(via) => {
              setView('choose');
              setBackIn(true);
              void findCopies(via);
              setError(null);
              void loadNet();
              void loadSettings();
              reload();
            }}
          />
        </section>
      );
    }
    if (view === 'create') {
      const ok = classifyCode(relayCode) === 'relay';
      return (
        <section aria-labelledby="settings-network" className="flex max-w-xl flex-col gap-4">
          {back}
          <div className="flex flex-col gap-1">
            <h2 id="settings-network" className={h2}>
              Create a network
            </h2>
            <p className="text-sm text-slate-500">
              Devices find each other through your relay. Its code is in the relay log after the first start.
            </p>
          </div>
          <textarea
            aria-label="Relay code"
            // Settings opens at its top: focus brings the form into view.
            autoFocus={sent !== null}
            placeholder="relay.example.com?key=..."
            rows={3}
            value={relayCode}
            onChange={(e) => setRelayCode(e.target.value)}
            className={area}
          />
          <input
            aria-label="Network name"
            placeholder={codeHost(relayCode) || 'Network name'}
            value={netName}
            onChange={(e) => setNetName(e.target.value)}
            className={input}
          />
          <button disabled={!ok || creating} onClick={() => void create()} className={primary}>
            {creating ? 'Checking the relay...' : 'Create network'}
          </button>
          {errorLine}
          <p className="text-sm text-slate-500">
            Got a code from another device instead?{' '}
            <button onClick={() => setView('join')} className="text-indigo-500 underline-offset-2 hover:underline">
              Join a network
            </button>
          </p>
        </section>
      );
    }
    return (
      <section aria-labelledby="settings-network" className="flex max-w-xl flex-col gap-4">
        <div className="flex flex-col gap-1">
          <h2 id="settings-network" className={h2}>
            This device is not in a network
          </h2>
          <p className="text-sm text-slate-500">Connect it to your other devices to see their chats and files here.</p>
        </div>
        {net.removed_by && (
          <div className={`${card} flex items-center gap-3 p-3 text-sm text-slate-600`}>
            <span className="min-w-0 flex-1">Removed from the network by {net.removed_by}</span>
            <button
              aria-label="Dismiss"
              onClick={() => void act(async () => {
                await api.networkDismiss();
                setNet({ ...net, removed_by: null });
              })}
              className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg text-slate-400 hover:bg-slate-100 hover:text-slate-700 max-md:h-11 max-md:w-11"
            >
              <X size={15} />
            </button>
          </div>
        )}
        {deviceCard}
        <button
          aria-label="Join a network"
          disabled={!named}
          onClick={() => setView('join')}
          className={`${choice} border-indigo-500 bg-indigo-50 hover:bg-indigo-100 disabled:opacity-40`}
        >
          <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-indigo-500 text-slate-50">
            <LogIn size={19} />
          </span>
          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="font-semibold text-slate-800">Join a network</span>
            <span className="text-sm text-slate-600">Your other devices already use Octo</span>
          </span>
          <ChevronRight size={16} className="shrink-0 text-indigo-500" />
        </button>
        <button
          aria-label="Create a network"
          disabled={!named}
          onClick={() => setView('create')}
          className={`${choice} border-slate-200 bg-white hover:bg-slate-100 disabled:opacity-40`}
        >
          <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-slate-100 text-slate-600">
            <Plus size={19} />
          </span>
          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="font-semibold text-slate-800">Create a network</span>
            <span className="text-sm text-slate-500">This is your first device and you have a relay</span>
          </span>
          <ChevronRight size={16} className="shrink-0 text-slate-400" />
        </button>
        <button
          aria-label="Use the recovery phrase"
          disabled={!named}
          onClick={() => setView('recover')}
          className={`${choice} border-slate-200 bg-white hover:bg-slate-100 disabled:opacity-40`}
        >
          <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-slate-100 text-slate-600">
            <KeyRound size={19} />
          </span>
          <span className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="font-semibold text-slate-800">Use the recovery phrase</span>
            <span className="text-sm text-slate-500">No other device at hand</span>
          </span>
          <ChevronRight size={16} className="shrink-0 text-slate-400" />
        </button>
        {errorLine}
      </section>
    );
  }

  const devicesLabel = `${net.relay_host ?? 'No relay'} · ${net.devices} ${net.devices === 1 ? 'device' : 'devices'}`;
  return (
    <>
      <section aria-labelledby="settings-network" className="flex flex-col gap-4">
        <div className="flex items-center gap-3">
          <span className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-indigo-50 text-indigo-500">
            <NetworkIcon size={19} />
          </span>
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            {renaming ? (
              <input
                aria-label="Network name"
                autoFocus
                value={rename}
                placeholder={net.relay_host ?? 'Network name'}
                onChange={(e) => setRename(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter') void saveName();
                  if (e.key === 'Escape') setRenaming(false);
                }}
                onBlur={() => void saveName()}
                className={input}
              />
            ) : (
              <h2 id="settings-network" className={`${h2} truncate`}>
                {net.name}
              </h2>
            )}
            <span className="flex items-center gap-1.5 text-sm text-slate-500">
              {status?.active && (
                <span
                  role="img"
                  aria-label={status.online ? 'relay connected' : 'relay not connected'}
                  className={`h-1.5 w-1.5 shrink-0 rounded-full ${status.online ? 'bg-emerald-500' : 'bg-red-500'}`}
                />
              )}
              <span className="truncate">{devicesLabel}</span>
            </span>
          </div>
          <div
            ref={menuRef}
            className="relative"
            onKeyDown={(e) => {
              // Escape closes the menu only, not the whole Settings page.
              if (e.key === 'Escape' && menu) {
                e.stopPropagation();
                setMenu(false);
              }
            }}
          >
            <button
              aria-label="Network menu"
              aria-haspopup="menu"
              aria-expanded={menu}
              onClick={() => setMenu((v) => !v)}
              className="flex h-10 w-10 items-center justify-center rounded-lg border border-slate-200 bg-slate-100/50 text-slate-600 hover:bg-slate-100 max-md:h-11 max-md:w-11"
            >
              <MoreHorizontal size={18} />
            </button>
            {menu && (
              <div
                role="menu"
                aria-label="Network menu"
                className="absolute right-0 top-full z-20 mt-1 flex w-56 flex-col rounded-xl border border-slate-200 bg-white p-1.5 shadow-lg"
              >
                <button
                  role="menuitem"
                  onClick={() => {
                    setRename(net.name ?? '');
                    setRenaming(true);
                    setMenu(false);
                  }}
                  className={`${menuItem} text-slate-800`}
                >
                  Rename network
                </button>
                <button
                  role="menuitem"
                  onClick={() => {
                    setShowRelay((v) => !v);
                    setMenu(false);
                  }}
                  className={`${menuItem} text-slate-800`}
                >
                  Relay
                </button>
                <div className="mx-1.5 my-1 h-px bg-slate-200" />
                <button
                  role="menuitem"
                  onClick={() => {
                    setConfirmLeave(true);
                    setMenu(false);
                  }}
                  className={`${menuItem} text-red-400`}
                >
                  Leave network
                </button>
              </div>
            )}
          </div>
        </div>

        {confirmLeave && (
          <div className={`${card} flex flex-col gap-3 border-red-400 p-4`}>
            <span className="text-sm text-slate-800">
              Leave {net.name}? This device stops seeing the other devices and their chats. They keep the network.
            </span>
            <div className="flex justify-end gap-2">
              <button onClick={() => setConfirmLeave(false)} className={btn}>
                Stay
              </button>
              <button
                onClick={() => void leave()}
                className="flex h-10 items-center rounded-lg bg-red-500 px-3.5 text-sm font-semibold text-white hover:bg-red-400"
              >
                Leave
              </button>
            </div>
          </div>
        )}

        {showRelay && settings && (
          <div className={`${card} flex flex-col gap-3 p-4`}>
            <label className="flex flex-col gap-1.5">
              <span className="text-xs font-semibold text-slate-500">Relay address</span>
              <div className="flex gap-2">
                <input
                  aria-label="Relay address"
                  placeholder="relay.example.com"
                  value={address}
                  onChange={(e) => {
                    setAddress(e.target.value);
                    setChecked(null);
                  }}
                  onBlur={saveRelay}
                  className={`${input} flex-1`}
                />
                <button
                  aria-label="Check relay"
                  disabled={!relayUrl || checked === 'checking'}
                  onClick={() => void check()}
                  className={btn}
                >
                  Check
                </button>
              </div>
            </label>
            <label className="flex flex-col gap-1.5">
              <span className="text-xs font-semibold text-slate-500">Key</span>
              <div className="flex gap-2">
                <input
                  aria-label="Relay key"
                  placeholder="Relay key"
                  type={showKey ? 'text' : 'password'}
                  autoComplete="off"
                  value={relayKey}
                  onChange={(e) => {
                    setRelayKey(e.target.value);
                    setChecked(null);
                  }}
                  onBlur={saveRelay}
                  className={`${input} flex-1`}
                />
                <button
                  aria-label={showKey ? 'Hide key' : 'Show key'}
                  onClick={() => setShowKey((v) => !v)}
                  className={btn}
                >
                  {showKey ? <EyeOff size={15} /> : <Eye size={15} />}
                </button>
              </div>
            </label>
            <RelayLine status={status} checked={checked} />
          </div>
        )}

        {!named && deviceCard}

        {backIn && (
          <div className={`${card} flex flex-col gap-2 p-4`}>
            <span className="font-semibold text-slate-800">You are back in {net.name}</span>
            {stores.map((n) => (
              <span key={n.node_id} className="text-sm text-slate-500">
                {n.name} keeps encrypted copies of your Private files.
              </span>
            ))}
            <div className="flex flex-wrap justify-end gap-2">
              <button onClick={() => setBackIn(false)} className={btn}>
                Later
              </button>
              {stores.map((n) => (
                <button
                  key={n.node_id}
                  onClick={() => {
                    setBackIn(false);
                    useViewStore.getState().openDevice(n.node_id, 'overview', n.node_id === keeper);
                  }}
                  className={primary}
                >
                  Restore from {n.name}
                </button>
              ))}
            </div>
          </div>
        )}

        {members.length > 0 && (
          <ul aria-label="Devices" className="divide-y divide-slate-200 rounded-xl border border-slate-200 bg-white">
            {members.map((n) => (
              <li key={n.node_id}>
                <button
                  aria-expanded={opened === n.node_id}
                  onClick={() => setOpened(opened === n.node_id ? null : n.node_id)}
                  className="flex h-14 w-full items-center gap-3 px-4 text-left hover:bg-slate-100/50"
                >
                  <span aria-hidden="true" className={`h-2 w-2 shrink-0 rounded-full ${n.online ? 'bg-emerald-500' : 'bg-slate-300'}`} />
                  <span className="flex min-w-0 flex-1 items-baseline gap-2">
                    <span className="truncate font-semibold text-slate-800">{n.name}</span>{' '}
                    {n.online ? <span className="sr-only">Online</span> : <span className="text-xs text-slate-500">Offline</span>}
                  </span>
                  <AccessFlags n={n} />
                  <ChevronDown size={16} className={`shrink-0 text-slate-500 ${opened === n.node_id ? 'rotate-180' : ''}`} />
                </button>
                {opened === n.node_id && (
                  <div className="px-4 pb-4">
                    <DeviceControls n={n} selfName={selfName} guest={net.guest === true} act={act} />
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}

        {pairing.active && !adding ? (
          <PairingCard pairing={pairing} selfName={selfName} members={members} />
        ) : (
          <button
            disabled={!named || net.guest}
            aria-describedby={net.guest ? guestNote : undefined}
            onClick={() => {
              setWay('relay');
              setAdding(true);
            }}
            className="flex h-12 items-center justify-center gap-2 rounded-xl border border-dashed border-slate-300 text-sm font-semibold text-slate-800 hover:bg-slate-100 disabled:opacity-40"
          >
            <Plus size={17} />
            Add device
          </button>
        )}
        {net.guest && !pairing.active && (
          <span id={guestNote} className="text-sm text-slate-500">
            {GUEST_NOTE}
          </span>
        )}
        {!adding && errorLine}
        {adding && (
          <AddDevice
            pairing={pairing}
            net={net}
            selfName={selfName}
            members={members}
            error={error}
            onClose={() => setAdding(false)}
            way={way}
            setWay={setWay}
          />
        )}
        {net && !net.guest && <RecoveryPhrase nodes={nodes} selfName={selfName} />}
      </section>
    </>
  );
}

function RelayLine({ status, checked }: { status: RelayStatus | null; checked: Checked }) {
  let text = '';
  let tone: 'ok' | 'bad' | 'idle' = 'idle';
  if (checked === 'checking') {
    text = 'Checking...';
  } else if (checked) {
    text = checked.ok ? 'Relay OK' : (checked.error ?? 'Relay check failed');
    tone = checked.ok ? 'ok' : 'bad';
  } else if (status?.active) {
    text = status.online ? 'Connected' : (status.error ?? 'Connecting...');
    tone = status.online ? 'ok' : status.error ? 'bad' : 'idle';
  }
  if (!text) return null;
  const dot = tone === 'ok' ? 'bg-emerald-500' : tone === 'bad' ? 'bg-red-500' : 'bg-slate-300';
  return (
    <div role="status" className="flex items-center gap-2 text-sm text-slate-600">
      <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${dot}`} />
      <span className="min-w-0 break-words">{text}</span>
    </div>
  );
}
