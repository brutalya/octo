import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, within, waitFor, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { StorageCard } from './StorageCard';
import { useNodesStore } from '../stores/nodes';
import type { NodeInfo, PublicStorageView, StorageOwner, StorageView } from '../api/types';

const GB = 1024 ** 3;
const DAY = 86_400_000;
const node = (node_id: string, name: string, o: Partial<NodeInfo> = {}): NodeInfo => ({
  node_id, name, is_self: false, online: true, trust: 'public', agents: false, private: 'none', stores: false, ...o,
});
const me = node('me', 'Home', { is_self: true, trust: null, agents: null, private: undefined });
const pc = node('pc', 'Pc', { trust: 'full', private: 'full' });
const box = node('box', 'Box');
const nas = node('nas', 'Nas', { private: 'stores', stores: true });
const owner = (node_id: string, name: string | null, o: Partial<StorageOwner> = {}): StorageOwner => ({
  node_id, name, is_self: node_id === 'me', state: 'up_to_date', reason: null, bytes_done: GB, bytes_total: GB, up_to_date_at: Date.now() - DAY, ...o,
});
const copy = (o: string, ts = Date.now() - DAY) => ({ owner: o, name: { me: 'Home', pc: 'Pc' }[o] ?? null, ts, files: 1, bytes: GB / 2, digest: `${o} files` });
const words = Array.from({ length: 12 }, (_, i) => `word${i + 1}`);

let nodes: NodeInfo[];
let view: StorageView;
let open: PublicStorageView | null;
let copies: Record<string, unknown[]>;
let removed: Record<string, { path: string; blob: string }[]>;
let phrase: unknown;
let fail: Record<string, number>;
let f: ReturnType<typeof vi.fn>;
const changes = () =>
  f.mock.calls
    .map((c) => `${(c[1] as RequestInit | undefined)?.method ?? 'GET'} ${c[0]} ${(c[1] as RequestInit | undefined)?.body ?? ''}`.trim())
    .filter((c) => !c.startsWith('GET'));
const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });

beforeEach(() => {
  nodes = [me, box, pc];
  view = { on: false, reachable: true, old_version: false, used: 0, free: 91 * GB, owners: [] };
  copies = {};
  open = null;
  removed = {};
  phrase = { key: { id: 'k', by: 'me', ts: 1 }, made: null };
  fail = {};
  f = vi.fn(async (url: string, init?: RequestInit) => {
    const m = init?.method ?? 'GET';
    if (fail[`${m} ${url}`]) return json({ error: 'refused' }, fail[`${m} ${url}`]);
    if (url === '/api/nodes') return json(nodes);
    if (url === '/api/vault/box/storage') return json(view);
    if (url === '/api/vault/restore') return json(null);
    if (url === '/api/recovery') return json(phrase);
    if (url === '/api/recovery/phrase/draft') return json({ words });
    if (url === '/api/recovery/phrase') return json({ id: 'k' });
    if (url === '/api/files/private') return json([{ path: 'a', kind: 'file', size: 2 * GB, modified: 1 }, { path: 'd', kind: 'dir', size: 0, modified: 1 }]);
    if (url === '/api/nodes/pc/files/private') return json([{ path: 'b', kind: 'file', size: 4 * GB, modified: 1 }]);
    const r = /^\/api\/vault\/(\w+)\/removed\?owner=(\w+)$/.exec(url);
    if (r) return json({ files: removed[`${r[1]}/${r[2]}`] ?? [] });
    const v = /^\/api\/vault\/(\w+)$/.exec(url);
    if (v) return json({ owners: copies[v[1]] ?? [] });
    if (url === '/api/public/storage/box' && open) return json(open);
    if (url === '/api/nodes/box/storage' && 'public' in (JSON.parse(init?.body as string) as object)) {
      open = { ...(open as PublicStorageView), on: (JSON.parse(init?.body as string) as { public: boolean }).public };
      return new Response(null, { status: 204 });
    }
    if (url === '/api/nodes/box/storage') {
      view = { ...view, on: (JSON.parse(init?.body as string) as { private: boolean }).private };
      return new Response(null, { status: 204 });
    }
    if (url === '/api/vault/box/stored') {
      view = { ...view, used: 0, owners: [] };
      copies.box = [];
      return new Response(null, { status: 204 });
    }
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

async function show(n = box, keeper = false) {
  useNodesStore.setState({ nodes });
  render(<StorageCard n={n} selfId="me" selfName="Home" keeper={keeper} />);
  await act(async () => {});
}
const button = (name: string) => screen.findByRole('button', { name });
const keeps = () => {
  view = { ...view, used: 6 * GB, owners: [owner('me', 'Home'), owner('pc', 'Pc'), owner('gone', null)] };
  copies.box = [copy('me'), copy('pc'), copy('gone')];
};

describe('StorageCard', () => {
  it('off and empty: how much it needs and has free; Turn on turns it on', async () => {
    await show();
    expect(await screen.findByText('6.0 GB')).toBeInTheDocument();
    expect(screen.getByText('91.0 GB')).toBeInTheDocument();
    expect(screen.getByText(/^Box can keep your Private files encrypted.*It cannot open them\.$/)).toBeInTheDocument();
    await userEvent.click(await button('Turn on'));
    expect(changes()).toEqual(['PATCH /api/nodes/box/storage {"private":true}']);
    expect(await button('Turn off')).toBeEnabled();
  });

  it('a device with access can open them, and one that is offline makes the size a lower bound', async () => {
    nodes = [me, { ...pc, online: false }, box];
    await show({ ...box, private: 'full' });
    expect(await screen.findByText('at least 2.0 GB')).toBeInTheDocument();
    expect(screen.queryByText(/cannot open them/)).toBeNull();
  });

  it('its own Private is not among what it would store', async () => {
    nodes = [me, { ...pc, node_id: 'box', name: 'Box' }];
    await show({ ...box, private: 'full' });
    expect(await screen.findByText('2.0 GB')).toBeInTheDocument();
  });

  it('off and out of reach: not shown as if it stored nothing', async () => {
    view = { ...view, reachable: false, used: null, free: null };
    await show({ ...box, online: false });
    expect(screen.getByText('Box is offline')).toBeInTheDocument();
    expect(screen.queryByText(/can keep your Private files/)).toBeNull();
    expect(await button('Delete stored files...')).toBeDisabled();
  });

  it('a list of copies that failed once is asked for again', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      keeps();
      fail['GET /api/vault/box'] = 502;
      await show();
      expect(screen.queryByRole('button', { name: 'Restore Pc here' })).toBeNull();
      fail = {};
      await act(() => vi.advanceTimersByTimeAsync(3100));
      expect(await button('Restore Pc here')).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it('turned off, it shows the size and age of now, not of when the page opened', async () => {
    keeps();
    view.on = true;
    await show();
    await button('Restore Pc here');
    copies.box = [{ ...copy('pc', Date.now()), bytes: 5 * GB }];
    await userEvent.click(await button('Turn off'));
    expect(await screen.findByText('5.0 GB, just now')).toBeInTheDocument();
  });

  it('just back in through it: its copies, without saying that its storage is off', async () => {
    keeps();
    await show(box, true);
    expect(await button('Restore Pc here')).toBeInTheDocument();
    expect(screen.queryByText(/^Off\./)).toBeNull();
    expect(screen.queryByRole('button', { name: /Turn on|Delete stored/ })).toBeNull();
  });

  it('an older one with access stores nothing: it can be turned off', async () => {
    view = { ...view, on: true, reachable: false, old_version: true, used: null, free: null };
    await show({ ...box, private: 'full' });
    await userEvent.click(await button('Turn off'));
    expect(changes()).toEqual(['PATCH /api/nodes/box/storage {"private":false}']);
  });

  it('without a recovery phrase it makes one first, then turns on', async () => {
    phrase = { key: null, made: null };
    await show();
    await userEvent.click(await button('Turn on'));
    expect(await screen.findByText('Write these words down')).toBeInTheDocument();
    console.log('[Step 1/2] cancel: nothing is turned on');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(changes()).toEqual(['POST /api/recovery/phrase/draft']);
    console.log('[Step 2/2] again, to the end');
    await userEvent.click(await button('Turn on'));
    await userEvent.click(await button('I wrote them down'));
    for (const i of screen.getAllByRole('textbox')) {
      await userEvent.type(i, `word${/\d+/.exec(i.getAttribute('aria-label') ?? '')?.[0]}`);
    }
    await userEvent.click(screen.getByRole('button', { name: 'Save phrase' }));
    expect(await button('Turn off')).toBeInTheDocument();
    expect(changes().slice(-1)).toEqual(['PATCH /api/nodes/box/storage {"private":true}']);
  });

  it('on: its space and every upload; Turn off deletes nothing and keeps the list', async () => {
    keeps();
    view.on = true;
    await show();
    expect(screen.getByText('6.0 GB')).toBeInTheDocument();
    expect(await button('Restore Pc here')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Delete stored files...' })).toBeNull();
    await userEvent.click(await button('Turn off'));
    expect(await screen.findByText(/^Off\. New changes are not uploaded/)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore Pc here' })).toBeInTheDocument();
    expect(changes()).toEqual(['PATCH /api/nodes/box/storage {"private":false}']);
  });

  it('an older one is not turned off: it would delete everything', async () => {
    view = { ...view, on: true, reachable: false, old_version: true, used: null, free: null };
    copies.box = [copy('pc')];
    await show();
    expect(await button('Restore Pc here')).toBeInTheDocument();
    await userEvent.click(await button('Turn off'));
    const ask = screen.getByRole('alertdialog', { name: 'Update Box first' });
    await userEvent.click(within(ask).getByRole('button', { name: 'Close' }));
    expect(await button('Turn off')).toBeInTheDocument();
    expect(changes()).toEqual([]);
  });

  it('out of reach it cannot be turned off: it could be an older one', async () => {
    view = { ...view, on: true, reachable: false, used: null, free: null };
    await show({ ...box, online: false });
    expect(await button('Turn off')).toBeDisabled();
    expect(screen.getByText('Box is offline')).toBeInTheDocument();
  });

  it('deleting names what only it has, and asks first', async () => {
    keeps();
    removed['box/me'] = [{ path: 'x', blob: '1' }, { path: 'y', blob: '2' }];
    removed['box/pc'] = [{ path: 'z', blob: '3' }];
    await show();
    await userEvent.click(await button('Delete stored files...'));
    const ask = await screen.findByRole('alertdialog', { name: 'Delete stored files on Box?' });
    expect(within(ask).getAllByRole('listitem').map((l) => l.textContent)).toEqual([
      'Lost for good: 3 deleted or replaced files, stored only here',
      'Lost for good: 512 MB of a removed device, stored only here',
      'The files on Home and Pc stay',
    ]);
    expect(within(ask).getByText('Frees 6.0 GB.')).toBeInTheDocument();
    expect(changes()).toEqual([]);
    await userEvent.click(within(ask).getByRole('button', { name: 'Delete' }));
    expect(await button('Turn on')).toBeInTheDocument();
    expect(changes()).toEqual(['DELETE /api/vault/box/stored']);
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Delete stored files...' })).toBeNull());
  });

  it('what another storage device has too is not lost', async () => {
    keeps();
    nodes = [me, box, pc, nas];
    removed['box/me'] = [{ path: 'x', blob: '1' }, { path: 'y', blob: '2' }];
    removed['nas/me'] = [{ path: 'x', blob: '1' }];
    // The same files, that got there earlier.
    copies.nas = [copy('gone', Date.now() - 2 * DAY)];
    await show();
    await userEvent.click(await button('Delete stored files...'));
    const ask = await screen.findByRole('alertdialog');
    expect(within(ask).getAllByRole('listitem').map((l) => l.textContent)).toEqual([
      'Lost for good: 1 deleted or replaced file, stored only here',
      'The files on Home and Pc stay',
    ]);
  });

  it('deleting asked before the list of copies is in compares the same way', async () => {
    keeps();
    nodes = [me, box, pc, nas];
    copies.nas = [copy('gone')];
    let first = true;
    const inner = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation((u: string, i?: RequestInit) => {
      if (u !== '/api/vault/box' || !first) return inner(u, i);
      first = false;
      return new Promise(() => undefined);
    });
    await show();
    await userEvent.click(await button('Delete stored files...'));
    const ask = await screen.findByRole('alertdialog');
    expect(within(ask).queryByText(/Lost for good/)).toBeNull();
  });

  it('says so when what it holds could not be read', async () => {
    keeps();
    fail['GET /api/vault/box/removed?owner=pc'] = 409;
    await show();
    await userEvent.click(await button('Delete stored files...'));
    expect(await screen.findByText('Some stored files could not be read, so more may be lost')).toBeInTheDocument();
  });

  it('a refusal is shown in place', async () => {
    fail['PATCH /api/nodes/box/storage'] = 403;
    await show();
    await userEvent.click(await button('Turn on'));
    expect(await screen.findByRole('alert')).toHaveTextContent('refused');
    expect(await button('Turn on')).toBeEnabled();
  });

  describe('Public', () => {
    const part = async () => within(await screen.findByRole('region', { name: 'Public storage' }));
    beforeEach(() => {
      open = { on: false, old_version: false, free: 85 * GB, done: 0, total: 3 * GB };
    });

    it('off: what it would do and needs; turned on, it shows what it still gets', async () => {
      await show();
      let p = await part();
      expect(p.getByText('Box will keep every Public file, so your devices get them when the others are off.')).toBeInTheDocument();
      expect(p.getByText('3.0 GB')).toBeInTheDocument();
      expect(screen.getByText('85.0 GB')).toBeInTheDocument();
      open = { ...(open as PublicStorageView), done: GB };
      await userEvent.click(p.getByRole('button', { name: 'Turn on' }));
      expect(changes()).toEqual(['PATCH /api/nodes/box/storage {"public":true}']);
      p = await part();
      expect(p.getByText('1.0 GB of 3.0 GB')).toBeInTheDocument();
      expect(p.getByRole('progressbar', { name: 'Getting files' })).toHaveAttribute('aria-valuenow', '33');
    });

    it('with everything there is no bar; turned off, nothing is offered to delete', async () => {
      open = { on: true, old_version: false, free: null, done: 3 * GB, total: 3 * GB };
      await show();
      const p = await part();
      expect(p.queryByRole('progressbar')).toBeNull();
      await userEvent.click(p.getByRole('button', { name: 'Turn off' }));
      expect(await p.findByRole('button', { name: 'Turn on' })).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: /Delete/ })).toBeNull();
    });

    it('a refusal says why', async () => {
      fail['PATCH /api/nodes/box/storage'] = 409;
      await show();
      const p = await part();
      await userEvent.click(p.getByRole('button', { name: 'Turn on' }));
      expect(await p.findByRole('alert')).toHaveTextContent('refused');
    });

    it('this device has only the Public part', async () => {
      await show({ ...box, is_self: true });
      await part();
      expect(screen.queryByRole('region', { name: 'Private storage' })).toBeNull();
      expect(f.mock.calls.some((c) => String(c[0]).includes('/vault/'))).toBe(false);
    });
  });

  it('just back in through it: nothing is offered until it answers', async () => {
    view = { ...view, reachable: false, used: null, free: null };
    await show(box, true);
    expect(screen.queryByRole('region')).toBeNull();
  });
});
