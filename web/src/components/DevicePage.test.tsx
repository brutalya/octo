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
import type { NodeInfo, Thread, Window as Pin } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const MIN = 60_000;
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
let vault: Response | null;
let relay: unknown;
const calls = (m: string, u: string) =>
  f.mock.calls.filter((c) => c[0] === u && ((c[1] as RequestInit | undefined)?.method ?? 'GET') === m);
const bodyOf = (c: unknown[]) => JSON.parse((c[1] as RequestInit).body as string) as unknown;

/** The page as the app shows it: it follows the node list and the open page. */
function Harness() {
  const page = useViewStore((s) => s.page);
  const n = useNodesStore((s) => s.nodes.find((x) => x.node_id === page?.device));
  return page && n ? <DevicePage n={n} tab={page.tab} keeper={page.keeper} seq={page.seq} /> : <span>no page</span>;
}

async function open(id: string, tab: 'overview' | 'chats' = 'overview', keeper?: boolean) {
  act(() => useViewStore.getState().openDevice(id, tab, keeper));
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
  vault = null;
  relay = { configured: true, active: true, online: true, error: null };
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/api/windows/pins') {
      if (init?.method === 'PUT') served = JSON.parse(String(init.body)) as Pin[];
      return json(served);
    }
    if (url === '/api/network') return json(network);
    if (url === '/api/settings' && init?.method === 'PATCH') return json({ ...settings, ...JSON.parse(init.body as string) });
    if (url === '/api/settings') return json(settings);
    if (url === '/api/relay') return json(relay);
    if (url === '/api/nodes') return json(nodes);
    if (url === '/api/vault/box') return vault ?? json({ owners: [] });
    if (url === '/api/vault/restore') return json(null);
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
  it('shows its access; another device cannot be renamed from here', async () => {
    await open('vps');
    expect(await screen.findByRole('radio', { name: 'No access' })).toHaveAttribute('aria-checked', 'true');
    expect(screen.getByRole('checkbox', { name: 'Run agents for Vps' })).not.toBeChecked();
    expect(screen.getByText('Run agents on Home')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Rename' })).toBeNull();
    expect(within(screen.getByRole('region', { name: 'Connection' })).getByText('connected')).toBeInTheDocument();
  });

  it('an offline device opens and says it is offline', async () => {
    await open('lap');
    expect(screen.getByText('relay · offline')).toBeInTheDocument();
    expect(within(screen.getByRole('region', { name: 'Connection' })).getByText('offline')).toBeInTheDocument();
  });

  it('full access asks first; Cancel has focus and changes nothing', async () => {
    await open('vps');
    await userEvent.click(await screen.findByRole('radio', { name: 'Full access' }));
    expect(calls('PATCH', '/api/nodes/vps/private')).toHaveLength(0);
    const ask = screen.getByRole('alertdialog', { name: 'Give Vps access to Private?' });
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    await userEvent.keyboard('{Enter}');
    expect(ask).not.toBeInTheDocument();
    expect(calls('PATCH', '/api/nodes/vps/private')).toHaveLength(0);
    expect(screen.getByRole('radio', { name: 'Full access' })).toHaveFocus();
    await userEvent.click(screen.getByRole('radio', { name: 'Full access' }));
    await userEvent.click(screen.getByRole('button', { name: 'Give access' }));
    expect(bodyOf(calls('PATCH', '/api/nodes/vps/private')[0])).toEqual({ private: 'full' });
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('escape cancels a confirm, also after a click on its text, and stops there', async () => {
    const onDocKey = vi.fn();
    document.addEventListener('keydown', onDocKey);
    try {
      await open('vps');
      await userEvent.click(await screen.findByRole('button', { name: 'Remove from network...' }));
      await userEvent.click(screen.getByText(/It disappears on every device/));
      await userEvent.keyboard('{Escape}');
      expect(screen.queryByRole('alertdialog')).toBeNull();
      expect(screen.getByRole('button', { name: 'Remove from network...' })).toHaveFocus();
      expect(onDocKey).not.toHaveBeenCalledWith(expect.objectContaining({ key: 'Escape' }));
    } finally {
      document.removeEventListener('keydown', onDocKey);
    }
  });

  it('a lower level is one tap; arrow keys move nothing', async () => {
    await open('pc');
    screen.getByRole('radio', { name: 'Full access' }).focus();
    await userEvent.keyboard('{ArrowLeft}{ArrowRight}{ArrowUp}{ArrowDown}');
    expect(calls('PATCH', '/api/nodes/pc/private')).toHaveLength(0);
    await userEvent.click(screen.getByRole('radio', { name: 'No access' }));
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(bodyOf(calls('PATCH', '/api/nodes/pc/private')[0])).toEqual({ private: 'none' });
  });

  it('keeping encrypted copies is one tap', async () => {
    await open('vps');
    await userEvent.click(await screen.findByRole('radio', { name: 'Keeps encrypted copies' }));
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(bodyOf(calls('PATCH', '/api/nodes/vps/private')[0])).toEqual({ private: 'stores' });
  });

  it('each device names its permissions in words', async () => {
    await open('pc');
    expect(screen.getByText(/^Pc sees Private chats and files on all your devices.*Applies on every device\.$/)).toBeInTheDocument();
    expect(screen.getByText(/^Pc can start Claude and Antigravity on this device\..*Only this device\.$/)).toBeInTheDocument();
  });

  it('a store lists the copies it keeps', async () => {
    vault = json({
      owners: [
        { owner: 'me', name: 'Home', ts: Date.now() - 4 * MIN, files: 10, bytes: 1024 ** 3 },
        { owner: 'pc', name: 'Pc', ts: Date.now() - 90 * MIN, files: 5, bytes: 512 * 1024 ** 2 },
      ],
    });
    await open('box');
    expect(await screen.findByRole('radio', { name: 'Keeps encrypted copies' })).toHaveAttribute('aria-checked', 'true');
    expect(await screen.findByText('Copies on Box')).toBeInTheDocument();
    expect(screen.getByText('1.0 GB · 4 min ago')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore Pc here' })).toBeInTheDocument();
  });

  it('a store that holds nothing yet says so', async () => {
    await open('box');
    expect(await screen.findByText('Holds nothing yet')).toBeInTheDocument();
  });

  it('a device that stores next to full access lists its copies', async () => {
    await open('lap');
    await waitFor(() => expect(f.mock.calls.some((c) => c[0] === '/api/vault/lap')).toBe(true));
  });

  it('a device known to hold copies lists them though it is not a store', async () => {
    await open('vps', 'overview', true);
    await waitFor(() => expect(f.mock.calls.some((c) => c[0] === '/api/vault/vps')).toBe(true));
  });

  it('a guest sees no Private levels and cannot remove devices', async () => {
    network = { ...(network as object), guest: true };
    await open('vps');
    expect(await screen.findByText('Only a device with full access to Private can change access or remove devices')).toBeInTheDocument();
    expect(screen.queryByRole('radiogroup')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Remove from network...' })).not.toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Run agents for Vps' })).toBeInTheDocument();
  });

  it('turning agents on asks first; off is one tap', async () => {
    await open('vps');
    await userEvent.click(await screen.findByRole('checkbox', { name: 'Run agents for Vps' }));
    expect(calls('PATCH', '/api/nodes/vps/agents')).toHaveLength(0);
    screen.getByRole('alertdialog', { name: 'Let Vps run agents on Home?' });
    expect(screen.getByText('Public chats only: Vps has no Private access')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    await userEvent.click(screen.getByRole('button', { name: 'Allow agents' }));
    expect(bodyOf(calls('PATCH', '/api/nodes/vps/agents')[0])).toEqual({ agents: true });
  });

  it('agents off is one tap', async () => {
    await open('pc');
    await userEvent.click(screen.getByRole('checkbox', { name: 'Run agents for Pc' }));
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(bodyOf(calls('PATCH', '/api/nodes/pc/agents')[0])).toEqual({ agents: false });
  });

  it('a removal that fails keeps the page and says why', async () => {
    const base = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (url: string, init?: RequestInit) =>
      url === '/api/nodes/vps' && init?.method === 'DELETE' ? json({ error: 'only a full device can remove' }, 403) : base(url, init),
    );
    await open('vps');
    await userEvent.click(await screen.findByRole('button', { name: 'Remove from network...' }));
    await userEvent.click(screen.getByRole('button', { name: 'Remove' }));
    expect(await screen.findByText(/only a full device can remove/)).toBeInTheDocument();
    expect(useViewStore.getState().page?.device).toBe('vps');
  });

  it('the controls show though the network state could not be read', async () => {
    const base = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (url: string, init?: RequestInit) => (url === '/api/network' ? json({ error: 'boom' }, 500) : base(url, init)));
    await open('vps');
    expect(await screen.findByRole('radio', { name: 'No access' })).toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Run agents for Vps' })).toBeInTheDocument();
  });

  it('opening a store again fetches its copies again', async () => {
    await open('box');
    expect(await screen.findByText('Holds nothing yet')).toBeInTheDocument();
    vault = json({ owners: [{ owner: 'pc', name: 'Pc', ts: Date.now() - 4 * MIN, files: 5, bytes: 1024 ** 3 }] });
    act(() => useViewStore.getState().openDevice('box'));
    expect(await screen.findByRole('button', { name: 'Restore Pc here' })).toBeInTheDocument();
  });

  it('remove asks first, then closes the page', async () => {
    await open('vps');
    await userEvent.click(await screen.findByRole('button', { name: 'Remove from network...' }));
    screen.getByRole('alertdialog', { name: 'Remove Vps from the network?' });
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(calls('DELETE', '/api/nodes/vps')).toHaveLength(0);
    await userEvent.click(screen.getByRole('button', { name: 'Remove from network...' }));
    await userEvent.click(screen.getByRole('button', { name: 'Remove' }));
    expect(calls('DELETE', '/api/nodes/vps')).toHaveLength(1);
    expect(useViewStore.getState().page).toBeNull();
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
