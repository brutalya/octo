import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, within, act, fireEvent, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { useUpdateStore } from '../stores/update';
import { Sidebar } from './Sidebar';
import { useThreadsStore } from '../stores/threads';
import { useNodesStore } from '../stores/nodes';
import { useDevicesStore } from '../stores/devices';
import { usePinsStore } from '../stores/pins';
import { useViewStore } from '../stores/view';
import type { NodeInfo, ProviderStatus, Thread, Window as Pin } from '../api/types';

const providers: ProviderStatus[] = [
  { kind: 'claude', installed: true, version: '1', is_local: false },
  { kind: 'ollama', installed: true, version: null, is_local: true },
  { kind: 'openrouter', installed: true, version: null, is_local: false },
];

const now = Date.now();
const t = (id: string, title: string, ago = 0): Thread => ({
  id, title, provider: 'claude', space: 'public', approval: 'confirm', model: null, effort: null, cwd: null, origin: 'octo', context: null, created_at: 1, updated_at: now - ago,
});
const node = (node_id: string, name: string, is_self = false, online = true): NodeInfo => ({
  node_id, name, is_self, online, trust: is_self ? null : 'full', agents: is_self ? null : true,
});
const pin = (device_id: string, ref: string, place: Pin['place'], kind: Pin['kind'] = 'chat', title = ''): Pin => ({
  device_id, kind, ref, title, place,
});
const network = { joined: true, name: 'Home', relay_host: 'r', devices: 3 };

/** One device, nothing else: the drawer is a plain list. */
function single(threads: Thread[]) {
  useNodesStore.setState({ nodes: [node('me', 'phone', true)], selectedId: null });
  useThreadsStore.setState({ threads, activeId: threads[0]?.id ?? null });
}

/** phone (this device), pc (open), linux, laptop offline. */
function network3() {
  useNodesStore.setState({
    nodes: [node('me', 'phone', true), node('pc', 'pc'), node('lin', 'linux'), node('lap', 'laptop', false, false)],
    selectedId: 'pc',
  });
  useThreadsStore.setState({
    threads: [t('p1', 'Relay', 1000), t('p2', 'Taxes', 2000), t('p3', 'Notes', 3000), t('p4', 'Old one', 4000)],
    activeId: 'p1',
  });
  useDevicesStore.setState({
    lists: { lin: [t('l1', 'Server backups', 500)], me: [], lap: [t('x1', 'Hidden', 1)] },
    access: { pc: { agents: true, private_files: true }, lin: { agents: true, private_files: true }, lap: { agents: true, private_files: true } },
  });
}

// Tests replace store actions with spies; put the real ones back before each test.
const real = {
  select: useThreadsStore.getState().select,
  remove: useThreadsStore.getState().remove,
  nodeSelect: useNodesStore.getState().select,
};
let f: ReturnType<typeof vi.fn>;
/** Pins as the device has them. */
let served: Pin[] = [];
/** Puts `list` on the device and loads it, as the app does at start. */
const seedPins = async (list: Pin[]) => {
  served = list;
  await usePinsStore.getState().load();
};
beforeEach(() => {
  served = [];
  useThreadsStore.setState({ select: real.select, remove: real.remove });
  useNodesStore.setState({ select: real.nodeSelect });
  localStorage.clear();
  useViewStore.setState({ page: null, settings: false, adding: false });
  usePinsStore.getState().reset();
  useDevicesStore.setState({ lists: {}, access: {}, load: async () => {} });
  useThreadsStore.setState({ providers, menuOpen: false, error: null });
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/api/windows/pins') {
      if (init?.method === 'PUT') served = JSON.parse(String(init.body)) as Pin[];
      return new Response(JSON.stringify(served));
    }
    return new Response(JSON.stringify(url === '/api/network' ? network : url === '/api/settings' ? { node_name: 'Home', suggested_name: 'devbox' } : []), { status: 200 });
  });
  vi.stubGlobal('fetch', f);
  single([t('a', 'First'), t('b', 'Second')]);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('Sidebar on one device', () => {
  it('lists this device under Devices; no chats in the sidebar until pinned', () => {
    render(<Sidebar />);
    const devices = screen.getByRole('list', { name: 'Devices' });
    expect(within(devices).getByRole('button', { name: 'phone, this device' })).toBeInTheDocument();
    expect(screen.queryByText('First')).toBeNull();
  });

  it('shows the store error at the bottom', () => {
    useThreadsStore.setState({ error: 'boom' });
    render(<Sidebar />);
    expect(screen.getByText('boom')).toBeInTheDocument();
  });


  it('new chat and settings are labelled buttons; new chat opens the dialog', async () => {
    render(<Sidebar />);
    expect(screen.getByRole('button', { name: 'Settings' })).toHaveTextContent('Settings');
    await userEvent.click(screen.getByRole('button', { name: 'New chat' }));
    expect(useThreadsStore.getState().menuOpen).toBe(true);
  });


  it('tells of a new version next to Settings', async () => {
    const view = (state: 'current' | 'available') => ({
      version: '1.0.0', agents: 0, terminals: 0,
      update: state === 'current' ? { state } : { state, next: '9.9.9', page: '', can_install: true },
    });
    render(<Sidebar />);
    act(() => useUpdateStore.setState({ view: view('current') }));
    expect(screen.getByRole('button', { name: 'Settings' })).toBeInTheDocument();
    act(() => useUpdateStore.setState({ view: view('available') }));
    expect(screen.getByRole('button', { name: 'Settings Update' })).toBeInTheDocument();
    act(() => useUpdateStore.setState({ view: null }));
  });

  it('a close button is shown only when the sidebar is a drawer', async () => {
    const onClose = vi.fn();
    const { rerender } = render(<Sidebar />);
    expect(screen.queryByRole('button', { name: 'Close menu' })).toBeNull();
    rerender(<Sidebar onClose={onClose} />);
    await userEvent.click(screen.getByRole('button', { name: 'Close menu' }));
    expect(onClose).toHaveBeenCalled();
  });


  it('Settings opens the settings page, Add device its dialog', async () => {
    render(<Sidebar />);
    await userEvent.click(screen.getByRole('button', { name: 'Settings' }));
    expect(useViewStore.getState().settings).toBe(true);
    act(() => useViewStore.getState().openSettings(false));
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    expect(useViewStore.getState()).toMatchObject({ adding: true, settings: false });
  });
});

describe('Sidebar in a network', () => {
  beforeEach(network3);

  it('an offline device has Reconnect in its row; it tries that device and does not open it', async () => {
    network3();
    const reconnect = vi.fn();
    useNodesStore.setState({ reconnect, trying: [] });
    render(<Sidebar />);
    expect(screen.getAllByRole('button', { name: /^Reconnect/ })).toHaveLength(1);
    await userEvent.click(screen.getByRole('button', { name: 'Reconnect laptop' }));
    expect(reconnect).toHaveBeenCalledWith('lap');
    expect(useViewStore.getState().page).toBeNull();
  });

  it('while a device is tried its row says connecting, without Reconnect', async () => {
    network3();
    useNodesStore.setState({ trying: ['lap'] });
    render(<Sidebar />);
    expect(await screen.findByRole('button', { name: 'laptop, connecting' })).toHaveTextContent('connecting');
    expect(screen.queryByRole('button', { name: /^Reconnect/ })).toBeNull();
    act(() => useNodesStore.setState({ trying: [] }));
    expect(screen.getByRole('button', { name: 'laptop, offline' })).toBeInTheDocument();
  });

  it('names the network; Devices lists this device first, then online, then offline', async () => {
    render(<Sidebar />);
    expect(await screen.findByText('Home · 3 devices')).toBeInTheDocument();
    const rows = within(screen.getByRole('list', { name: 'Devices' }))
      .getAllByRole('button', { name: /^(phone|pc|linux|laptop), / })
      .map((b) => b.getAttribute('aria-label'));
    expect(rows).toEqual(['phone, this device', 'pc, online', 'linux, online', 'laptop, offline']);
  });

  it('the network line counts a device that joined while it was open', async () => {
    console.log('[Step 1/3] the drawer shows the network with three devices');
    let devices = 3;
    f.mockImplementation(async (url: string) =>
      new Response(JSON.stringify(url === '/api/network' ? { ...network, devices } : []), { status: 200 }),
    );
    render(<Sidebar />);
    expect(await screen.findByText('Home · 3 devices')).toBeInTheDocument();
    console.log('[Step 2/3] a fourth device pairs; the device list poll brings it');
    devices = 4;
    act(() => {
      useNodesStore.setState((s) => ({ nodes: [...s.nodes, node('tab', 'tablet')] }));
    });
    console.log('[Step 3/3] the line follows without reopening');
    expect(await screen.findByText('Home · 4 devices')).toBeInTheDocument();
  });


  it('search opens All chats over every device', async () => {
    render(<Sidebar />);
    await userEvent.click(screen.getByRole('button', { name: 'Search all chats' }));
    expect(screen.getByRole('button', { name: 'All devices' })).toHaveAttribute('aria-pressed', 'true');
    await userEvent.type(screen.getByRole('searchbox', { name: 'Search all chats' }), 'backup');
    expect(await screen.findByRole('button', { name: 'Open Server backups' })).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Open Relay' })).toBeNull();
  });

  it('a device opens its page and marks the row current', async () => {
    const onNavigate = vi.fn();
    render(<Sidebar onNavigate={onNavigate} />);
    await userEvent.click(screen.getByRole('button', { name: 'linux, online' }));
    expect(useViewStore.getState().page).toMatchObject({ device: 'lin', tab: 'overview' });
    expect(onNavigate).toHaveBeenCalled();
    expect(screen.getByRole('button', { name: 'linux, online' })).toHaveAttribute('aria-current', 'page');
  });

  it('a device the agents are not allowed on is listed too', async () => {
    useDevicesStore.setState((s) => ({ access: { ...s.access, lin: { agents: false, private_files: false } } }));
    render(<Sidebar />);
    await userEvent.click(screen.getByRole('button', { name: 'linux, online' }));
    expect(useViewStore.getState().page?.device).toBe('lin');
  });

  it('pinned chats sit under their device; a pinned chat opens on that device', async () => {
    await seedPins([pin('lin', 'l1', 'device')]);
    const select = vi.fn();
    useNodesStore.setState({ select });
    const onNavigate = vi.fn();
    render(<Sidebar onNavigate={onNavigate} />);
    const pinned = screen.getByRole('list', { name: 'Pinned on linux' });
    expect(within(pinned).getByText('Server backups')).toBeInTheDocument();
    expect(screen.queryByText('Relay')).toBeNull();
    await userEvent.click(within(pinned).getByRole('button', { name: 'Server backups' }));
    expect(select).toHaveBeenCalledWith('lin');
    expect(useThreadsStore.getState().activeId).toBe('l1');
    expect(onNavigate).toHaveBeenCalled();
  });

  it('unpin takes a chat out from under its device', async () => {
    await seedPins([pin('lin', 'l1', 'device')]);
    render(<Sidebar />);
    const pinned = screen.getByRole('list', { name: 'Pinned on linux' });
    await userEvent.click(within(pinned).getByRole('button', { name: 'Pin actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Unpin' }));
    expect(screen.queryByRole('list', { name: 'Pinned on linux' })).toBeNull();
    expect(usePinsStore.getState().pins).toEqual([]);
  });

  it('pinned chats of an offline allowed device stay; they go when access is denied', async () => {
    await seedPins([pin('lap', 'x1', 'device')]);
    const { unmount } = render(<Sidebar />);
    expect(within(screen.getByRole('list', { name: 'Pinned on laptop' })).getByText('Hidden')).toBeInTheDocument();
    unmount();
    useDevicesStore.setState((s) => ({ access: { ...s.access, lap: { agents: false, private_files: false } } }));
    render(<Sidebar />);
    expect(screen.queryByText('Hidden')).toBeNull();
    expect(screen.getByRole('button', { name: 'laptop, offline' })).toBeInTheDocument();
  });

  it('a device folds its pinned chats, and the fold survives a reload', async () => {
    await seedPins([pin('lin', 'l1', 'device')]);
    const { unmount } = render(<Sidebar />);
    const fold = screen.getByRole('button', { name: 'Pinned on linux' });
    expect(fold).toHaveAttribute('aria-expanded', 'true');
    await userEvent.click(fold);
    expect(screen.queryByText('Server backups')).toBeNull();
    unmount();
    render(<Sidebar />);
    expect(screen.getByRole('button', { name: 'Pinned on linux' })).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('Server backups')).toBeNull();
  });

  it('the Pinned group lists pinned windows with their device; a pinned chat opens on its device', async () => {
    network3();
    await seedPins([pin('lin', 'l1', 'pinned'), pin('pc', 'p2', 'pinned')]);
    const select = vi.fn();
    useNodesStore.setState({ select });
    render(<Sidebar />);
    const group = screen.getByRole('list', { name: 'Pinned' });
    const items = within(group).getAllByRole('listitem');
    expect(items.map((i) => i.textContent)).toEqual(['Server backupslinux', 'Taxespc']);
    // Pinned to the group only: not under the device too.
    expect(screen.queryByRole('list', { name: 'Pinned on linux' })).toBeNull();
    await userEvent.click(within(group).getByRole('button', { name: 'Server backups' }));
    expect(select).toHaveBeenCalledWith('lin');
    expect(useThreadsStore.getState().activeId).toBe('l1');
  });

  it('no Pinned group without pins; folded it shows the count', async () => {
    network3();
    const { unmount } = render(<Sidebar />);
    expect(screen.queryByRole('button', { name: 'Pinned' })).toBeNull();
    unmount();
    await seedPins([pin('lin', 'l1', 'pinned'), pin('pc', 'p2', 'pinned')]);
    render(<Sidebar />);
    await userEvent.click(screen.getByRole('button', { name: 'Pinned' }));
    expect(screen.queryByRole('list', { name: 'Pinned' })).toBeNull();
    expect(screen.getByText('2')).toBeInTheDocument();
  });

  it('a pin that cannot be saved goes back and the sidebar says why', async () => {
    network3();
    await seedPins([pin('lin', 'l1', 'pinned')]);
    render(<Sidebar />);
    const ok = f.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (url: string, init?: RequestInit) =>
      url === '/api/windows/pins' && init?.method === 'PUT' ? new Response('{"error":"disk full"}', { status: 500 }) : ok(url, init),
    );
    await userEvent.click(within(screen.getByRole('list', { name: 'Pinned' })).getByRole('button', { name: 'Pin actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Unpin' }));
    expect(await screen.findByText('disk full')).toBeInTheDocument();
    expect(within(screen.getByRole('list', { name: 'Pinned' })).getByRole('button', { name: 'Server backups' })).toBeInTheDocument();
  });

  it('a pin moves between the Pinned group and its device, and back', async () => {
    network3();
    await seedPins([pin('lin', 'l1', 'pinned')]);
    render(<Sidebar />);
    await userEvent.click(within(screen.getByRole('list', { name: 'Pinned' })).getByRole('button', { name: 'Pin actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Pin to linux instead' }));
    expect(screen.queryByRole('list', { name: 'Pinned' })).toBeNull();
    const under = screen.getByRole('list', { name: 'Pinned on linux' });
    await userEvent.click(within(under).getByRole('button', { name: 'Pin actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Pin to Pinned instead' }));
    expect(within(screen.getByRole('list', { name: 'Pinned' })).getByText('Server backups')).toBeInTheDocument();
    const put = f.mock.calls.filter(([u, i]) => u === '/api/windows/pins' && (i as RequestInit | undefined)?.method === 'PUT');
    expect(JSON.parse(String((put.at(-1)?.[1] as RequestInit).body))).toEqual([pin('lin', 'l1', 'pinned')]);
  });

  it('the pin menu opens on right click and with the keyboard, and closes on Escape', async () => {
    network3();
    await seedPins([pin('lin', 'l1', 'pinned')]);
    render(<Sidebar />);
    const group = screen.getByRole('list', { name: 'Pinned' });
    await userEvent.pointer({ keys: '[MouseRight]', target: within(group).getByRole('button', { name: 'Server backups' }) });
    expect(screen.getByRole('menu', { name: 'Pin actions' })).toBeInTheDocument();
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('menu')).toBeNull();
    within(group).getByRole('button', { name: 'Pin actions' }).focus();
    await userEvent.keyboard('{Enter}');
    expect(screen.getByRole('menuitem', { name: 'Unpin' })).toBeInTheDocument();
  });

  it('a long press opens the pin menu and does not open the chat', async () => {
    vi.useFakeTimers();
    try {
      network3();
      await seedPins([pin('lin', 'l1', 'pinned')]);
      const select = vi.fn();
      useNodesStore.setState({ select });
      render(<Sidebar />);
      const item = within(screen.getByRole('list', { name: 'Pinned' })).getByRole('button', { name: 'Server backups' });
      fireEvent.touchStart(item);
      act(() => void vi.advanceTimersByTime(600));
      fireEvent.touchEnd(item);
      fireEvent.click(item);
      expect(screen.getByRole('menu', { name: 'Pin actions' })).toBeInTheDocument();
      expect(select).not.toHaveBeenCalled();
    } finally {
      vi.useRealTimers();
    }
  });

  it('rename gives a pin its own name; an empty name brings the title back', async () => {
    network3();
    await seedPins([pin('lin', 'l1', 'pinned')]);
    render(<Sidebar />);
    const group = () => screen.getByRole('list', { name: 'Pinned' });
    await userEvent.click(within(group()).getByRole('button', { name: 'Pin actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
    const box = screen.getByRole('textbox', { name: 'Pin name' });
    await userEvent.clear(box);
    await userEvent.type(box, 'Backups{Enter}');
    expect(within(group()).getByRole('button', { name: 'Backups' })).toBeInTheDocument();
    expect(usePinsStore.getState().pins[0].label).toBe('Backups');
    await userEvent.click(within(group()).getByRole('button', { name: 'Pin actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
    await userEvent.type(screen.getByRole('textbox', { name: 'Pin name' }), 'Nope{Escape}');
    expect(within(group()).getByRole('button', { name: 'Backups' })).toBeInTheDocument();
    await userEvent.click(within(group()).getByRole('button', { name: 'Pin actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
    await userEvent.clear(screen.getByRole('textbox', { name: 'Pin name' }));
    await userEvent.keyboard('{Enter}');
    expect(within(group()).getByRole('button', { name: 'Server backups' })).toBeInTheDocument();
  });

  it('a port pin, and a terminal pin of a device that has not answered, open the device page; a terminal of a removed server is hidden', async () => {
    network3();
    await seedPins([
      pin('lap', 'h1/Terminal 1', 'pinned', 'terminal', 'Terminal 1'), pin('lin', 'gone/Old', 'pinned', 'terminal', 'Old'), pin('lap', 'h1/3000', 'device', 'port', ':3000'),
    ]);
    render(<Sidebar />);
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Old' })).toBeNull());
    await userEvent.click(within(screen.getByRole('list', { name: 'Pinned' })).getByRole('button', { name: 'Terminal 1' }));
    expect(useViewStore.getState().page?.device).toBe('lap');
    useViewStore.setState({ page: null });
    await userEvent.click(within(screen.getByRole('list', { name: 'Pinned on laptop' })).getByRole('button', { name: ':3000' }));
    expect(useViewStore.getState().page?.device).toBe('lap');
  });

  it('pins of an offline device stay with their last title; pins of a device that left go', async () => {
    network3();
    await seedPins([pin('lap', 'x9', 'pinned', 'chat', 'Kept title'), pin('old', 'o1', 'pinned', 'chat', 'Gone')]);
    useDevicesStore.setState((s) => ({ lists: { ...s.lists, lap: undefined as unknown as Thread[] } }));
    render(<Sidebar />);
    const group = screen.getByRole('list', { name: 'Pinned' });
    expect(within(group).getByText('Kept title')).toBeInTheDocument();
    expect(within(group).getByText('laptop')).toBeInTheDocument();
    expect(screen.queryByText('Gone')).toBeNull();
    expect(usePinsStore.getState().pins.map((p) => p.device_id)).toEqual(['lap']);
  });

  it('the Devices group folds, and the fold survives a reload', async () => {
    const { unmount } = render(<Sidebar />);
    await userEvent.click(screen.getByRole('button', { name: 'Devices' }));
    expect(screen.queryByRole('list', { name: 'Devices' })).toBeNull();
    unmount();
    render(<Sidebar />);
    expect(screen.getByRole('button', { name: 'Devices' })).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByRole('button', { name: 'pc, online' })).toBeNull();
  });
});
