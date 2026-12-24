import type React from 'react';
import { useEffect, useState } from 'react';
import { MessageSquare } from 'lucide-react';
import { api } from '../api/client';
import { useNodesStore } from '../stores/nodes';
import { splitRelay } from '../lib/relay';
import { useThreadsStore } from '../stores/threads';
import { useViewStore } from '../stores/view';
import { useDevicesStore } from '../stores/devices';
import type { DeviceTab } from '../stores/view';
import { useDeviceChats } from '../lib/deviceChats';
import { errMsg } from '../lib/format';
import { deviceLink } from '../lib/deviceLink';
import { Spinner } from './Spinner';
import { DeviceControls } from './DeviceControls';
import { NameForm } from './DeviceName';
import { useChatRow } from './ThreadRow';
import type { NodeInfo, RelayStatus, SettingsView } from '../api/types';

const card = 'flex flex-col gap-3 rounded-xl border border-slate-200 bg-white p-4';
const btn =
  'flex h-9 shrink-0 items-center justify-center rounded-lg border border-slate-300 px-3.5 text-sm text-slate-700 hover:bg-slate-100 max-md:h-11';

function Row({ label, children, action }: { label: string; children: React.ReactNode; action?: React.ReactNode }) {
  return (
    <div className="flex min-h-9 items-center gap-3">
      <span className="w-32 shrink-0 text-sm text-slate-500 max-md:w-24">{label}</span>
      <span className="flex min-w-0 flex-1 items-center gap-1.5 text-sm text-slate-800">{children}</span>
      {action}
    </div>
  );
}

function Dot({ on }: { on: boolean }) {
  return <span aria-hidden="true" className={`h-1.5 w-1.5 shrink-0 rounded-full ${on ? 'bg-emerald-500' : 'bg-slate-300'}`} />;
}

/** The relay's address, without its key or scheme. */
function relayHost(url: string): string {
  return splitRelay(url).address.split('?')[0].replace(/^wss?:\/\//i, '');
}

/** The tabs a device offers: chats only where this device may run agents. */
export function tabsOf(n: NodeInfo, allowed: boolean): DeviceTab[] {
  return n.is_self || allowed ? ['overview', 'chats'] : ['overview'];
}

const tabLabel: Record<DeviceTab, string> = { overview: 'Overview', chats: 'Chats' };

/** One device: how it is reached, and a tab per thing it offers. */
/** `seq` changes when the page is opened again, so what it shows is fetched afresh. */
export function DevicePage({ n, tab, keeper, seq = 0 }: { n: NodeInfo; tab: DeviceTab; keeper?: boolean; seq?: number }) {
  const { allowed } = useDeviceChats();
  // What this device may do there can change on the other side: ask on open and while open.
  useEffect(() => {
    if (n.is_self || !n.online) return;
    void useDevicesStore.getState().refresh(n.node_id);
    const tick = setInterval(() => void useDevicesStore.getState().refresh(n.node_id), 20_000);
    return () => clearInterval(tick);
  }, [n.node_id, n.is_self, n.online, seq]);
  const tabs = tabsOf(n, allowed(n));
  const shown = tabs.includes(tab) ? tab : 'overview';
  const tried = useNodesStore((s) => s.trying.includes(n.node_id));
  const how = deviceLink(n, tried);

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex flex-col border-b border-slate-200 bg-white px-4 pt-2 max-md:px-2 max-md:pt-0">
        <h1 className="truncate text-sm font-semibold text-slate-800 max-md:hidden">{n.name}</h1>
        <span className="truncate text-xs text-slate-500 max-md:hidden">{how}</span>
        <div role="tablist" aria-label={n.name} className="-mb-px mt-1.5 flex gap-1 overflow-x-auto [scrollbar-width:none]">
          {tabs.map((t) => (
            <button
              key={t}
              role="tab"
              aria-selected={shown === t}
              onClick={() => useViewStore.getState().setTab(t)}
              className={`flex h-10 shrink-0 items-center gap-1.5 whitespace-nowrap border-b-2 px-3 text-sm ${
                shown === t ? 'border-indigo-500 font-medium text-slate-800' : 'border-transparent text-slate-500 hover:text-slate-800'
              }`}
            >
              {t === 'chats' && <MessageSquare size={14} />}
              {tabLabel[t]}
            </button>
          ))}
        </div>
      </div>
      <div role="tabpanel" aria-label={tabLabel[shown]} className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-2xl flex-col gap-4 px-6 py-6 max-md:px-3 max-md:py-4">
          {shown === 'overview' ? <Overview key={`${n.node_id}-${seq}`} n={n} keeper={keeper} /> : <Chats n={n} />}
        </div>
      </div>
    </div>
  );
}

function Overview({ n, keeper }: { n: NodeInfo; keeper?: boolean }) {
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [relay, setRelay] = useState<RelayStatus | null>(null);
  const [guest, setGuest] = useState<boolean | null>(null);
  const [renaming, setRenaming] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const self = useNodesStore((s) => s.nodes.find((x) => x.is_self));
  const tried = useNodesStore((s) => s.trying.includes(n.node_id));

  useEffect(() => {
    let live = true;
    api.settings().then((s) => live && setSettings(s)).catch(() => {});
    // Unknown: show the controls; the device refuses what this one may not do.
    api.network().then((v) => live && setGuest(v.guest === true)).catch(() => live && setGuest(false));
    if (n.is_self) api.relayStatus().then((r) => live && setRelay(r)).catch(() => {});
    return () => {
      live = false;
    };
  }, [n.is_self]);

  const selfName = settings?.node_name || self?.name || 'this device';
  const act = async (f: () => Promise<void>) => {
    try {
      await f();
      setError(null);
    } catch (e) {
      setError(errMsg(e));
    }
    void useNodesStore.getState().load();
  };

  const relayLine = (() => {
    if (!n.is_self) return n.online ? 'connected' : tried ? 'connecting' : 'offline';
    if (!relay?.active) return 'not in a network';
    return relay.online ? 'connected' : (relay.error ?? 'connecting');
  })();
  const relayOn = n.is_self ? relay?.online === true : n.online;

  return (
    <>
      <section aria-label="Device" className={card}>
        <h2 className="font-semibold text-slate-800">Device</h2>
        {renaming && settings ? (
          <NameForm
            initial={settings.node_name ?? settings.suggested_name}
            label="Node name"
            submit="Save name"
            autoFocus
            onSave={async (name) => {
              setSettings(await api.patchSettings({ node_name: name }));
              setRenaming(false);
              void useNodesStore.getState().load();
            }}
          />
        ) : (
          <Row
            label="Name"
            action={n.is_self && settings && <button onClick={() => setRenaming(true)} className={btn}>Rename</button>}
          >
            <span className="truncate">{n.name}</span>
          </Row>
        )}
        {!n.is_self && guest !== null && (
          <DeviceControls
            key={n.node_id}
            n={n}
            selfId={self?.node_id ?? ''}
            selfName={selfName}
            guest={guest}
            act={act}
            keeper={keeper}
            onRemove={() => useViewStore.getState().closePage()}
          />
        )}
        {error && <span className="text-sm text-red-500">{error}</span>}
      </section>
      {n.is_self && settings?.relay_url && (
        <section aria-label="Octo" className={card}>
          <h2 className="font-semibold text-slate-800">Octo</h2>
          <Row label="Relay">
            <span className="truncate">{relayHost(settings.relay_url)}</span>
          </Row>
        </section>
      )}
      <section aria-label="Connection" className={card}>
        <h2 className="font-semibold text-slate-800">Connection</h2>
        <Row
          label="Relay"
          action={
            !n.is_self && !n.online && !tried && (
              <button onClick={() => useNodesStore.getState().reconnect(n.node_id)} className={btn}>Reconnect</button>
            )
          }
        >
          {tried && !relayOn ? <Spinner /> : <Dot on={relayOn} />}
          <span className="min-w-0 break-words">{relayLine}</span>
        </Row>
      </section>
    </>
  );
}

function Chats({ n }: { n: NodeInfo }) {
  const { listOf, reachable, goTo, openId } = useDeviceChats();
  const known = useDevicesStore((s) => n.node_id === openId || s.lists[n.node_id] !== undefined);
  const row = useChatRow();
  // The sidebar may be closed (phone drawer): keep the lists fresh while this tab is open.
  useEffect(() => {
    void useDevicesStore.getState().load();
    const tick = setInterval(() => void useDevicesStore.getState().load(), 20_000);
    return () => clearInterval(tick);
  }, []);
  const [query, setQuery] = useState('');
  const all = listOf(n.node_id);
  const q = query.trim().toLowerCase();
  const chats = q ? all.filter((t) => (t.title || 'Untitled').toLowerCase().includes(q)) : all;
  const online = reachable(n);
  const tried = useNodesStore((s) => s.trying.includes(n.node_id));

  return (
    <>
      <div className="flex items-center gap-3">
        <input
          type="search"
          aria-label={`Search chats on ${n.name}`}
          placeholder={`Search chats on ${n.name}`}
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className="h-10 min-w-0 flex-1 rounded-lg border border-slate-200 bg-white px-3 text-sm text-slate-800 outline-none placeholder:text-slate-400 focus:border-indigo-500"
        />
        <button
          disabled={!online}
          onClick={() => {
            goTo(n);
            useThreadsStore.getState().openMenu(true);
          }}
          className="flex h-10 shrink-0 items-center rounded-lg bg-indigo-500 px-3.5 text-sm font-semibold text-slate-50 hover:bg-indigo-400 disabled:opacity-40 max-md:h-11"
        >
          New chat on {n.name}
        </button>
      </div>
      {!online && <span className="text-sm text-slate-500">{tried ? `Connecting to ${n.name}` : `${n.name} is offline`}{all.length > 0 ? '; these are the last known chats.' : '.'}</span>}
      {chats.length > 0 ? (
        <ul aria-label={`Chats on ${n.name}`} className="flex flex-col gap-0.5 rounded-xl border border-slate-200 bg-white p-1">
          {chats.map((t) => row(n, t))}
        </ul>
      ) : (
        online && <span className="text-sm text-slate-500">{!known ? 'Loading chats' : q ? 'No chats match' : 'No chats yet'}</span>
      )}
    </>
  );
}
