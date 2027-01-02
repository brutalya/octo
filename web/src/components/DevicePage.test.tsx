import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, within, act, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { DevicePage } from './DevicePage';
import { useNodesStore } from '../stores/nodes';
import { useThreadsStore } from '../stores/threads';
import { useChatStore } from '../stores/chat';
import { useDevicesStore } from '../stores/devices';
import { usePinsStore } from '../stores/pins';
import { useViewStore } from '../stores/view';
import type { LanView, LinkView, NodeInfo, Thread, Window as Pin } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const nodes: NodeInfo[] = [
  { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null },
  { node_id: 'vps', name: 'Vps', is_self: false, online: true, trust: 'public', agents: false, private: 'none' },
  { node_id: 'pc', name: 'Pc', is_self: false, online: true, trust: 'full', agents: true, private: 'full' },
  { node_id: 'box', name: 'Box', is_self: false, online: true, trust: 'public', agents: false, private: 'stores' },
  { node_id: 'lap', name: 'Laptop', is_self: false, online: false, trust: 'full', agents: true, private: 'full', stores: true },
];
const now = Date.now();
const t = (id: string, title: string, ago = 0): Thread => ({
  id, title, provider: 'claude', space: 'public', approval: 'confirm', model: null, effort: null, cwd: null, origin: 'octo', context: null, created_at: 1, updated_at: now - ago,
});
const settings = { ollama_url: '', openrouter_api_key: null, history_char_budget: 1, relay_url: 'ws://relay.example.com/relay', node_name: 'Home', network_name: null, suggested_name: 'devbox' };

let f: ReturnType<typeof vi.fn>;
let network: unknown;
let relay: unknown;
let lan: LanView;
/** The device list as the server has it. */
let listed: NodeInfo[];
const calls = (m: string, u: string) =>
  f.mock.calls.filter((c) => c[0] === u && ((c[1] as RequestInit | undefined)?.method ?? 'GET') === m);
const bodyOf = (c: unknown[]) => JSON.parse((c[1] as RequestInit).body as string) as unknown;

/** The page as the app shows it: it follows the node list and the open page. */
function Harness() {
  const page = useViewStore((s) => s.page);
  const n = useNodesStore((s) => s.nodes.find((x) => x.node_id === page?.device));
  return page && n ? <DevicePage n={n} tab={page.tab} seq={page.seq} /> : <span>no page</span>;
}

async function open(id: string, tab: 'overview' | 'chats' = 'overview') {
  act(() => useViewStore.getState().openDevice(id, tab));
  render(<Harness />);
  if (tab === 'overview') await screen.findByRole('heading', { name: 'Device' });
}

const real = {
  select: useThreadsStore.getState().select,
  remove: useThreadsStore.getState().remove,
  nodeSelect: useNodesStore.getState().select,
};

/** Pins as the device has them. */
let served: Pin[] = [];
beforeEach(() => {
  served = [];
  localStorage.clear();
  network = { joined: true, name: 'Home net', relay_host: 'r', devices: 5, removed_by: null, guest: false };
  relay = { configured: true, active: true, online: true, error: null };
  lan = { on: true, port: 7879, error: null };
  listed = nodes;
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/api/windows/pins') {
      if (init?.method === 'PUT') served = JSON.parse(String(init.body)) as Pin[];
      return json(served);
    }
    if (url === '/api/network') return json(network);
    if (url === '/api/settings' && init?.method === 'PATCH') {
      const { lan: on } = JSON.parse(init.body as string) as { lan?: boolean };
      if (on !== undefined) lan = { on, port: on ? 7879 : null, error: null };
    }
    if (url === '/api/settings' && init?.method === 'PATCH') return json({ ...settings, ...JSON.parse(init.body as string) });
    if (url === '/api/settings') return json(settings);
    if (url === '/api/relay') return json(relay);
    if (url === '/api/lan') return json(lan);
    if (url === '/api/nodes') return json(listed);
    if (url === '/api/storage/box') return json({ on: true, reachable: true, old_version: false, used: 1024 ** 3, free: 1024 ** 3, done: 1, total: 1, waits: null });
    if (url.startsWith('/api/nodes/')) return new Response(null, { status: 204 });
    return json([]);
  });
  vi.stubGlobal('fetch', f);
  useThreadsStore.setState({ select: real.select, remove: real.remove, threads: [], activeId: null, menuOpen: false, error: null });
  useNodesStore.setState({ nodes, selectedId: null, select: real.nodeSelect });
  useDevicesStore.setState({
    lists: { pc: [t('p1', 'Relay', 1000), t('p2', 'Taxes', 2000), t('p3', 'Notes', 3000), t('p4', 'Old one', 4000)], lap: [t('x1', 'Last seen chat', 1)] },
    access: { pc: { agents: true, private_files: true }, lap: { agents: true, private_files: true }, vps: { agents: false, private_files: false } },
    load: async () => {},
    refresh: async () => {},
  });
  usePinsStore.getState().reset();
  useChatStore.setState({ streaming: {} });
  useViewStore.setState({ page: null, settings: false });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('Device page: header and tabs', () => {
  it('names the device and how it is reached; tabs come from what it offers', async () => {
    await open('pc');
    expect(screen.getByRole('heading', { level: 1, name: 'Pc' })).toBeInTheDocument();
    expect(screen.getByText('relay')).toBeInTheDocument();
    expect(screen.getAllByRole('tab').map((x) => x.textContent)).toEqual(['Overview', 'Chats']);
    expect(screen.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true');
    await userEvent.click(screen.getByRole('tab', { name: 'Chats' }));
    expect(useViewStore.getState().page?.tab).toBe('chats');
    expect(screen.getByRole('list', { name: 'Chats on Pc' })).toBeInTheDocument();
  });

  it('a device that does not let this one run agents has no Chats tab', async () => {
    await open('vps', 'chats');
    expect(screen.getAllByRole('tab').map((x) => x.textContent)).toEqual(['Overview']);
    expect(screen.getByRole('heading', { name: 'Device' })).toBeInTheDocument();
  });

  it('the device is asked what this one may do there on open and while the page is open', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const refresh = vi.fn(async () => {});
    useDevicesStore.setState({ refresh });
    await open('vps');
    expect(refresh).toHaveBeenCalledWith('vps');
    await act(async () => {
      vi.advanceTimersByTime(20_000);
    });
    expect(refresh).toHaveBeenCalledTimes(2);
  });

  it('Chats shows up once the device answers that agents are allowed', async () => {
    await open('vps');
    expect(screen.queryByRole('tab', { name: 'Chats' })).toBeNull();
    act(() => useDevicesStore.setState((s) => ({ access: { ...s.access, vps: { agents: true, private_files: false } } })));
    expect(screen.getByRole('tab', { name: 'Chats' })).toBeInTheDocument();
  });

  it('this device says so and always has Chats', async () => {
    await open('me');
    expect(screen.getByText('this device')).toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Chats' })).toBeInTheDocument();
  });
});

describe('Device page: stays until a chat is opened', () => {
  it('a chat the store picks by itself does not close the page', async () => {
    await open('me', 'chats');
    act(() => useThreadsStore.setState({ activeId: 'zz' }));
    expect(useViewStore.getState().page).not.toBeNull();
  });

  it('deleting the open chat of this device keeps the page', async () => {
    useThreadsStore.setState({ threads: [t('a', 'First'), t('b', 'Second')], activeId: 'a' });
    await open('me', 'chats');
    const row = screen.getByRole('button', { name: 'First' }).closest('li') as HTMLElement;
    await userEvent.click(within(row).getByRole('button', { name: 'Chat actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Confirm delete' }));
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('b'));
    expect(useViewStore.getState().page).not.toBeNull();
    expect(screen.getByRole('list', { name: 'Chats on Home' })).toBeInTheDocument();
  });
});

describe('Device page: Overview of this device', () => {
  it('shows its name, the relay it uses and the relay link', async () => {
    await open('me');
    const device = screen.getByRole('region', { name: 'Device' });
    expect(within(device).getByText('Home')).toBeInTheDocument();
    expect(await screen.findByText('relay.example.com/relay')).toBeInTheDocument();
    const conn = screen.getByRole('region', { name: 'Connection' });
    expect(await within(conn).findByText('connected')).toBeInTheDocument();
    // No access controls for itself.
    expect(screen.queryByRole('radiogroup')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Remove from network...' })).toBeNull();
  });

  it('the relay key never shows, also for an address without a scheme', async () => {
    const plain = { ...settings, relay_url: 'relay.example.com:8443/relay?key=s3cret' };
    f.mockImplementation(async (url: string) =>
      url === '/api/settings' ? json(plain) : url === '/api/network' ? json(network) : url === '/api/relay' ? json(relay) : json([]),
    );
    await open('me');
    expect(await screen.findByText('relay.example.com:8443/relay')).toBeInTheDocument();
    expect(document.body.textContent).not.toContain('s3cret');
  });

  it('renames with Enter; an empty name is refused inline', async () => {
    await open('me');
    await userEvent.click(await screen.findByRole('button', { name: 'Rename' }));
    const name = screen.getByLabelText('Node name');
    await userEvent.clear(name);
    await userEvent.type(name, '{Enter}');
    expect(screen.getByRole('alert')).toHaveTextContent('Enter a name');
    expect(calls('PATCH', '/api/settings')).toHaveLength(0);
    await userEvent.type(name, 'Box{Enter}');
    expect(bodyOf(calls('PATCH', '/api/settings')[0])).toEqual({ node_name: 'Box' });
    expect(await screen.findByRole('button', { name: 'Rename' })).toBeInTheDocument();
  });
});

describe('Device page: Overview of another device', () => {
  it('has no access controls (they are in Settings) and cannot be renamed from here', async () => {
    await open('vps');
    expect(within(screen.getByRole('region', { name: 'Connection' })).getByText('connected')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Rename' })).toBeNull();
    expect(screen.queryByRole('button', { name: 'Remove from network...' })).toBeNull();
    expect(screen.queryByRole('checkbox')).toBeNull();
  });

  it('says why its chats are hidden, only when it does not let this device run agents', async () => {
    const said = /^Its chats are hidden: Vps does not let Home run agents\. Allow it on Vps in Settings, Network, Home\.$/;
    await open('vps');
    act(() => useDevicesStore.setState({ access: { vps: { agents: true, private_files: false } } }));
    expect(screen.queryByText(said)).toBeNull();
    act(() => useDevicesStore.setState({ access: { vps: { agents: false, private_files: false } } }));
    expect(screen.getByText(said)).toBeInTheDocument();
  });

  it('has the storage card, but not on a guest', async () => {
    await open('box');
    expect(await screen.findByRole('region', { name: 'Private storage' })).toBeInTheDocument();
    expect(await screen.findByRole('button', { name: 'Turn off' })).toBeInTheDocument();
  });

  it('a guest has no storage card', async () => {
    network = { ...(network as object), guest: true };
    await open('box');
    await act(async () => {});
    expect(screen.queryByRole('region', { name: 'Private storage' })).toBeNull();
    expect(calls('GET', '/api/storage/box')).toHaveLength(0);
  });

  it('an offline device opens and says it is offline', async () => {
    await open('lap');
    expect(screen.getByText('relay · offline')).toBeInTheDocument();
    expect(within(screen.getByRole('region', { name: 'Connection' })).getByText('offline')).toBeInTheDocument();
  });

});

describe('Device page: the way to connect', () => {
  const link = (l: Partial<LinkView>): LinkView => ({ over: 'auto', in_use: 'wifi', wifi: true, wifi_problem: null, address: '192.168.1.20', ...l });
  const withLink = (id: string, l: Partial<LinkView>, online = true) => {
    listed = nodes.map((n) => (n.node_id === id ? { ...n, online, link: link(l) } : n));
    useNodesStore.setState({ nodes: listed });
  };
  const line = (label: string) => screen.getByText(label, { selector: 'span.w-32' }).parentElement;

  it('at home both ways are connected and Wi-Fi is in use', async () => {
    withLink('pc', {});
    await open('pc');
    expect(line('Wi-Fi')).toHaveTextContent('connected, in use');
    await waitFor(() => expect(line('Relay')).toHaveTextContent(/^Relayconnected$/));
    expect(screen.getByRole('button', { name: 'Automatic' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.queryByText('relay')).toBeNull();
  });

  it('the relay being down shows while Wi-Fi carries the connection', async () => {
    relay = { configured: true, active: true, online: false, error: 'cannot reach the relay' };
    withLink('pc', {});
    await open('pc');
    await waitFor(() => expect(line('Relay')).toHaveTextContent('cannot reach the relay'));
  });

  it.each([
    ['elsewhere', 'not on this network'],
    ['no_answer', 'no answer from 192.168.1.20'],
    ['off_here', 'off on this device'],
    ['off_there', 'no connection from Pc'],
    ['unknown', 'address not known yet'],
  ] as const)('away the relay is in use and Wi-Fi says why not: %s', async (wifi_problem, said) => {
    withLink('pc', { in_use: 'relay', wifi: false, wifi_problem });
    await open('pc');
    expect(line('Wi-Fi')).toHaveTextContent(said);
    expect(line('Relay')).toHaveTextContent('connected, in use');
  });

  it('the relay chosen by hand is saved and shown at once', async () => {
    withLink('pc', {});
    await open('pc');
    // The list still has the old choice for a moment.
    await userEvent.click(screen.getByRole('button', { name: 'Relay' }));
    expect(bodyOf(calls('PATCH', '/api/nodes/pc/connect-over')[0])).toEqual({ over: 'relay' });
    expect(screen.getByRole('button', { name: 'Relay' })).toHaveAttribute('aria-pressed', 'true');
    act(() => withLink('pc', { over: 'relay', in_use: 'relay', wifi: false }));
    expect(line('Wi-Fi')).toHaveTextContent('not used');
    expect(line('Relay')).toHaveTextContent('connected, in use');
  });

  it('a choice that is not saved goes back and says why', async () => {
    withLink('pc', {});
    await open('pc');
    await act(async () => {});
    f.mockImplementationOnce(async () => json({ error: 'disk is full' }, 500));
    await userEvent.click(screen.getByRole('button', { name: 'Wi-Fi' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('disk is full');
    expect(screen.getByRole('button', { name: 'Automatic' })).toHaveAttribute('aria-pressed', 'true');
  });

  it('only Wi-Fi and no answer: the device is offline and the relay is not used', async () => {
    withLink('pc', { over: 'wifi', in_use: null, wifi: false, wifi_problem: 'no_answer' }, false);
    await open('pc');
    expect(screen.getByText('Wi-Fi · offline')).toBeInTheDocument();
    expect(line('Wi-Fi')).toHaveTextContent('no answer from 192.168.1.20');
    expect(line('Relay')).toHaveTextContent('not used');
    expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
  });

  it('this device turns its direct connections off and on', async () => {
    await open('me');
    expect(await screen.findByText('on, port 7879')).toBeInTheDocument();
    expect(screen.queryByRole('group', { name: 'Connect over' })).toBeNull();
    const conn = within(screen.getByRole('region', { name: 'Connection' }));
    await userEvent.click(conn.getByRole('button', { name: 'Turn off' }));
    expect(bodyOf(calls('PATCH', '/api/settings')[0])).toEqual({ lan: false });
    expect(await conn.findByRole('button', { name: 'Turn on' })).toBeInTheDocument();
    expect(line('Wi-Fi')).toHaveTextContent('off');
  });

  it('this device says why its port could not be opened', async () => {
    lan = { on: true, port: null, error: 'permission denied' };
    await open('me');
    expect(await screen.findByText('permission denied')).toBeInTheDocument();
  });
});

describe('Device page: Chats', () => {
  it('lists every chat of the device with provider and age', async () => {
    await open('pc', 'chats');
    const list = screen.getByRole('list', { name: 'Chats on Pc' });
    expect(within(list).getAllByRole('button', { name: /^(Relay|Taxes|Notes|Old one)$/ })).toHaveLength(4);
    expect(within(list).getAllByText('claude · now')).toHaveLength(4);
  });

  it('an untitled chat reads as Untitled; labels show private, running and the short model', async () => {
    useThreadsStore.setState({
      threads: [
        { ...t('a', ''), space: 'private' },
        t('b', 'Busy'),
        { ...t('c', 'Local'), provider: 'ollama', model: 'llama3:latest' },
        { ...t('d', 'Cloud'), provider: 'openrouter', model: 'anthropic/claude-3.5-sonnet' },
      ],
    });
    useChatStore.setState({ streaming: { b: { text: '', tool: null } } });
    await open('me', 'chats');
    expect(screen.getByRole('button', { name: 'Untitled' })).toHaveTextContent('Untitled');
    expect(screen.getByRole('img', { name: 'Private' })).toBeInTheDocument();
    expect(screen.getByText('claude · running')).toBeInTheDocument();
    expect(screen.getByText('ollama · llama3 · now')).toBeInTheDocument();
    expect(screen.getByText('openrouter · claude-3.5-sonnet · now')).toBeInTheDocument();
  });

  it('search narrows the list', async () => {
    await open('pc', 'chats');
    await userEvent.type(screen.getByRole('searchbox', { name: 'Search chats on Pc' }), 'tax');
    const list = screen.getByRole('list', { name: 'Chats on Pc' });
    expect(within(list).getAllByRole('button', { name: /^(Relay|Taxes|Notes|Old one)$/ }).map((b) => b.textContent)).toEqual([expect.stringContaining('Taxes')]);
  });

  it('opening a chat on another device switches to that device first and closes the page', async () => {
    const select = vi.fn();
    useNodesStore.setState({ select });
    await open('pc', 'chats');
    await userEvent.click(screen.getByRole('button', { name: 'Taxes' }));
    expect(select).toHaveBeenCalledWith('pc');
    expect(useThreadsStore.getState().activeId).toBe('p2');
    expect(useViewStore.getState().page).toBeNull();
  });

  it('opening a chat of this device selects it', async () => {
    const select = vi.fn();
    useThreadsStore.setState({ threads: [t('a', 'First'), t('b', 'Second')], select });
    await open('me', 'chats');
    await userEvent.click(screen.getByRole('button', { name: 'Second' }));
    expect(select).toHaveBeenCalledWith('b');
    expect(useViewStore.getState().page).toBeNull();
  });

  it('delete needs a second tap within 3 s', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const remove = vi.fn(async () => {});
    useThreadsStore.setState({ threads: [t('a', 'First')], remove });
    await open('me', 'chats');
    await userEvent.click(screen.getByRole('button', { name: 'Chat actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    await act(async () => {
      vi.advanceTimersByTime(3100);
    });
    expect(screen.getByRole('menuitem', { name: 'Delete' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    expect(remove).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Confirm delete' }));
    expect(remove).toHaveBeenCalledWith('a');
  });

  it('deleting a chat on another device goes to that device', async () => {
    await open('pc', 'chats');
    const row = screen.getByRole('button', { name: 'Taxes' }).closest('li') as HTMLElement;
    await userEvent.click(within(row).getByRole('button', { name: 'Chat actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Confirm delete' }));
    expect(calls('DELETE', '/api/nodes/pc/threads/p2')).toHaveLength(1);
    expect(screen.queryByText('Taxes')).toBeNull();
  });

  it('a chat row pins its chat to Pinned or to its device, moves it and unpins it', async () => {
    await open('pc', 'chats');
    const row = screen.getByRole('button', { name: 'Taxes' }).closest('li') as HTMLElement;
    const menu = () => userEvent.click(within(row).getByRole('button', { name: 'Chat actions' }));
    await menu();
    expect(screen.getByRole('menuitem', { name: 'Pin to Pc' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Pin to Pinned' }));
    expect(usePinsStore.getState().pins).toEqual([{ device_id: 'pc', kind: 'chat', ref: 'p2', title: 'Taxes', place: 'pinned' }]);
    await menu();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Pin to Pc instead' }));
    expect(usePinsStore.getState().pins[0].place).toBe('device');
    await menu();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Pin to Pinned instead' }));
    expect(usePinsStore.getState().pins[0].place).toBe('pinned');
    await menu();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Unpin' }));
    expect(usePinsStore.getState().pins).toEqual([]);
  });

  it('deleting a pinned chat unpins it', async () => {
    served = [{ device_id: 'pc', kind: 'chat', ref: 'p2', title: 'Taxes', place: 'pinned' }];
    await usePinsStore.getState().load();
    await open('pc', 'chats');
    const row = screen.getByRole('button', { name: 'Taxes' }).closest('li') as HTMLElement;
    await userEvent.click(within(row).getByRole('button', { name: 'Chat actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Confirm delete' }));
    await waitFor(() => expect(served).toEqual([]));
    expect(usePinsStore.getState().pins).toEqual([]);
  });

  it('new chat on the device opens the device first, then the dialog', async () => {
    const select = vi.fn();
    useNodesStore.setState({ select });
    await open('pc', 'chats');
    await userEvent.click(screen.getByRole('button', { name: 'New chat on Pc' }));
    expect(select).toHaveBeenCalledWith('pc');
    expect(useThreadsStore.getState().menuOpen).toBe(true);
  });

  it('the Chats tab loads the device lists while it is open; nothing known yet reads as loading', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const load = vi.fn(async () => {});
    useDevicesStore.setState({ lists: {}, load });
    await open('pc', 'chats');
    expect(screen.getByText('Loading chats')).toBeInTheDocument();
    expect(screen.queryByText('No chats yet')).toBeNull();
    expect(load).toHaveBeenCalledTimes(1);
    await act(async () => {
      vi.advanceTimersByTime(20_000);
    });
    expect(load).toHaveBeenCalledTimes(2);
  });

  it('an offline device shows its last known chats and says it is offline; no new chat', async () => {
    await open('lap', 'chats');
    expect(screen.getByText('Laptop is offline; these are the last known chats.')).toBeInTheDocument();
    expect(screen.getByText('Last seen chat')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'New chat on Laptop' })).toBeDisabled();
  });

  it('an offline device with nothing known says only that it is offline', async () => {
    useDevicesStore.setState({ lists: {} });
    await open('lap', 'chats');
    expect(screen.getByText('Laptop is offline.')).toBeInTheDocument();
    expect(screen.queryByRole('list', { name: 'Chats on Laptop' })).toBeNull();
  });

  it('Connection of an offline device offers Reconnect; while it is tried it says connecting', async () => {
    const reconnect = vi.fn();
    useNodesStore.setState({ reconnect, trying: [] });
    await open('lap');
    const card = screen.getByRole('region', { name: 'Connection' });
    expect(card).toHaveTextContent('offline');
    await userEvent.click(within(card).getByRole('button', { name: 'Reconnect' }));
    expect(reconnect).toHaveBeenCalledWith('lap');
    act(() => useNodesStore.setState({ trying: ['lap'] }));
    expect(card).toHaveTextContent('connecting');
    expect(within(card).queryByRole('button', { name: 'Reconnect' })).toBeNull();
    expect(screen.getByText('relay · connecting')).toBeInTheDocument();
  });

  it('an online device and this one offer no Reconnect', async () => {
    await open('pc');
    expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
  });
});
