import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, within, waitFor, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { StorageCard } from './StorageCard';
import { useNodesStore } from '../stores/nodes';
import type { NodeInfo, PublicStorageView, StorageView } from '../api/types';

const GB = 1024 ** 3;
const node = (node_id: string, name: string, o: Partial<NodeInfo> = {}): NodeInfo => ({
  node_id, name, is_self: false, online: true, trust: 'public', agents: false, private: 'none', stores: false, ...o,
});
const me = node('me', 'Home', { is_self: true, trust: null, agents: null, private: undefined });
const pc = node('pc', 'Pc', { trust: 'full', private: 'full' });
const box = node('box', 'Box');
const words = Array.from({ length: 12 }, (_, i) => `word${i + 1}`);

let nodes: NodeInfo[];
let view: StorageView;
let open: PublicStorageView | null;
let only: { files: number; bytes: number; old: number };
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
  view = { on: false, reachable: true, old_version: false, used: 0, free: 91 * GB, done: 0, total: 6 * GB, waits: null };
  only = { files: 0, bytes: 0, old: 0 };
  open = null;
  phrase = { key: { id: 'k', by: 'me', ts: 1 }, made: null };
  fail = {};
  f = vi.fn(async (url: string, init?: RequestInit) => {
    const m = init?.method ?? 'GET';
    if (fail[`${m} ${url}`]) return json({ error: 'refused' }, fail[`${m} ${url}`]);
    if (url === '/api/nodes') return json(nodes);
    if (url === '/api/storage/box' && m === 'DELETE') {
      view = { ...view, used: 0, done: 0 };
      return new Response(null, { status: 204 });
    }
    if (url === '/api/storage/box') return json(view);
    if (url === '/api/storage/box/only') return json(only);
    if (url === '/api/recovery') return json(phrase);
    if (url === '/api/recovery/phrase/draft') return json({ words });
    if (url === '/api/recovery/phrase') return json({ id: 'k' });
    if (url === '/api/public/storage/box' && open) return json(open);
    if (url === '/api/nodes/box/storage' && 'public' in (JSON.parse(init?.body as string) as object)) {
      open = { ...(open as PublicStorageView), on: (JSON.parse(init?.body as string) as { public: boolean }).public };
      return new Response(null, { status: 204 });
    }
    if (url === '/api/nodes/box/storage') {
      view = { ...view, on: (JSON.parse(init?.body as string) as { private: boolean }).private };
      return new Response(null, { status: 204 });
    }
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

async function show(n = box) {
  useNodesStore.setState({ nodes });
  render(<StorageCard n={n} selfName="Home" />);
  await act(async () => {});
}
const button = (name: string) => screen.findByRole('button', { name });
const keeps = () => {
  view = { ...view, used: 6 * GB, done: 6 * GB };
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

  it('a device with access can open them', async () => {
    await show({ ...box, private: 'full' });
    expect(await screen.findByText(/^Box can keep your Private files encrypted/)).toBeInTheDocument();
    expect(screen.queryByText(/cannot open them/)).toBeNull();
  });

  it('off and out of reach: not shown as if it stored nothing', async () => {
    view = { ...view, reachable: false, used: null, free: null };
    await show({ ...box, online: false });
    expect(screen.getByText('Box is offline')).toBeInTheDocument();
    expect(screen.queryByText(/can keep your Private files/)).toBeNull();
    expect(await button('Delete stored files...')).toBeDisabled();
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

  it('on: its space, and no bar with everything there; Turn off deletes nothing', async () => {
    keeps();
    view.on = true;
    await show();
    expect(screen.getByText('6.0 GB')).toBeInTheDocument();
    expect(screen.queryByRole('progressbar')).toBeNull();
    expect(screen.queryByRole('button', { name: 'Delete stored files...' })).toBeNull();
    await userEvent.click(await button('Turn off'));
    expect(await screen.findByText('Off. New changes are not uploaded. What is stored stays.')).toBeInTheDocument();
    expect(changes()).toEqual(['PATCH /api/nodes/box/storage {"private":false}']);
  });

  it('on: how far the upload is, and why it waits', async () => {
    view = { ...view, on: true, used: 2 * GB, done: 2 * GB };
    await show();
    expect(await screen.findByText('Uploading')).toBeInTheDocument();
    expect(screen.getByText('2.0 GB of 6.0 GB')).toBeInTheDocument();
    expect(screen.getByRole('progressbar', { name: 'Uploading' })).toHaveAttribute('aria-valuenow', '33');
    view = { ...view, waits: 'no_space' };
    expect(await screen.findByText('Uploading: waiting, no space left', {}, { timeout: 4000 })).toBeInTheDocument();
  });

  it('offline with everything there: nothing waits', async () => {
    keeps();
    view = { ...view, on: true, reachable: false, used: null, free: null, waits: 'offline' };
    await show({ ...box, online: false });
    expect(await screen.findByText('Box is offline')).toBeInTheDocument();
    expect(screen.queryByRole('progressbar')).toBeNull();
  });

  it('an older one is not turned off: it would delete everything', async () => {
    view = { ...view, on: true, reachable: false, old_version: true, used: null, free: null };
    await show();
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
    only = { files: 1, bytes: GB / 2, old: 3 };
    await show();
    await userEvent.click(await button('Delete stored files...'));
    const ask = await screen.findByRole('alertdialog', { name: 'Delete stored files on Box?' });
    expect(within(ask).getAllByRole('listitem').map((l) => l.textContent)).toEqual([
      'Lost for good: 1 file, 512 MB, stored only here',
      'Lost for good: 3 deleted or replaced files, stored only here',
      'The files on Home and Pc stay',
    ]);
    expect(within(ask).getByText('Frees 6.0 GB.')).toBeInTheDocument();
    expect(changes()).toEqual([]);
    await userEvent.click(within(ask).getByRole('button', { name: 'Delete' }));
    expect(await button('Turn on')).toBeInTheDocument();
    expect(changes()).toEqual(['DELETE /api/storage/box']);
    await waitFor(() => expect(screen.queryByRole('button', { name: 'Delete stored files...' })).toBeNull());
  });

  it('nothing is lost when the other devices have everything', async () => {
    keeps();
    await show();
    await userEvent.click(await button('Delete stored files...'));
    const ask = await screen.findByRole('alertdialog');
    expect(within(ask).getAllByRole('listitem').map((l) => l.textContent)).toEqual(['The files on Home and Pc stay']);
  });

  it('is not deleted when what would be lost is unknown', async () => {
    keeps();
    fail['GET /api/storage/box/only'] = 502;
    await show();
    await userEvent.click(await button('Delete stored files...'));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(changes()).toEqual([]);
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
      expect(f.mock.calls.some((c) => String(c[0]).includes('/api/storage/'))).toBe(false);
    });
  });
});
