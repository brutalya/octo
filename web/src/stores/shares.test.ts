import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { useSharesStore } from './shares';
import { useFilesStore } from './files';
import { setNodeBase } from '../api/client';
import type { ShareFile, ShareUnit } from '../api/shares';

const unit: ShareUnit = { id: 'U1', kind: 'folder', name: 'Plans', creator: 'me', members: ['me', 'pc'], autosync: false, mount: 'work/Plans' };
const file: ShareFile = {
  file_id: 'F1', path: 'secret-plan.md', kind: 'file', size: 4, modified: 1, holders: ['me', 'pc'], here: true, online: true,
  outdated: { ver: { ts: 9, by: 'pc' }, by: 'pc', renamed: false, path: 'secret-plan.md' },
};
const json = (v: unknown) => new Response(JSON.stringify(v), { status: 200, headers: { 'content-type': 'application/json' } });
const empty = () => new Response(null, { status: 204 });
type Call = [string, RequestInit | undefined];
const calls = (f: ReturnType<typeof vi.fn>) => (f.mock.calls as unknown as Call[]).map(([u, i]) => `${i?.method ?? 'GET'} ${u}`);
const body = (f: ReturnType<typeof vi.fn>, match: string) => {
  const c = (f.mock.calls as unknown as Call[]).find(([u, i]) => `${i?.method ?? 'GET'} ${u}` === match);
  return c ? JSON.parse(c[1]?.body as string) : undefined;
};

/** A server with one unit holding one file; every write answers 204. */
function server(extra: (url: string, init?: RequestInit) => Response | undefined = () => undefined) {
  return vi.fn(async (url: string, init?: RequestInit) => {
    const x = extra(url, init);
    if (x) return x;
    const m = init?.method ?? 'GET';
    if (m === 'GET' && url === '/api/shares') return json([unit]);
    if (m === 'GET' && url === '/api/shares/U1/files') return json([file]);
    if (m === 'GET' && url === '/api/files/private') return json([]);
    return empty();
  });
}

beforeEach(() => {
  localStorage.clear();
  setNodeBase(null);
  useSharesStore.setState({ units: [], files: {}, error: null });
  useFilesStore.setState({ entries: { private: [], public: [] }, preview: null, error: null });
});
afterEach(() => {
  vi.unstubAllGlobals();
  setNodeBase(null);
});

describe('shares store', () => {
  it('load lists the units and the files of each', async () => {
    const f = server();
    vi.stubGlobal('fetch', f);
    await useSharesStore.getState().load();
    expect(calls(f)).toEqual(['GET /api/shares', 'GET /api/shares/U1/files']);
    expect(useSharesStore.getState().units).toEqual([unit]);
    expect(useSharesStore.getState().files).toEqual({ U1: [file] });
  });

  it('always asks this device, even while another device is open for chats', async () => {
    const f = server();
    vi.stubGlobal('fetch', f);
    setNodeBase('vps');
    await useSharesStore.getState().load();
    expect(calls(f)[0]).toBe('GET /api/shares');
  });

  it('a failed load keeps what is shown and says nothing', async () => {
    useSharesStore.setState({ units: [unit], files: { U1: [file] } });
    vi.stubGlobal('fetch', vi.fn(async () => new Response('down', { status: 500 })));
    await useSharesStore.getState().load();
    expect(useSharesStore.getState().units).toEqual([unit]);
    expect(useSharesStore.getState().error).toBeNull();
  });

  it('sharing a Private path creates the unit in place, adds the devices and reloads both trees', async () => {
    const f = server((url, init) => (url === '/api/shares' && init?.method === 'POST' ? json(unit) : undefined));
    vi.stubGlobal('fetch', f);
    const got = await useSharesStore.getState().share({ from_path: 'work/Plans' }, ['pc', 'phone']);
    expect(got).toEqual(unit);
    expect(body(f, 'POST /api/shares')).toEqual({ from_path: 'work/Plans' });
    expect(calls(f)).toContain('POST /api/shares/U1/members');
    const added = (f.mock.calls as unknown as Call[]).filter(([u]) => u === '/api/shares/U1/members').map(([, i]) => JSON.parse(i?.body as string));
    expect(added).toEqual([{ node_id: 'pc' }, { node_id: 'phone' }]);
    expect(calls(f)).toContain('GET /api/shares');
    expect(calls(f)).toContain('GET /api/files/private');
  });

  it('a new shared folder is created by name', async () => {
    const f = server((url, init) => (url === '/api/shares' && init?.method === 'POST' ? json(unit) : undefined));
    vi.stubGlobal('fetch', f);
    await useSharesStore.getState().share({ name: 'Plans' }, []);
    expect(body(f, 'POST /api/shares')).toEqual({ name: 'Plans' });
    expect(calls(f)).not.toContain('POST /api/shares/U1/members');
  });

  it('members are added and removed on the unit', async () => {
    const f = server();
    vi.stubGlobal('fetch', f);
    await useSharesStore.getState().addMember('U1', 'phone');
    await useSharesStore.getState().removeMember('U1', 'pc');
    expect(body(f, 'POST /api/shares/U1/members')).toEqual({ node_id: 'phone' });
    expect(calls(f)).toContain('DELETE /api/shares/U1/members/pc');
  });

  it('leave posts and reloads the Private tree (held files come back unshared)', async () => {
    const f = server();
    vi.stubGlobal('fetch', f);
    await useSharesStore.getState().leave('U1');
    expect(calls(f)).toContain('POST /api/shares/U1/leave');
    expect(calls(f)).toContain('GET /api/files/private');
  });

  it('auto-sync and rename are PATCHes of the unit', async () => {
    const f = server((_url, init) => (init?.method === 'PATCH' ? json(unit) : undefined));
    vi.stubGlobal('fetch', f);
    await useSharesStore.getState().setAutosync('U1', true);
    expect(body(f, 'PATCH /api/shares/U1')).toEqual({ autosync: true });
    f.mockClear();
    await useSharesStore.getState().renameUnit(unit, 'Ideas');
    // The name is the unit's (every member); the mount is where it sits here.
    expect(body(f, 'PATCH /api/shares/U1')).toEqual({ name: 'Ideas', mount: 'work/Ideas' });
  });

  it('outdated files: Update, Keep mine and Save as copy send the newer version', async () => {
    const f = server((url) => (url.endsWith('/copy') ? json({ path: 'secret-plan (Pc).md' }) : undefined));
    vi.stubGlobal('fetch', f);
    const ver = { ts: 9, by: 'pc' };
    await useSharesStore.getState().update('U1', file);
    await useSharesStore.getState().keep('U1', file);
    await useSharesStore.getState().saveCopy('U1', file);
    expect(body(f, 'POST /api/shares/U1/files/F1/update')).toEqual({ ver });
    expect(body(f, 'POST /api/shares/U1/files/F1/keep')).toEqual({ ver });
    expect(body(f, 'POST /api/shares/U1/files/F1/copy')).toEqual({ ver });
  });

  it('get, get all, delete, rename, mkdir and upload hit the unit', async () => {
    const f = server((url) => (url.startsWith('/api/shares/U1/fetch') ? json({ fetched: 2 }) : undefined));
    vi.stubGlobal('fetch', f);
    const s = useSharesStore.getState();
    await s.get('U1', 'F1');
    expect(await s.getDir('U1', 'drafts')).toBe(2);
    await s.remove('U1', 'F1');
    await s.renameFile('U1', 'F1', 'drafts/b.md');
    await s.mkdir('U1', 'drafts/old');
    await s.upload('U1', 'drafts', [new File(['x'], 'n.txt')]);
    expect(calls(f)).toEqual(
      expect.arrayContaining([
        'POST /api/shares/U1/files/F1/fetch',
        'POST /api/shares/U1/fetch?path=drafts',
        'DELETE /api/shares/U1/files/F1',
        'PATCH /api/shares/U1/files/F1',
        'POST /api/shares/U1/dir?path=drafts%2Fold',
        'POST /api/shares/U1/files?path=drafts',
      ]),
    );
    expect(body(f, 'PATCH /api/shares/U1/files/F1')).toEqual({ path: 'drafts/b.md' });
  });

  it('a refused action lands in error', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ error: 'get the whole folder first' }), { status: 409 })));
    await useSharesStore.getState().renameFile('U1', 'D1', 'x');
    expect(useSharesStore.getState().error).toBe('get the whole folder first');
  });

  it('removing a member before the unit key arrived says to try again, not the raw error', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ error: 'share key mismatch' }), { status: 409 })));
    await useSharesStore.getState().removeMember('U1', 'pc');
    expect(useSharesStore.getState().error).toBe('This device is not ready to change the members yet. Try again shortly.');
  });

  it('a refused name shows the server reason', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ error: 'invalid name' }), { status: 400 })));
    await useSharesStore.getState().share({ name: 'a/b' }, []);
    expect(useSharesStore.getState().error).toBe('invalid name');
  });

  it('opening a file held here previews its content', async () => {
    vi.stubGlobal('fetch', server((url) => (url.endsWith('/content') ? new Response('hello', { status: 200 }) : undefined)));
    await useSharesStore.getState().open('U1', file, 'work/Plans/secret-plan.md');
    expect(useFilesStore.getState().preview).toMatchObject({ space: 'private', path: 'work/Plans/secret-plan.md', text: 'hello' });
  });

  it('never writes private names to localStorage (T6)', async () => {
    vi.stubGlobal('fetch', server((url, init) => (url === '/api/shares' && init?.method === 'POST' ? json(unit) : undefined)));
    const s = useSharesStore.getState();
    await s.load();
    await s.share({ from_path: 'work/Plans' }, ['pc']);
    await s.update('U1', file);
    const all = Object.keys(localStorage).map((k) => k + (localStorage.getItem(k) ?? '')).join('|');
    expect(all).not.toMatch(/Plans|secret-plan/);
  });
});
