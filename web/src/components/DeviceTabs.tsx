import { lazy, Suspense, useCallback, useEffect, useRef, useState, type ReactNode } from 'react';
import { Globe, MessageSquare, MoreHorizontal, Plus, SquareTerminal, type LucideIcon } from 'lucide-react';
import { PortView } from './PortView';
import { RenameBox } from './RenameBox';
import { pinChoices } from './ThreadRow';
import { useClickOutside } from '../lib/useClickOutside';
import { useLongPress } from '../lib/useLongPress';
import { portWindow, terminalWindow, usePinsStore, type WindowRef } from '../stores/pins';
import { usePortsStore } from '../stores/ports';
import { bestWay, type SshDevice } from '../stores/ssh';
import { useTerminalsStore } from '../stores/terminals';
import { portTab, terminalTab, useViewStore, type DeviceTab } from '../stores/view';

// The emulator is large and most pages do not need it.
const TerminalView = lazy(() => import('./TerminalView'));

const LABEL = { overview: 'Overview', chats: 'Chats' };
const tabClass = (on: boolean) =>
  `flex h-10 shrink-0 items-center gap-1.5 whitespace-nowrap border-b-2 px-3 text-sm ${
    on ? 'border-indigo-500 font-medium text-slate-800' : 'border-transparent text-slate-500 hover:text-slate-800'
  }`;

/**
 * The page of a device: its name, a tab per thing it offers and one per terminal and web port on it.
 * `ways`: how it is reached by SSH.
 */
export function DeviceTabs({ name, how, tabs, tab, ways, children }: {
  name: string;
  how: string;
  tabs: ('overview' | 'chats')[];
  tab: DeviceTab;
  ways: SshDevice[];
  children: (tab: 'overview' | 'chats') => ReactNode;
}) {
  const all = useTerminalsStore((s) => s.terms);
  const terms = all.filter((t) => ways.some((w) => w.key === t.server));
  const term = terms.find((t) => terminalTab(t.key) === tab);
  const wayOf = (server?: string) => ways.find((w) => w.key === server);
  const way = wayOf(term?.server);
  const ports = usePortsStore((s) => s.ports).filter((p) => ways.some((w) => w.key === p.server));
  const port = ports.find((p) => portTab(p.key) === tab);
  // A page shown once stays loaded while the device's page is open.
  const [seen, setSeen] = useState<string[]>([]);
  if (port && !seen.includes(port.key)) setSeen([...seen, port.key]);
  const other = term !== undefined || port !== undefined;
  const plain = tabs.find((t) => t === tab) ?? 'overview';

  // Terminals opened from another device show up here too.
  const latest = useRef(ways);
  useEffect(() => {
    latest.current = ways;
  });
  const servers = ways.map((w) => w.key).join(',');
  useEffect(() => {
    if (!servers) return;
    const load = () => void useTerminalsStore.getState().load(latest.current);
    load();
    const tick = setInterval(load, 20_000);
    return () => clearInterval(tick);
  }, [servers]);

  const go = (t: DeviceTab) => useViewStore.getState().setTab(t);
  const add = () => {
    const d = bestWay(ways);
    if (d) go(terminalTab(useTerminalsStore.getState().open(d)));
  };

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="relative flex flex-col border-b border-slate-200 bg-white px-4 pt-2 max-md:px-2 max-md:pt-0">
        <h1 className="truncate text-sm font-semibold text-slate-800 max-md:hidden">{name}</h1>
        <span className="truncate text-xs text-slate-500 max-md:hidden">{how}</span>
        <div className="-mb-px mt-1.5 flex items-center">
          <div role="tablist" aria-label={name} className="flex min-w-0 gap-1 overflow-x-auto [scrollbar-width:none]">
            {tabs.map((t) => (
              <button key={t} role="tab" aria-selected={!other && plain === t} onClick={() => go(t)} className={tabClass(!other && plain === t)}>
                {t === 'chats' && <MessageSquare size={14} />}
                {LABEL[t]}
              </button>
            ))}
            {terms.map((t) => {
              const d = wayOf(t.server) as SshDevice;
              return (
                <WindowTab
                  key={t.key}
                  what="Terminal"
                  icon={SquareTerminal}
                  name={t.name}
                  window={terminalWindow(d.from.node_id, d.host.id, t.name)}
                  device={name}
                  on={t === term}
                  onOpen={() => go(terminalTab(t.key))}
                  onRename={(to) => useTerminalsStore.getState().rename(t.key, to)}
                  onClose={() => useTerminalsStore.getState().close(t.key)}
                />
              );
            })}
            {ports.map((p) => {
              const d = wayOf(p.server) as SshDevice;
              return (
                <WindowTab
                  key={p.key}
                  what="Port"
                  icon={Globe}
                  name={`:${p.port}`}
                  window={portWindow(d.from.node_id, d.host.id, p.port)}
                  device={name}
                  on={p === port}
                  onOpen={() => go(portTab(p.key))}
                  onClose={() => usePortsStore.getState().close(p.key)}
                />
              );
            })}
          </div>
          {ways.length > 0 && (
            <button aria-label="New terminal" onClick={add} className="flex h-10 w-10 shrink-0 items-center justify-center text-slate-500 hover:text-slate-800">
              <Plus size={16} />
            </button>
          )}
        </div>
      </div>
      {ports.filter((p) => p === port || seen.includes(p.key)).map((p) => (
        <PortView key={p.key} tab={p} d={wayOf(p.server) as SshDevice} hidden={p !== port} />
      ))}
      {port ? null : term && way ? (
        <div role="tabpanel" aria-label={term.name} className="flex min-h-0 flex-1 flex-col">
          <Suspense fallback={null}>
            <TerminalView key={term.key} term={term} d={way} />
          </Suspense>
        </div>
      ) : (
        <div role="tabpanel" aria-label={LABEL[plain]} className="min-h-0 flex-1 overflow-y-auto">
          <div className="mx-auto flex max-w-2xl flex-col gap-4 px-6 py-6 max-md:px-3 max-md:py-4">{children(plain)}</div>
        </div>
      )}
    </div>
  );
}

const item = 'flex h-10 items-center rounded-lg px-3 text-left text-sm text-slate-800 hover:bg-slate-100';
const MENU_WIDTH = 224;

/** The tab of a terminal or a web port; its menu pins, renames and closes it. */
function WindowTab({ what, icon: Icon, name, window: w, device, on, onOpen, onRename, onClose }: {
  what: 'Terminal' | 'Port';
  icon: LucideIcon;
  name: string;
  window: WindowRef;
  device: string;
  on: boolean;
  onOpen: () => void;
  onRename?: (name: string) => void;
  onClose: () => void;
}) {
  const ref = useRef<HTMLDivElement>(null);
  /** Where the menu is: the row of tabs scrolls and would cut it off. */
  const [menu, setMenu] = useState<{ left: number; top: number } | null>(null);
  const [renaming, setRenaming] = useState(false);
  const close = useCallback(() => setMenu(null), []);
  useClickOutside(ref, menu !== null, close);
  const show = () => {
    const r = ref.current?.getBoundingClientRect();
    if (r) setMenu({ left: Math.max(8, Math.min(r.left, window.innerWidth - MENU_WIDTH - 8)), top: r.bottom + 4 });
  };
  const press = useLongPress(show);
  const pin = usePinsStore((s) => s.pins.find((p) => p.device_id === w.device_id && p.kind === w.kind && p.ref === w.ref));

  useEffect(() => {
    if (on) ref.current?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
  }, [on]);

  if (renaming) {
    return (
      <RenameBox
        label={`${what} name`}
        initial={name}
        maxLength={64}
        className="w-40"
        onDone={(to) => {
          setRenaming(false);
          if (to !== null) onRename?.(to);
        }}
      />
    );
  }
  const choose = (f: () => void) => () => {
    close();
    f();
  };
  return (
    <div ref={ref} role="none" className="flex shrink-0">
      <button
        role="tab"
        aria-selected={on}
        onClick={() => {
          if (!press.wasLong()) onOpen();
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          show();
        }}
        {...press.handlers}
        className={`${tabClass(on)} ${on ? 'pr-8' : ''}`}
      >
        <Icon size={14} />
        <span className="max-w-40 truncate">{name}</span>
      </button>
      {on && (
        <button
          aria-label={`${what} actions`}
          aria-haspopup="menu"
          aria-expanded={menu !== null}
          onClick={() => (menu ? close() : show())}
          className="-ml-8 flex h-10 w-8 items-center justify-center text-slate-400 hover:text-slate-800"
        >
          <MoreHorizontal size={15} />
        </button>
      )}
      {menu && (
        <div
          role="menu"
          aria-label={`${what} actions`}
          style={{ left: menu.left, top: menu.top, width: MENU_WIDTH }}
          className="fixed z-20 flex flex-col rounded-xl border border-slate-200 bg-white p-1 shadow-lg"
        >
          {pinChoices(pin?.place ?? null, device).map((c) => (
            <button
              key={c.label}
              role="menuitem"
              onClick={choose(() => {
                const pins = usePinsStore.getState();
                void (c.place === null ? pins.unpin(w.device_id, w.kind, w.ref) : pins.pin(w, c.place));
              })}
              className={item}
            >
              <span className="truncate">{c.label}</span>
            </button>
          ))}
          {onRename && <button role="menuitem" onClick={choose(() => setRenaming(true))} className={item}>Rename</button>}
          <button
            role="menuitem"
            onClick={choose(() => {
              onClose();
              if (on) useViewStore.getState().leaveTab();
            })}
            className="flex h-10 items-center rounded-lg px-3 text-left text-sm text-red-400 hover:bg-red-50"
          >
            Close
          </button>
        </div>
      )}
    </div>
  );
}
