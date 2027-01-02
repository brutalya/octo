import { useEffect, useState } from 'react';
import { ChevronDown, ChevronRight, Plus, Search, Settings, X } from 'lucide-react';
import { SettingsModal } from './SettingsModal';
import { useUpdateStore } from '../stores/update';
import { Spinner } from './Spinner';
import { useNodesStore } from '../stores/nodes';
import { AllChats } from './AllChats';
import { PinnedRow } from './PinnedRow';
import { api } from '../api/client';
import { useThreadsStore } from '../stores/threads';
import { useDevicesStore } from '../stores/devices';
import { connectors, sshKey, sshOnly, useSshStore, type SshDevice } from '../stores/ssh';
import { useTerminalsStore } from '../stores/terminals';
import { usePortsStore } from '../stores/ports';
import { portTab, terminalTab, useViewStore } from '../stores/view';
import { useDeviceChats } from '../lib/deviceChats';
import { terminalOf, usePinsStore } from '../stores/pins';
import { Logo } from './Logo';
import type { NetworkView, Window as Pin } from '../api/types';
import { moveTo } from '../lib/screens';

const COLLAPSED = 'octo.collapsed';
const DEVICES = 'group:devices';
const PINNED = 'group:pinned';

function storedCollapsed(): string[] {
  try {
    const v: unknown = JSON.parse(localStorage.getItem(COLLAPSED) ?? '[]');
    return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
  } catch {
    return [];
  }
}

function Fold({ open, label, onClick }: { open: boolean; label: string; onClick: () => void }) {
  return (
    <button
      aria-label={label}
      aria-expanded={open}
      onClick={onClick}
      className="flex h-9 w-6 shrink-0 items-center justify-center rounded-md text-slate-400 hover:text-slate-800 max-md:h-11 max-md:w-9"
    >
      {open ? <ChevronDown size={14} /> : <ChevronRight size={14} />}
    </button>
  );
}

export function Sidebar({ onNavigate, onClose }: { onNavigate?: () => void; onClose?: () => void } = {}) {
  const error = useThreadsStore((s) => s.error);
  const pinError = usePinsStore((s) => s.error);
  const { nodes, self, multi, allowed, listOf, goTo, openId } = useDeviceChats();
  const trying = useNodesStore((s) => s.trying);
  const pins = usePinsStore((s) => s.pins);
  const lists = useDevicesStore((s) => s.lists);
  const activeId = useThreadsStore((s) => s.activeId);
  const settingsOpen = useViewStore((s) => s.settings);
  const update = useUpdateStore((s) => s.view?.update.state === 'available');
  useEffect(() => useUpdateStore.getState().watch(), []);
  const page = useViewStore((s) => s.page);
  /** All chats screen: undefined = closed, null = every device, else that device's chip. */
  const [all, setAll] = useState<string | null | undefined>(undefined);
  const [net, setNet] = useState<NetworkView | null>(null);
  const [collapsed, setCollapsed] = useState<string[]>(storedCollapsed);

  // Other devices' chats: on open, when devices come and go, and every 20 s.
  const reach = nodes.map((n) => `${n.node_id}:${n.online}`).join(',');
  // The network line again when a device joins or leaves.
  const members = nodes.map((n) => n.node_id).join(',');
  useEffect(() => {
    api.network().then((n) => setNet(n.joined ? n : null)).catch(() => {});
  }, [members]);

  useEffect(() => {
    void usePinsStore.getState().load();
  }, []);

  // Pins of a device that left the network go (the device drops them too).
  useEffect(() => {
    if (members) usePinsStore.getState().forgetDevices(members.split(','));
  }, [members]);

  useEffect(() => {
    void useDevicesStore.getState().load();
    const tick = setInterval(() => void useDevicesStore.getState().load(), 20_000);
    return () => clearInterval(tick);
  }, [reach]);

  // After the access answers are in: they say which devices share their servers with this one.
  const access = useDevicesStore((s) => s.access);
  const via = connectors(nodes, access).map((n) => n.node_id).join(',');
  useEffect(() => {
    if (!via) return;
    void useSshStore.getState().load();
    const tick = setInterval(() => void useSshStore.getState().load(), 20_000);
    return () => clearInterval(tick);
  }, [via]);
  const hosts = useSshStore((s) => s.hosts);
  const servers = sshOnly(nodes, hosts);
  const terms = useTerminalsStore((s) => s.terms);

  /** The server of a pinned terminal or port and the page it is on; null when it is not known (any more). */
  const serverAt = (p: Pin): { d: SshDevice; page: string; device: string } | null => {
    const from = nodes.find((x) => x.node_id === p.device_id);
    const host = hosts[p.device_id]?.find((h) => h.id === terminalOf(p.ref).host);
    if (!from || !host) return null;
    const key = sshKey(from, host);
    const n = nodes.find((x) => x.node_id === host.device_id);
    return { d: { key, from, host }, page: n?.node_id ?? key, device: n?.name ?? host.name };
  };
  /** The page a pin is on. */
  const pageOf = (p: Pin): string | undefined =>
    p.kind === 'chat' || hosts[p.device_id] === undefined ? p.device_id : serverAt(p)?.page;

  const collapse = (id: string) => {
    const next = collapsed.includes(id) ? collapsed.filter((x) => x !== id) : [...collapsed, id];
    setCollapsed(next);
    try {
      localStorage.setItem(COLLAPSED, JSON.stringify(next));
    } catch {
      // storage unavailable
    }
  };

  /** A pin as the sidebar shows it, or null when it has nothing to show. */
  const shown = (p: Pin) => {
    const n = nodes.find((x) => x.node_id === p.device_id);
    if (!n) return null;
    const offline = !n.is_self && !n.online;
    if (p.kind !== 'chat') {
      const at = serverAt(p);
      if (!at) {
        // Its device has not told its servers yet, or the server was removed.
        if (hosts[p.device_id] !== undefined) return null;
        return { p, device: n.name, title: p.label ?? p.title, offline, active: false, open: () => useViewStore.getState().openDevice(n.node_id) };
      }
      const { name } = terminalOf(p.ref);
      if (p.kind === 'port') {
        const port = Number(name);
        return {
          p,
          device: at.device,
          title: p.label ?? `:${port}`,
          offline,
          active: page?.device === at.page && page.tab === portTab(`${at.d.key}/${port}`),
          open: () => useViewStore.getState().openDevice(at.page, portTab(usePortsStore.getState().open(at.d, port))),
        };
      }
      const t = terms.find((x) => x.server === at.d.key && x.name === name);
      return {
        p,
        device: at.device,
        title: p.label ?? name,
        offline,
        active: t !== undefined && page?.device === at.page && page.tab === terminalTab(t.key),
        open: () =>
          moveTo(async () => {
            const key = await useTerminalsStore.getState().openNamed(at.d, name);
            useViewStore.getState().showPage(at.page, terminalTab(key));
          }),
      };
    }
    // Chats of a device that no longer lets this one run agents stay pinned but hidden.
    if (multi && !allowed(n)) return null;
    const here = n.node_id === openId;
    const t = listOf(n.node_id).find((x) => x.id === p.ref);
    // A chat its device no longer lists is gone.
    if (!t && (here || lists[n.node_id] !== undefined)) return null;
    const title = p.label ?? (t?.title || p.title || 'Untitled');
    return {
      p,
      device: n.name,
      title,
      offline,
      active: here && activeId === p.ref && !page,
      open: () => {
        moveTo(() => {
          goTo(n);
          useThreadsStore.getState().select(p.ref);
          useViewStore.getState().closePage();
        });
      },
    };
  };
  const rows = (list: Pin[], showDevice: boolean) =>
    list.flatMap((p) => {
      const s = shown(p);
      if (!s) return [];
      return [
        <PinnedRow
          key={`${p.device_id}/${p.kind}/${p.ref}`}
          pin={p}
          title={s.title}
          device={s.device}
          showDevice={showDevice}
          offline={s.offline}
          active={s.active}
          onOpen={() => {
            s.open();
            onNavigate?.();
          }}
        />,
      ];
    });
  const global = rows(pins.filter((p) => p.place === 'pinned'), true);
  const pinnedOpen = !collapsed.includes(PINNED);

  // This device first, then the members: online before offline.
  const devices = [
    ...(self ? [self] : []),
    ...nodes.filter((n) => !n.is_self && n.online),
    ...nodes.filter((n) => !n.is_self && !n.online),
  ];
  const devicesOpen = !collapsed.includes(DEVICES);

  return (
    <aside
      className={`flex h-full shrink-0 flex-col gap-3 border-slate-200 bg-white p-3 ${
        onClose ? 'w-full' : 'w-64 border-r'
      }`}
    >
      <div className="flex items-center gap-2">
        {onClose && (
          <button
            aria-label="Close menu"
            onClick={onClose}
            className="flex h-11 w-11 shrink-0 items-center justify-center rounded-lg text-slate-500 hover:bg-slate-100 hover:text-slate-800"
          >
            <X size={18} />
          </button>
        )}
        <div className="flex min-w-0 flex-1 flex-col pl-1">
          <span className="flex items-center gap-1.5 text-base font-semibold text-slate-800">
            <Logo className="h-4 w-auto shrink-0" />
            Octo
          </span>
          {net && (
            <span className="truncate text-xs text-slate-500">
              {net.name} · {net.devices} {net.devices === 1 ? 'device' : 'devices'}
            </span>
          )}
        </div>
        <button
          aria-label="New chat"
          onClick={() => {
            useThreadsStore.getState().openMenu(true);
            onNavigate?.();
          }}
          className="flex h-10 w-10 shrink-0 items-center justify-center rounded-lg bg-indigo-500 text-slate-50 hover:bg-indigo-400 max-md:h-11 max-md:w-11"
        >
          <Plus size={18} strokeWidth={2.4} />
        </button>
      </div>
      {all !== undefined ? (
        <AllChats
          device={all}
          onBack={() => setAll(undefined)}
          onNavigate={() => {
            setAll(undefined);
            useViewStore.getState().closePage();
            onNavigate?.();
          }}
        />
      ) : (
        <>
          <button
            onClick={() => setAll(null)}
            className="flex h-9 shrink-0 items-center gap-2 rounded-lg border border-slate-200 bg-slate-50 px-2.5 text-left text-sm text-slate-400 hover:border-slate-300 max-md:h-11"
          >
            <Search size={14} />
            Search all chats
          </button>
          <nav className="-mx-1 flex-1 overflow-y-auto px-1">
            {global.length > 0 && (
              <section className="mb-2">
                <div className="flex items-center">
                  <Fold open={pinnedOpen} label="Pinned" onClick={() => collapse(PINNED)} />
                  <h3 className="text-[11px] font-semibold uppercase tracking-wider text-slate-400">Pinned</h3>
                  {!pinnedOpen && <span className="ml-auto pr-2 text-xs text-slate-400">{global.length}</span>}
                </div>
                {pinnedOpen && (
                  <ul aria-label="Pinned" className="flex flex-col gap-0.5">
                    {global}
                  </ul>
                )}
              </section>
            )}
            <section>
              <div className="flex items-center">
                <Fold open={devicesOpen} label="Devices" onClick={() => collapse(DEVICES)} />
                <h3 className="text-[11px] font-semibold uppercase tracking-wider text-slate-400">Devices</h3>
              </div>
              {devicesOpen && (
                <ul aria-label="Devices" className="flex flex-col gap-0.5">
                  {devices.map((n) => {
                    const offline = !n.is_self && !n.online;
                    const tried = offline && trying.includes(n.node_id);
                    const state = n.is_self ? 'this device' : n.online ? 'online' : tried ? 'connecting' : 'offline';
                    const shut = collapsed.includes(n.node_id);
                    const pinned = rows(pins.filter((p) => p.place === 'device' && pageOf(p) === n.node_id), false);
                    const current = page?.device === n.node_id;
                    return (
                      <li key={n.node_id}>
                        <div className={`flex items-center rounded-lg ${current ? 'bg-slate-100' : 'hover:bg-slate-100/60'}`}>
                          <Fold open={!shut} label={`Pinned on ${n.name}`} onClick={() => collapse(n.node_id)} />
                          <button
                            aria-label={`${n.name}, ${state}`}
                            aria-current={current ? 'page' : undefined}
                            onClick={() => {
                              useViewStore.getState().openDevice(n.node_id);
                              onNavigate?.();
                            }}
                            className="flex h-9 min-w-0 flex-1 items-center gap-2 pr-2 text-left max-md:h-11"
                          >
                            <span className={`truncate text-sm font-semibold ${offline ? 'text-slate-400' : 'text-slate-800'}`}>
                              {n.name}
                            </span>
                            {n.is_self && <span className="truncate text-xs text-slate-400">this device</span>}
                            {tried && (
                              <span className="ml-auto flex shrink-0 items-center gap-1.5 text-xs text-slate-400">
                                <Spinner />
                                connecting
                              </span>
                            )}
                            {!offline && <span aria-hidden="true" className="ml-auto h-1.5 w-1.5 shrink-0 rounded-full bg-emerald-500" />}
                          </button>
                          {offline && !tried && (
                            <>
                              <button
                                aria-label={`Reconnect ${n.name}`}
                                onClick={() => useNodesStore.getState().reconnect(n.node_id)}
                                className="flex h-9 shrink-0 items-center px-2 text-xs text-slate-600 hover:text-slate-800 max-md:h-11 max-md:text-sm"
                              >
                                Reconnect
                              </button>
                              <span aria-hidden="true" className="ml-1 mr-2 h-1.5 w-1.5 shrink-0 rounded-full bg-slate-300" />
                            </>
                          )}
                        </div>
                        {!shut && pinned.length > 0 && (
                          <ul aria-label={`Pinned on ${n.name}`} className="flex flex-col gap-0.5 pl-4">
                            {pinned}
                          </ul>
                        )}
                      </li>
                    );
                  })}
                  {servers.map((d) => {
                    const shut = collapsed.includes(d.key);
                    const pinned = rows(pins.filter((p) => p.place === 'device' && pageOf(p) === d.key), false);
                    const current = page?.device === d.key;
                    return (
                      <li key={d.key}>
                        <div className={`flex items-center rounded-lg ${current ? 'bg-slate-100' : 'hover:bg-slate-100/60'}`}>
                          <Fold open={!shut} label={`Pinned on ${d.host.name}`} onClick={() => collapse(d.key)} />
                          <button
                            aria-label={`${d.host.name}, SSH only`}
                            aria-current={current ? 'page' : undefined}
                            onClick={() => {
                              useViewStore.getState().openDevice(d.key);
                              onNavigate?.();
                            }}
                            className="flex h-9 min-w-0 flex-1 items-center gap-2 pr-2 text-left max-md:h-11"
                          >
                            <span className="truncate text-sm font-semibold text-slate-800">{d.host.name}</span>
                            <span className="shrink-0 text-xs text-slate-400">SSH only</span>
                          </button>
                        </div>
                        {!shut && pinned.length > 0 && (
                          <ul aria-label={`Pinned on ${d.host.name}`} className="flex flex-col gap-0.5 pl-4">
                            {pinned}
                          </ul>
                        )}
                      </li>
                    );
                  })}
                  <li>
                    <button
                      onClick={() => useViewStore.getState().openAdd(true)}
                      className="flex h-9 w-full items-center gap-2 rounded-lg px-2 text-left text-sm text-slate-500 hover:bg-slate-100/60 hover:text-slate-800 max-md:h-11"
                    >
                      <Plus size={14} />
                      Add device
                    </button>
                  </li>
                </ul>
              )}
            </section>
          </nav>
        </>
      )}
      {error && <div className="px-1 text-xs text-red-500">{error}</div>}
      {pinError && <div className="px-1 text-xs text-red-500">{pinError}</div>}
      <button
        onClick={() => useViewStore.getState().openSettings(true)}
        className="flex h-10 items-center gap-2.5 rounded-lg px-2.5 text-sm text-slate-600 hover:bg-slate-100 hover:text-slate-800 max-md:h-12"
      >
        <Settings size={16} />
        Settings{' '}
        {update && <span className="ml-auto text-xs text-indigo-500">Update</span>}
      </button>
      {settingsOpen && <SettingsModal onClose={() => useViewStore.getState().openSettings(false)} />}
    </aside>
  );
}
