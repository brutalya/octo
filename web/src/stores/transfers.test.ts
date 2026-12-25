import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { listenForRetry, useTransfersStore, POLL_MS } from './transfers';
import { useFilesStore } from './files';
import type { TransferView } from '../api/transfers';

const json = (v: unknown, status = 200) =>
  new Response(JSON.stringify(v), { status, headers: { 'content-type': 'application/json' } });
const view = (o: Partial<TransferView>): TransferView => ({
  id: 't1', space: 'public', path: 'big.bin', to_space: 'public', to_path: 'big.bin',
  from: 'lin', from_name: 'linux', bytes_done: 0, total: 0, state: 'queued', ...o,
});

/** A server whose transfer list the test sets; records every call. */
function server() {
  const s = { list: [] as TransferView[], calls: [] as [string, RequestInit | undefined][], nextId: 1 };
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    s.calls.push([url, init]);
    if (url === '/api/files/fetch') return json({ id: `t${s.nextId++}` }, 202);
    if (url === '/api/transfers') return json(s.list);
    if (url.startsWith('/api/transfers/')) return new Response(null, { status: 204 });
    if (url === '/api/files/public/free') return json({ free: 9_800_000_000 });
    return json([]);
  }));
  return s;
}

const state = () => useTransfersStore.getState();

beforeEach(() => {
  vi.useFakeTimers();
  useTransfersStore.setState({ list: [], uploads: [], batch: [], free: { public: null, private: null } });
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('transfers store', () => {
  it('Retry in the Android notification starts the named failed transfers again', async () => {
    const s = server();
    s.list = [view({ id: 't7', path: 'a.bin', to_path: 'a.bin', state: 'failed', total: 5 }), view({ id: 't8', state: 'failed' })];
    const stop = listenForRetry();
    window.dispatchEvent(new CustomEvent('octo-retry', { detail: ['t7'] }));
    await vi.advanceTimersByTimeAsync(0);
    stop();
    const asked = s.calls.filter(([url]) => url === '/api/files/fetch');
    expect(asked).toHaveLength(1);
    expect(JSON.parse(asked[0][1]?.body as string)).toMatchObject({ path: 'a.bin', size: 5 });
  });

  it('start asks the server to pull the file and polls it until it lands; then the tree reloads and onDone runs', async () => {
    const s = server();
    const load = vi.fn(async () => {});
    useFilesStore.setState({ load });
    const onDone = vi.fn();
    s.list = [view({ state: 'running', bytes_done: 10, total: 100 })];
    const id = await state().start({ space: 'public', path: 'big.bin', from: ['lin'] }, 100, onDone);
    expect(id).toBe('t1');
    const [url, init] = s.calls[0];
    expect(url).toBe('/api/files/fetch');
    expect(JSON.parse(init?.body as string)).toEqual({ space: 'public', path: 'big.bin', from: ['lin'], size: 100 });
    expect(state().list[0].bytes_done).toBe(10);
    expect(state().batch).toEqual(['t1']);

    s.list = [view({ state: 'running', bytes_done: 60, total: 100 })];
    await vi.advanceTimersByTimeAsync(POLL_MS);
    expect(state().list[0].bytes_done).toBe(60);
    expect(onDone).not.toHaveBeenCalled();

    s.list = [view({ state: 'done', bytes_done: 100, total: 100 })];
    await vi.advanceTimersByTimeAsync(POLL_MS);
    expect(onDone).toHaveBeenCalledTimes(1);
    expect(load).toHaveBeenCalledWith('public');
    expect(state().batch).toEqual([]);

    // nothing active: polling stops
    const n = s.calls.length;
    await vi.advanceTimersByTimeAsync(POLL_MS * 4);
    expect(s.calls.length).toBe(n);
  });

  it('a failed transfer keeps its reason; retry starts it again with the same request and onDone', async () => {
    const s = server();
    useFilesStore.setState({ load: vi.fn(async () => {}) });
    const onDone = vi.fn();
    s.list = [view({ state: 'failed', bytes_done: 40, total: 100, reason: 'linux went offline' })];
    await state().start({ space: 'public', path: 'big.bin', from: ['lin'], to_space: 'private', to_path: 'big (1).bin' }, 100, onDone);
    expect(state().list[0].reason).toBe('linux went offline');
    expect(onDone).not.toHaveBeenCalled();

    s.list = [view({ id: 't2', state: 'done', bytes_done: 100, total: 100 })];
    await state().retry('t1');
    const posts = s.calls.filter(([u]) => u === '/api/files/fetch').map(([, i]) => JSON.parse(i?.body as string));
    expect(posts).toHaveLength(2);
    expect(posts[1]).toEqual(posts[0]);
    expect(onDone).toHaveBeenCalledTimes(1);
  });

  it('fetchNow resolves once the file landed here, and fails with the reason when the pull fails', async () => {
    const s = server();
    const load = vi.fn(async () => {});
    useFilesStore.setState({ load });
    s.list = [view({ state: 'running', bytes_done: 10, total: 100 })];
    let landed = false;
    const p = state().fetchNow({ space: 'public', path: 'big.bin', from: ['lin'] }, 100).then(() => (landed = true));
    await vi.advanceTimersByTimeAsync(0);
    expect(landed).toBe(false);
    expect(state().batch).toEqual(['t1']);
    s.list = [view({ state: 'done', bytes_done: 100, total: 100 })];
    await vi.advanceTimersByTimeAsync(POLL_MS);
    await p;
    expect(landed).toBe(true);
    expect(load).toHaveBeenCalledWith('public');

    s.list = [view({ id: 't2', state: 'failed', bytes_done: 5, total: 100, reason: 'linux went offline' })];
    await expect(state().fetchNow({ space: 'public', path: 'big.bin', from: ['lin'] }, 100)).rejects.toThrow('linux went offline');
  });

  it('two callers of a pull already on its way both hear how it ended', async () => {
    const s = server();
    useFilesStore.setState({ load: vi.fn(async () => {}) });
    s.list = [view({ state: 'running', bytes_done: 10, total: 100 })];
    const onDone = vi.fn();
    const first = state().fetchNow({ space: 'public', path: 'big.bin', from: ['lin'] }, 100);
    await vi.advanceTimersByTimeAsync(0);
    s.nextId = 1; // the server answers with the transfer already running
    const second = state().fetchNow({ space: 'public', path: 'big.bin', from: ['lin'] }, 100);
    await vi.advanceTimersByTimeAsync(0);
    s.nextId = 1;
    await state().start({ space: 'public', path: 'big.bin', from: ['lin'] }, 100, onDone);
    s.list = [view({ state: 'done', bytes_done: 100, total: 100 })];
    await vi.advanceTimersByTimeAsync(POLL_MS);
    await expect(first).resolves.toBeUndefined();
    await expect(second).resolves.toBeUndefined();
    expect(onDone).toHaveBeenCalledTimes(1);
  });

  it('a failed row is cleared once its Retry is under way: the old transfer is dismissed on the server', async () => {
    const s = server();
    useFilesStore.setState({ load: vi.fn(async () => {}) });
    s.list = [view({ state: 'failed', bytes_done: 40, total: 100, reason: 'linux went offline' })];
    await state().start({ space: 'public', path: 'big.bin', from: ['lin'] }, 100);
    s.list = [
      view({ state: 'failed', bytes_done: 40, total: 100, reason: 'linux went offline' }),
      view({ id: 't2', state: 'running', bytes_done: 1, total: 100 }),
    ];
    await state().retry('t1');
    const deletes = s.calls.filter(([, i]) => i?.method === 'DELETE').map(([u]) => u);
    expect(deletes).toEqual(['/api/transfers/t1']);
    expect(state().list.map((t) => t.id)).toEqual(['t2']);
  });

  it('deleting a file clears the failed transfers to or from it (also below a deleted folder)', async () => {
    const s = server();
    s.list = [
      view({ id: 't1', path: 'docs/a.bin', to_path: 'docs/a.bin', state: 'failed', reason: 'x' }),
      view({ id: 't2', path: 'other.bin', to_path: 'other.bin', state: 'failed', reason: 'x' }),
      view({ id: 't3', path: 'docs/b.bin', to_path: 'docs/b.bin', state: 'running' }),
      view({ id: 't4', space: 'private', path: 'docs/a.bin', to_space: 'private', to_path: 'docs/a.bin', state: 'failed', reason: 'x' }),
    ];
    await state().refresh();
    await state().forget('public', 'docs');
    const deletes = s.calls.filter(([, i]) => i?.method === 'DELETE').map(([u]) => u);
    expect(deletes).toEqual(['/api/transfers/t1']);
    expect(state().list.map((t) => t.id)).toEqual(['t2', 't3', 't4']);
  });

  it('cancelAll cancels every waiting or running transfer and stops uploads', async () => {
    const s = server();
    s.list = [
      view({ id: 't1', state: 'running', bytes_done: 5, total: 10 }),
      view({ id: 't2', path: 'b', to_path: 'b', state: 'queued' }),
      view({ id: 't3', path: 'c', to_path: 'c', state: 'failed', reason: 'x' }),
    ];
    await state().refresh();
    const up = state().beginUpload('public', 'n.bin', 50);
    await state().cancelAll();
    const deletes = s.calls.filter(([, i]) => i?.method === 'DELETE').map(([u]) => u);
    expect(deletes).toEqual(['/api/transfers/t1', '/api/transfers/t2']);
    expect(up.signal.aborted).toBe(true);
  });

  it('an upload is tracked with its progress until it ends', () => {
    const up = state().beginUpload('public', 'docs/n.bin', 200);
    expect(state().uploads).toEqual([expect.objectContaining({ path: 'docs/n.bin', done: 0, total: 200, state: 'running' })]);
    expect(state().batch).toEqual([up.id]);
    up.progress(80);
    expect(state().uploads[0].done).toBe(80);
    up.end();
    // the only item ended: the batch is over
    expect(state().batch).toEqual([]);
    expect(state().uploads).toEqual([]);
  });

  it('loadFree keeps the free space of a space here', async () => {
    server();
    await state().loadFree('public');
    expect(state().free.public).toBe(9_800_000_000);
  });
});
