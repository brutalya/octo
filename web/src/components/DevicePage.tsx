import { useEffect, useState } from 'react';
import { api } from '../api/client';
import { useNodesStore } from '../stores/nodes';
import { splitRelay } from '../lib/relay';
import { useThreadsStore } from '../stores/threads';
import { useDevicesStore } from '../stores/devices';
import type { DeviceTab } from '../stores/view';
import { useDeviceChats } from '../lib/deviceChats';
import { deviceLink } from '../lib/deviceLink';
import { Spinner } from './Spinner';
import { StorageCard } from './StorageCard';
import { NameForm } from './DeviceName';
import { useChatRow } from './ThreadRow';
import { Dot, Row } from './Card';
import { btn, card } from '../lib/cardStyles';
import { SshAccess } from './SshPage';
import { ConnectOverRow, OwnWifiRow, WifiRow } from './Wifi';
import { NodeCard } from './NodeCard';
import { RelayCard } from './RelayCard';
import { DeviceTabs } from './DeviceTabs';
import { WebPorts } from './WebPorts';
import { formatAddress } from '../lib/sshAddress';
import { bestWay, signInKey, sshOf, useSshStore, type SshDevice } from '../stores/ssh';
import type { NodeInfo, RelayStatus, SettingsView } from '../api/types';

/** The relay's address, without its key or scheme. */
function relayHost(url: string): string {
  return splitRelay(url).address.split('?')[0].replace(/^wss?:\/\//i, '');
}

/** The tabs a device offers: chats only where this device may run agents. */
export function tabsOf(n: NodeInfo, allowed: boolean): ('overview' | 'chats')[] {
  return n.is_self || allowed ? ['overview', 'chats'] : ['overview'];
}

/** One device: how it is reached, and a tab per thing it offers. */
/** `seq` changes when the page is opened again, so what it shows is fetched afresh. */
export function DevicePage({ n, tab, seq = 0 }: { n: NodeInfo; tab: DeviceTab; seq?: number }) {
  const { allowed } = useDeviceChats();
  // What this device may do there can change on the other side: ask on open and while open.
  useEffect(() => {
    if (n.is_self || !n.online) return;
    void useDevicesStore.getState().refresh(n.node_id);
    const tick = setInterval(() => void useDevicesStore.getState().refresh(n.node_id), 20_000);
    return () => clearInterval(tick);
  }, [n.node_id, n.is_self, n.online, seq]);
  const tabs = tabsOf(n, allowed(n));
  const tried = useNodesStore((s) => s.trying.includes(n.node_id));
  const nodes = useNodesStore((s) => s.nodes);
  const ways = sshOf(n.node_id, nodes, useSshStore((s) => s.hosts));
  const how = [deviceLink(n, tried), ways[0] && `SSH ${formatAddress(ways[0].host)}`].filter(Boolean).join(' · ');

  return (
    <DeviceTabs name={n.name} how={how} tabs={tabs} tab={tab} ways={ways}>
      {(shown) => (shown === 'overview' ? <Overview key={`${n.node_id}-${seq}`} n={n} way={bestWay(ways)} own={ways.find((w) => w.from.is_self)} /> : <Chats n={n} />)}
    </DeviceTabs>
  );
}

/** `own`: the server as this device itself connects to it, which installing takes. */
function Overview({ n, way, own }: { n: NodeInfo; way?: SshDevice; own?: SshDevice }) {
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [relay, setRelay] = useState<RelayStatus | null>(null);
  const [guest, setGuest] = useState<boolean | null>(null);
  const [renaming, setRenaming] = useState(false);
  const self = useNodesStore((s) => s.nodes.find((x) => x.is_self));
  const tried = useNodesStore((s) => s.trying.includes(n.node_id));
  const access = useDevicesStore((s) => s.access[n.node_id]);

  useEffect(() => {
    let live = true;
    api.settings().then((s) => live && setSettings(s)).catch(() => {});
    // Unknown: show the storage card; the device refuses what this one may not do.
    api.network().then((v) => live && setGuest(v.guest === true)).catch(() => live && setGuest(false));
    const ask = () => void api.relayStatus().then((r) => live && setRelay(r)).catch(() => {});
    ask();
    const tick = setInterval(ask, 5000);
    return () => {
      live = false;
      clearInterval(tick);
    };
  }, [n.is_self]);

  const selfName = settings?.node_name || self?.name || 'this device';
  const unused = n.link?.over === 'wifi';
  // Over Wi-Fi the other device says nothing about the relay: this one's own link does.
  const ownRelay = n.is_self || n.link?.in_use === 'wifi';
  const relayLine = (() => {
    if (unused) return 'not used';
    if (!ownRelay) return n.online ? (n.link ? 'connected, in use' : 'connected') : tried ? 'connecting' : 'offline';
    if (!relay) return '';
    if (!relay.active) return 'not in a network';
    return relay.online ? 'connected' : (relay.error ?? 'connecting');
  })();
  const relayOn = !unused && (ownRelay ? relay?.online === true : n.online);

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
        {!n.is_self && access?.agents === false && (
          <span className="text-xs text-slate-500">
            Its chats are hidden: {n.name} does not let {selfName} run agents. Allow it on {n.name} in Settings, Network, {selfName}.
          </span>
        )}
      </section>
      {n.is_self && settings?.relay_url && (
        <section aria-label="Octo" className={card}>
          <h2 className="font-semibold text-slate-800">Octo</h2>
          <Row label="Relay">
            <span className="truncate">{relayHost(settings.relay_url)}</span>
          </Row>
        </section>
      )}
      {own && <NodeCard key={`node ${own.key} ${signInKey(own)}`} d={own} member={n} />}
      {own && <RelayCard key={`relay ${own.key} ${signInKey(own)}`} d={own} />}
      <section aria-label="Connection" className={card}>
        <h2 className="font-semibold text-slate-800">Connection</h2>
        {n.link && <ConnectOverRow n={n} link={n.link} />}
        {n.link && <WifiRow name={n.name} link={n.link} />}
        {n.is_self && <OwnWifiRow />}
        <Row
          label="Relay"
          action={
            !n.is_self && !n.online && !tried && !unused && (
              <button onClick={() => useNodesStore.getState().reconnect(n.node_id)} className={btn}>Reconnect</button>
            )
          }
        >
          {tried && !relayOn && !unused ? <Spinner /> : <Dot on={relayOn} />}
          <span className="min-w-0 break-words">{relayLine}</span>
        </Row>
        {!n.is_self && <SshAccess n={n} />}
      </section>
      {guest === false && <StorageCard n={n} selfName={selfName} />}
      {way && <WebPorts key={`${way.key} ${formatAddress(way.host)}`} d={way} />}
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
