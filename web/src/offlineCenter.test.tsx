import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from './App';
import { useThreadsStore } from './stores/threads';
import { useNodesStore } from './stores/nodes';
import { useDevicesStore } from './stores/devices';
import { useChatStore } from './stores/chat';
import { useViewStore } from './stores/view';
import { ApiError, setNodeBase } from './api/client';
import { friendlyError } from './lib/deviceError';
import type { NodeInfo, Thread } from './api/types';

const t = (id: string, title: string): Thread => ({
  id, title, provider: 'claude', space: 'public', approval: 'confirm', model: null, effort: null, cwd: null, origin: 'octo', context: null, created_at: 1, updated_at: 1,
});
const node = (node_id: string, name: string, is_self: boolean, online = true): NodeInfo => ({
  node_id, name, is_self, online, trust: is_self ? null : 'full', agents: is_self ? null : true,
});
const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });

let nodes: NodeInfo[];
let remote: Record<string, (url: string, init?: RequestInit) => Response>;

beforeEach(() => {
  useViewStore.setState({ page: null, settings: false });
  localStorage.clear();
  setNodeBase(null);
  useNodesStore.setState({ nodes: [], selectedId: null, notice: null });
  useThreadsStore.setState({ threads: [], activeId: null, error: null, providers: [] });
  useDevicesStore.setState({ lists: {}, access: {}, accessAt: {} });
  useChatStore.setState({ messages: {}, streaming: {}, approvals: {} });
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      if (url === '/api/nodes') return json(nodes);
      if (url === '/api/threads') return json([t('mine', 'Local chat')]);
      if (url === '/api/providers') return json([]);
      if (url === '/api/spaces/public') return json({ available: true, no_space: false, older: [], entries: [] });
      if (url === '/api/threads/mine/messages') return json([]);
      if (url.endsWith('/storage')) return json({ error: 'forbidden' }, 403);
      const m = /^\/api\/nodes\/([^/]+)\//.exec(url);
      if (m && remote[m[1]]) return remote[m[1]](url, init);
      return json([]);
    }),
  );
});
afterEach(() => {
  vi.unstubAllGlobals();
  setNodeBase(null);
});

describe('friendly errors', () => {
  it('maps tunnel refusal and unreachable to the device name', () => {
    useNodesStore.setState({ nodes: [node('me', 'Home', true), node('vps', 'Vps', false)] });
    setNodeBase('vps');
    expect(friendlyError(new ApiError(403, 'not permitted through the tunnel'))).toBe('No access to Vps');
    expect(friendlyError(new ApiError(502, 'node unreachable'))).toBe('Vps is offline');
    expect(friendlyError(new ApiError(502, 'network error'))).toBe('Vps is offline');
    expect(friendlyError(new TypeError('Failed to fetch'))).toBe('Vps is offline');
    expect(friendlyError(new ApiError(400, 'bad thing'))).toBe('bad thing');
  });
});

describe('remembered device on load', () => {
  it('offline: this device opens with its last chat, not a dead start page', async () => {
    console.log('[Step 1/3] octo.node is an offline laptop; this device has a chat');
    localStorage.setItem('octo.node', 'lap');
    nodes = [node('me', 'Home', true), node('lap', 'Laptop', false, false)];
    render(<App />);
    console.log('[Step 2/3] load finishes');
    await waitFor(() => expect(useNodesStore.getState().nodes).toHaveLength(2));
    console.log('[Step 3/3] this device is open on its chat with a composer');
    await waitFor(() => expect(screen.getByRole('textbox')).toBeInTheDocument());
    expect(screen.queryByText('Start a thread')).toBeNull();
    expect(useNodesStore.getState().selectedId).toBeNull();
    expect(useThreadsStore.getState().activeId).toBe('mine');
    expect(localStorage.getItem('octo.node')).toBeNull();
  });

  it('access revoked (known from the last run): this device opens', async () => {
    localStorage.setItem('octo.node', 'vps');
    nodes = [node('me', 'Home', true), node('vps', 'Vps', false)];
    useDevicesStore.setState({ access: { vps: { agents: false, private_files: false } } });
    render(<App />);
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('mine'));
    expect(useNodesStore.getState().selectedId).toBeNull();
  });
});

describe('remembered device still listed online but gone (#107)', () => {
  it('its chats do not load: this device opens with its last chat, not a dead start page', async () => {
    console.log('[Step 1/3] octo.node is Beta, listed online, but the tunnel answers unreachable');
    localStorage.setItem('octo.node', 'beta');
    nodes = [node('me', 'Home', true), node('beta', 'Beta', false, true)];
    remote = { beta: () => json({ error: 'node unreachable' }, 502) };
    render(<App />);
    console.log('[Step 2/3] the restore of Beta fails, also when asked again');
    await waitFor(() => expect(useNodesStore.getState().nodes).toHaveLength(2));
    console.log('[Step 3/3] this device is open on its chat with a composer');
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('mine'), { timeout: 3000 });
    await waitFor(() => expect(screen.getByRole('textbox')).toBeInTheDocument());
    expect(screen.queryByText('Start a thread')).toBeNull();
    expect(useNodesStore.getState().selectedId).toBeNull();
    expect(localStorage.getItem('octo.node')).toBeNull();
  });

  it('its chats hang until the list says it is offline: this device opens then', async () => {
    console.log('[Step 1/3] octo.node is Beta, listed online; its chat list never answers');
    localStorage.setItem('octo.node', 'beta');
    nodes = [node('me', 'Home', true), node('beta', 'Beta', false, true)];
    remote = { beta: () => new Promise<Response>(() => {}) as unknown as Response };
    render(<App />);
    // Before the device list answers either: no start page.
    expect(screen.queryByText('Start a thread')).toBeNull();
    await waitFor(() => expect(useNodesStore.getState().selectedId).toBe('beta'));
    expect(useThreadsStore.getState().threads).toEqual([]);
    // Nothing is known about Beta's chats yet: the center says it is connecting, not that there are none.
    expect(await screen.findByText('Connecting to Beta')).toBeInTheDocument();
    expect(screen.queryByText('Start a thread')).toBeNull();
    console.log('[Step 2/3] the next device list reports Beta offline');
    nodes = [node('me', 'Home', true), node('beta', 'Beta', false, false)];
    await act(async () => {
      await useNodesStore.getState().load();
    });
    console.log('[Step 3/3] this device is open on its chat');
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('mine'));
    expect(useNodesStore.getState().selectedId).toBeNull();
    await waitFor(() => expect(screen.getByRole('textbox')).toBeInTheDocument());
    expect(screen.queryByText('Start a thread')).toBeNull();
  });

  it('one failed load of a device that stays online is retried, not given up', async () => {
    console.log('[Step 1/3] octo.node is Beta, online; the first chat list request hits a tunnel reset');
    localStorage.setItem('octo.node', 'beta');
    nodes = [node('me', 'Home', true), node('beta', 'Beta', false, true)];
    let lists = 0;
    remote = {
      beta: (url) => {
        if (!url.endsWith('/threads')) return json([]);
        lists++;
        return lists === 1 ? json({ error: 'stream reset' }, 502) : json([t('b1', 'Beta chat')]);
      },
    };
    render(<App />);
    console.log('[Step 2/3] the list is asked again');
    await waitFor(() => expect(lists).toBe(2), { timeout: 3000 });
    console.log('[Step 3/3] Beta stays open on its chat');
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('b1'));
    expect(useNodesStore.getState().selectedId).toBe('beta');
    expect(localStorage.getItem('octo.node')).toBe('beta');
  });

  it('a device whose chats loaded stays open when it goes offline later', async () => {
    console.log('[Step 1/3] octo.node is Beta and its chats load');
    localStorage.setItem('octo.node', 'beta');
    nodes = [node('me', 'Home', true), node('beta', 'Beta', false, true)];
    remote = { beta: (url) => json(url.endsWith('/threads') ? [t('b1', 'Beta chat')] : []) };
    render(<App />);
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('b1'));
    console.log('[Step 2/3] Beta goes offline');
    nodes = [node('me', 'Home', true), node('beta', 'Beta', false, false)];
    await act(async () => {
      await useNodesStore.getState().load();
    });
    console.log('[Step 3/3] its chat stays open');
    expect(useNodesStore.getState().selectedId).toBe('beta');
    expect(useThreadsStore.getState().activeId).toBe('b1');
  });
});

describe('access revoked while a chat of the device is open', () => {
  it('a refused send leaves the device and says so once, without server text', async () => {
    nodes = [node('me', 'Home', true), node('vps', 'Vps', false)];
    remote = {
      vps: (url, init) => {
        if (url.endsWith('/messages') && init?.method === 'POST') {
          return json({ error: 'not permitted through the tunnel' }, 403);
        }
        if (url.endsWith('/threads')) return json([t('c1', 'Remote chat')]);
        return json([]);
      },
    };
    localStorage.setItem('octo.node', 'vps');
    render(<App />);
    const box = await screen.findByRole('textbox');
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('c1'));
    await userEvent.type(box, 'hello{Enter}');
    await waitFor(() => expect(useNodesStore.getState().selectedId).toBeNull());
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('mine'));
    expect(screen.getAllByText('No access to Vps')).toHaveLength(1);
    expect(screen.queryByText(/tunnel/i)).toBeNull();
    expect(screen.queryByText(/hello/)).toBeNull();
    expect(localStorage.getItem('octo.node')).toBeNull();
  });

  it('a refused send hides the device chats until it answers again', async () => {
    console.log('[Step 1/3] Vps lets this device in; its chat is open');
    nodes = [node('me', 'Home', true), node('vps', 'Vps', false)];
    let refused = false;
    remote = {
      vps: (url, init) => {
        if (url.endsWith('/access')) return json({ agents: !refused, private_files: false });
        if (url.endsWith('/messages') && init?.method === 'POST') {
          return json({ error: 'not permitted through the tunnel' }, 403);
        }
        if (url.endsWith('/threads')) return json([t('c1', 'Remote chat')]);
        return json([]);
      },
    };
    localStorage.setItem('octo.node', 'vps');
    render(<App />);
    const box = await screen.findByRole('textbox');
    await waitFor(() => expect(useThreadsStore.getState().activeId).toBe('c1'));
    await waitFor(() => expect(useDevicesStore.getState().access.vps?.agents).toBe(true));
    expect(screen.getAllByText('Remote chat').length).toBeGreaterThan(0);
    console.log('[Step 2/3] Vps turns agents off; the next send is refused');
    refused = true;
    await userEvent.type(box, 'hello{Enter}');
    await waitFor(() => expect(useNodesStore.getState().selectedId).toBeNull());
    console.log('[Step 3/3] its chat is gone without a reload; Vps stays a member, without Chats');
    expect(useDevicesStore.getState().access.vps?.agents).toBe(false);
    await waitFor(() => expect(screen.queryByText('Remote chat')).toBeNull());
    // The device is asked again on the next load, not only after the access TTL.
    expect('vps' in useDevicesStore.getState().accessAt).toBe(false);
    await userEvent.click(screen.getByRole('button', { name: 'Vps, online' }));
    expect(await screen.findByRole('tab', { name: 'Overview' })).toBeInTheDocument();
    expect(screen.queryByRole('tab', { name: 'Chats' })).toBeNull();
  });

  it('the device list saying agents are off leaves the device', async () => {
    nodes = [node('me', 'Home', true), node('vps', 'Vps', false)];
    remote = {
      vps: (url) => {
        if (url.endsWith('/access')) return json({ agents: false, private_files: false });
        return json(url.endsWith('/threads') ? [t('c1', 'Remote chat')] : []);
      },
    };
    localStorage.setItem('octo.node', 'vps');
    render(<App />);
    await screen.findByRole('textbox');
    await act(async () => {
      await useDevicesStore.getState().load();
    });
    await waitFor(() => expect(useNodesStore.getState().selectedId).toBeNull());
    expect(screen.getAllByText('No access to Vps')).toHaveLength(1);
  });
});
