import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { useDevicesStore } from './devices';
import { usePinsStore, pinKey } from './pins';
import { useNodesStore } from './nodes';
import { setNodeBase } from '../api/client';

const thread = (id: string) => ({
  id, title: id, provider: 'claude', space: 'public', approval: 'confirm', model: null, cwd: null, origin: 'octo', created_at: 1, updated_at: 1,
});
let f: ReturnType<typeof vi.fn>;

beforeEach(() => {
  localStorage.clear();
  setNodeBase('pc');
  useDevicesStore.setState({ lists: {} });
  f = vi.fn(async (url: string) => {
    if (url === '/api/threads') return new Response(JSON.stringify([thread('mine')]));
    if (url === '/api/nodes/pc/threads') return new Response(JSON.stringify([thread('on-pc')]));
    return new Response('nope', { status: 502 });
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => {
  vi.unstubAllGlobals();
  setNodeBase(null);
});

describe('devices store', () => {
  it('refresh asks one device now, though its answer is fresh', async () => {
    let agents = false;
    f.mockImplementation(async (url: string) => {
      if (url === '/api/nodes/vps/access') return new Response(JSON.stringify({ agents, private_files: false }));
      return new Response('[]');
    });
    useNodesStore.setState({
      nodes: [
        { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
        { node_id: 'vps', name: 'vps', is_self: false, online: true, trust: 'public', agents: false },
      ],
    });
    await useDevicesStore.getState().load();
    expect(useDevicesStore.getState().access.vps?.agents).toBe(false);
    agents = true;
    await useDevicesStore.getState().load();
    expect(useDevicesStore.getState().access.vps?.agents).toBe(false);
    await useDevicesStore.getState().refresh('vps');
    expect(useDevicesStore.getState().access.vps?.agents).toBe(true);
    expect(f.mock.calls.filter((c) => c[0] === '/api/nodes/vps/threads').length).toBeGreaterThan(0);
  });


  it('loads every reachable device on its own base, whatever device is open', async () => {
    console.log('[Step 1/2] this device, an online pc and an offline laptop; the pc is open');
    useNodesStore.setState({
      nodes: [
        { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
        { node_id: 'pc', name: 'pc', is_self: false, online: true, trust: 'full', agents: true },
        { node_id: 'lap', name: 'laptop', is_self: false, online: false, trust: 'full', agents: true },
      ],
    });
    useDevicesStore.setState({ lists: { lap: [thread('cached') as never] } });
    await useDevicesStore.getState().load();
    console.log('[Step 2/2] own list from /api, the pc through the tunnel, the laptop keeps its last list');
    const urls = f.mock.calls.map((c) => c[0]);
    expect(urls.sort()).toEqual(['/api/nodes/pc/access', '/api/nodes/pc/threads', '/api/threads']);
    const lists = useDevicesStore.getState().lists;
    expect(lists.me.map((t) => t.id)).toEqual(['mine']);
    expect(lists.pc.map((t) => t.id)).toEqual(['on-pc']);
    expect(lists.lap.map((t) => t.id)).toEqual(['cached']);
  });

  it('asks each online member what this device may do there', async () => {
    f.mockImplementation(async (url: string) => {
      if (url === '/api/nodes/pc/access') return new Response(JSON.stringify({ agents: true, private_files: false }));
      if (url === '/api/nodes/vps/access') return new Response(JSON.stringify({ agents: false, private_files: false }));
      return new Response('[]');
    });
    useNodesStore.setState({
      nodes: [
        { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
        { node_id: 'pc', name: 'pc', is_self: false, online: true, trust: 'full', agents: true },
        { node_id: 'vps', name: 'vps', is_self: false, online: true, trust: 'public', agents: false },
      ],
    });
    useDevicesStore.setState({ access: {} });
    await useDevicesStore.getState().load();
    expect(useDevicesStore.getState().access).toEqual({
      pc: { agents: true, private_files: false },
      vps: { agents: false, private_files: false },
    });
  });

  it('a device that fails keeps its last list', async () => {
    useNodesStore.setState({
      nodes: [{ node_id: 'vps', name: 'vps', is_self: false, online: true, trust: 'public', agents: false }],
    });
    useDevicesStore.setState({ lists: { vps: [thread('old') as never] }, access: {}, accessAt: {} });
    await useDevicesStore.getState().load();
    expect(useDevicesStore.getState().lists.vps.map((t) => t.id)).toEqual(['old']);
  });
});

describe('pins store', () => {
  it('pins per device and thread, survives a reload', () => {
    usePinsStore.setState({ pins: [] });
    usePinsStore.getState().toggle(pinKey('pc', 't1'));
    expect(usePinsStore.getState().pins).toEqual(['pc/t1']);
    expect(JSON.parse(localStorage.getItem('octo.pins') ?? '[]')).toEqual(['pc/t1']);
    usePinsStore.getState().toggle(pinKey('pc', 't1'));
    expect(usePinsStore.getState().pins).toEqual([]);
  });
});

describe('access is asked rarely', () => {
  const pc = { node_id: 'pc', name: 'pc', is_self: false, online: true, trust: 'full' as const, agents: true };
  const asked = () => f.mock.calls.filter((c) => c[0] === '/api/nodes/pc/access').length;

  beforeEach(() => {
    f.mockImplementation(async (url: string) =>
      new Response(url.endsWith('/access') ? JSON.stringify({ agents: true, private_files: false }) : '[]'),
    );
    useDevicesStore.setState({ lists: {}, access: {}, accessAt: {} });
  });

  it('once per 5 minutes while a device stays online; again when it comes back', async () => {
    vi.useFakeTimers({ now: 1_000_000 });
    try {
      console.log('[Step 1/3] first load asks, the 20 s refreshes do not');
      useNodesStore.setState({ nodes: [pc] });
      await useDevicesStore.getState().load();
      await useDevicesStore.getState().load();
      vi.setSystemTime(1_000_000 + 60_000);
      await useDevicesStore.getState().load();
      expect(asked()).toBe(1);

      console.log('[Step 2/3] after 5 minutes it asks again');
      vi.setSystemTime(1_000_000 + 5 * 60_000 + 1);
      await useDevicesStore.getState().load();
      expect(asked()).toBe(2);

      console.log('[Step 3/3] offline, then back online: asked right away');
      useNodesStore.setState({ nodes: [{ ...pc, online: false }] });
      await useDevicesStore.getState().load();
      useNodesStore.setState({ nodes: [pc] });
      await useDevicesStore.getState().load();
      expect(asked()).toBe(3);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a device too old to answer is listed as before (its own checks still apply)', async () => {
    console.log('[Step 1/2] the pc runs a version without /api/access: the tunnel answers 403');
    useNodesStore.setState({
      nodes: [
        { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
        { node_id: 'old', name: 'pc', is_self: false, online: true, trust: 'full', agents: true },
        { node_id: 'gone', name: 'laptop', is_self: false, online: true, trust: 'full', agents: true },
      ],
    });
    useDevicesStore.setState({ access: {}, accessAt: {} });
    f.mockImplementation(async (url: string) => {
      if (url === '/api/nodes/old/access') return new Response('{"error":"not available through the tunnel"}', { status: 403 });
      return new Response('{"error":"node unreachable"}', { status: 502 });
    });
    await useDevicesStore.getState().load();
    console.log('[Step 2/2] old: agents assumed allowed; unreachable: still unknown (asked again later)');
    expect(useDevicesStore.getState().access.old).toEqual({ agents: true, private_files: false });
    expect(useDevicesStore.getState().access.gone).toBeUndefined();
  });
});


describe('cache across restarts', () => {
  const me = { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null };
  const lap = { node_id: 'lap', name: 'laptop', is_self: false, online: false, trust: 'full' as const, agents: true };
  const stored = () => JSON.parse(localStorage.getItem('octo.devices') ?? '{}');

  it('keeps lists and access of other devices across a reload, never this device', async () => {
    console.log('[Step 1/3] pc answers with its list and access');
    f.mockImplementation(async (url: string) => {
      if (url === '/api/nodes/pc/access') return new Response(JSON.stringify({ agents: true, private_files: false }));
      if (url === '/api/nodes/pc/threads') return new Response(JSON.stringify([thread('on-pc')]));
      return new Response(JSON.stringify([{ ...thread('secret'), space: 'private' }]));
    });
    useNodesStore.setState({
      nodes: [me, { node_id: 'pc', name: 'pc', is_self: false, online: true, trust: 'full', agents: true }],
    });
    useDevicesStore.setState({ lists: {}, access: {}, accessAt: {} });
    await useDevicesStore.getState().load();
    console.log('[Step 2/3] only the pc is written to storage');
    expect(Object.keys(stored().lists)).toEqual(['pc']);
    expect(Object.keys(stored().access)).toEqual(['pc']);
    console.log('[Step 3/3] a fresh module (restart) starts from it');
    vi.resetModules();
    const fresh = (await import('./devices')).useDevicesStore.getState();
    expect(fresh.lists.pc.map((t) => t.id)).toEqual(['on-pc']);
    expect(fresh.access.pc).toEqual({ agents: true, private_files: false });
  });

  it('a device that is no longer in the node list is dropped from state and storage', async () => {
    localStorage.setItem('octo.devices', JSON.stringify({ lists: { lap: [thread('old')] }, access: { lap: { agents: true, private_files: false } } }));
    useDevicesStore.setState({ lists: { lap: [thread('old') as never] }, access: { lap: { agents: true, private_files: false } } });
    useNodesStore.setState({ nodes: [me] });
    await useDevicesStore.getState().load();
    expect(useDevicesStore.getState().lists.lap).toBeUndefined();
    expect(useDevicesStore.getState().access.lap).toBeUndefined();
    expect(stored().lists.lap).toBeUndefined();
  });

  it('a device that answers agents:false loses its list; an offline allowed one keeps it', async () => {
    const vps = { node_id: 'vps', name: 'vps', is_self: false, online: true, trust: 'public' as const, agents: false };
    f.mockImplementation(async (url: string) => {
      if (url === '/api/nodes/vps/access') return new Response(JSON.stringify({ agents: false, private_files: false }));
      return new Response('[]');
    });
    useNodesStore.setState({ nodes: [me, vps, lap] });
    useDevicesStore.setState({
      lists: { vps: [thread('v') as never], lap: [thread('l') as never] },
      access: { vps: { agents: true, private_files: false }, lap: { agents: true, private_files: false } },
      accessAt: {},
    });
    await useDevicesStore.getState().load();
    const s = useDevicesStore.getState();
    expect(s.access.vps.agents).toBe(false);
    expect(s.lists.vps).toBeUndefined();
    expect(s.lists.lap.map((t) => t.id)).toEqual(['l']);
    expect(s.access.lap.agents).toBe(true);
    expect(stored().lists.vps).toBeUndefined();
    expect(stored().lists.lap).toHaveLength(1);
  });
});

describe('one slow device does not hold up the others (#95)', () => {
  const me = { node_id: 'me', name: 'Alpha', is_self: true, online: true, trust: null, agents: null };
  // Beta stopped, but this node has not noticed yet: still reported online.
  const beta = { node_id: 'beta', name: 'Beta', is_self: false, online: true, trust: 'full' as const, agents: true };
  const gamma = { node_id: 'gamma', name: 'Gamma', is_self: false, online: true, trust: 'full' as const, agents: true };
  const allowed = { agents: true, private_files: true };
  const stored = () => JSON.parse(localStorage.getItem('octo.devices') ?? '{}');
  const ids = (l: { id: string }[] | undefined) => (l ?? []).map((t) => t.id);
  const flush = async () => {
    for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));
  };

  it('Gamma answers at once while Beta times out; Beta keeps its cached chats in state and storage', async () => {
    console.log('[Step 1/4] cache from the previous run: Beta and Gamma with one Public chat each');
    localStorage.setItem(
      'octo.devices',
      JSON.stringify({
        lists: { beta: [thread('beta-chat')], gamma: [thread('gamma-old')] },
        access: { beta: allowed, gamma: allowed },
      }),
    );
    vi.resetModules();
    const devices = (await import('./devices')).useDevicesStore;
    const nodes = (await import('./nodes')).useNodesStore;
    expect(ids(devices.getState().lists.beta)).toEqual(['beta-chat']);

    console.log('[Step 2/4] Beta does not answer (yet); Gamma and this device answer right away');
    const betaReplies: ((r: Response) => void)[] = [];
    f.mockImplementation((url: string) => {
      if (url.startsWith('/api/nodes/beta/')) return new Promise<Response>((res) => betaReplies.push(res));
      if (url === '/api/nodes/gamma/threads') return Promise.resolve(new Response(JSON.stringify([thread('gamma-new')])));
      if (url === '/api/nodes/gamma/access') return Promise.resolve(new Response(JSON.stringify(allowed)));
      return Promise.resolve(new Response(JSON.stringify([thread('mine')])));
    });
    nodes.setState({ nodes: [me, beta, gamma] });
    const done = devices.getState().load();
    await flush();

    console.log('[Step 3/4] Gamma is shown and cached before Beta answers; Beta keeps its cache');
    let s = devices.getState();
    expect(ids(s.lists.gamma)).toEqual(['gamma-new']);
    expect(s.access.gamma).toEqual(allowed);
    expect(ids(s.lists.beta)).toEqual(['beta-chat']);
    expect(ids(stored().lists.gamma)).toEqual(['gamma-new']);
    expect(ids(stored().lists.beta)).toEqual(['beta-chat']);

    console.log('[Step 4/4] Beta finally fails (502): nothing of it is dropped');
    const fail = () => new Response('{"error":"node unreachable"}', { status: 502 });
    for (const r of betaReplies) r(fail());
    await flush();
    for (const r of betaReplies) r(fail());
    await done;
    s = devices.getState();
    expect(ids(s.lists.beta)).toEqual(['beta-chat']);
    expect(s.access.beta).toEqual(allowed);
    expect(ids(stored().lists.beta)).toEqual(['beta-chat']);
    expect(stored().access.beta).toEqual(allowed);
  });

  it('a later load refreshes Gamma while Beta is still pending, without asking Beta twice', async () => {
    const betaCalls: string[] = [];
    let gammaN = 0;
    f.mockImplementation((url: string) => {
      if (url.startsWith('/api/nodes/beta/')) {
        betaCalls.push(url);
        return new Promise<Response>(() => {});
      }
      if (url === '/api/nodes/gamma/threads') return Promise.resolve(new Response(JSON.stringify([thread(`g${++gammaN}`)])));
      if (url === '/api/nodes/gamma/access') return Promise.resolve(new Response(JSON.stringify(allowed)));
      return Promise.resolve(new Response('[]'));
    });
    useNodesStore.setState({ nodes: [me, beta, gamma] });
    useDevicesStore.setState({ lists: {}, access: {}, accessAt: {} });
    void useDevicesStore.getState().load();
    await flush();
    void useDevicesStore.getState().load();
    await flush();
    expect(ids(useDevicesStore.getState().lists.gamma)).toEqual(['g2']);
    expect(betaCalls.filter((u) => u.endsWith('/threads'))).toHaveLength(1);
  });
});
