import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, within, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Sidebar } from './Sidebar';
import { useThreadsStore } from '../stores/threads';
import { useNodesStore } from '../stores/nodes';
import { useDevicesStore } from '../stores/devices';
import { usePinsStore } from '../stores/pins';
import { useViewStore } from '../stores/view';
import type { NodeInfo, ProviderStatus, Thread } from '../api/types';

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
beforeEach(() => {
  useThreadsStore.setState({ select: real.select, remove: real.remove });
  useNodesStore.setState({ select: real.nodeSelect });
  localStorage.clear();
  useViewStore.setState({ page: null, settings: false });
  usePinsStore.setState({ pins: [] });
  useDevicesStore.setState({ lists: {}, access: {}, load: async () => {} });
  useThreadsStore.setState({ providers, menuOpen: false, error: null });
  f = vi.fn(async (url: string) =>
    new Response(JSON.stringify(url === '/api/network' ? network : url === '/api/settings' ? { node_name: 'Home', suggested_name: 'devbox' } : []), { status: 200 }),
  );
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


  it('a close button is shown only when the sidebar is a drawer', async () => {
    const onClose = vi.fn();
    const { rerender } = render(<Sidebar />);
    expect(screen.queryByRole('button', { name: 'Close menu' })).toBeNull();
    rerender(<Sidebar onClose={onClose} />);
    await userEvent.click(screen.getByRole('button', { name: 'Close menu' }));
    expect(onClose).toHaveBeenCalled();
  });


  it('settings and Add device open the settings page', async () => {
    render(<Sidebar />);
    await userEvent.click(screen.getByRole('button', { name: 'Settings' }));
    expect(useViewStore.getState().settings).toBe(true);
    act(() => useViewStore.getState().openSettings(false));
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    expect(useViewStore.getState().settings).toBe(true);
  });
});

describe('Sidebar in a network', () => {
  beforeEach(network3);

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
    usePinsStore.setState({ pins: ['lin/l1'] });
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
    usePinsStore.setState({ pins: ['lin/l1'] });
    render(<Sidebar />);
    const pinned = screen.getByRole('list', { name: 'Pinned on linux' });
    await userEvent.click(within(pinned).getByRole('button', { name: 'Chat actions' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Unpin' }));
    expect(screen.queryByRole('list', { name: 'Pinned on linux' })).toBeNull();
    expect(JSON.parse(localStorage.getItem('octo.pins') ?? '[]')).toEqual([]);
  });

  it('pinned chats of an offline allowed device stay; they go when access is denied', () => {
    usePinsStore.setState({ pins: ['lap/x1'] });
    const { unmount } = render(<Sidebar />);
    expect(within(screen.getByRole('list', { name: 'Pinned on laptop' })).getByText('Hidden')).toBeInTheDocument();
    unmount();
    useDevicesStore.setState((s) => ({ access: { ...s.access, lap: { agents: false, private_files: false } } }));
    render(<Sidebar />);
    expect(screen.queryByText('Hidden')).toBeNull();
    expect(screen.getByRole('button', { name: 'laptop, offline' })).toBeInTheDocument();
  });

  it('a device folds its pinned chats, and the fold survives a reload', async () => {
    usePinsStore.setState({ pins: ['lin/l1'] });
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
