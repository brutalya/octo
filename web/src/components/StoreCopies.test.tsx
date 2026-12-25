import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, act, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { StoreCopies } from './StoreCopies';
import type { VaultSummary } from '../api/client';
import type { StorageOwner, StorageView } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const MIN = 60_000;
const MB = 1024 ** 2;
let copies: VaultSummary[] | null;
let view: StorageView;
const up = (node_id: string, name: string | null, o: Partial<StorageOwner> = {}): StorageOwner => ({
  node_id, name, is_self: node_id === 'me', state: 'up_to_date', reason: null, bytes_done: 0, bytes_total: 0, up_to_date_at: null, ...o,
});
let restore: unknown;
let started: Response;
let f: ReturnType<typeof vi.fn>;
const calls = (m: string, u: string) =>
  f.mock.calls.filter((c) => c[0] === u && ((c[1] as RequestInit | undefined)?.method ?? 'GET') === m);
const status = (s: Partial<Record<string, unknown>>) => ({
  keeper: 'box', owner: 'pc', state: 'running', files: 214, bytes: 310 * MB, files_done: 0, bytes_done: 0,
  restored: 0, skipped: 0, failed: 0, error: null, status: null, ...s,
});

beforeEach(() => {
  const now = Date.now();
  copies = [
    { owner: 'me', name: null, ts: now - 4 * MIN, files: 10, bytes: 1200 * MB, digest: '' },
    { owner: 'pc', name: 'Pc', ts: now - 60 * MIN, files: 214, bytes: 310 * MB, digest: '' },
    { owner: 'gone', name: null, ts: now - 3 * 24 * 60 * MIN, files: 3, bytes: 2 * MB, digest: '' },
  ];
  view = { on: false, reachable: true, old_version: false, used: 1512 * MB, free: 1, owners: [up('me', 'Home'), up('pc', 'Pc'), up('gone', null)] };
  restore = null;
  started = json(status({}), 202);
  f = vi.fn(async (url: string, init?: RequestInit) => {
    const m = init?.method ?? 'GET';
    if (url === '/api/vault/restore' && m === 'GET') return json(restore);
    if (url === '/api/vault/restore' && m === 'DELETE') {
      restore = status({ state: 'cancelled', files_done: 92, bytes_done: 128 * MB, restored: 92 });
      return new Response(null, { status: 204 });
    }
    if (url === '/api/vault/box/restore') {
      if (started.status === 202) restore = status({});
      return started;
    }
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const show = () => render(<StoreCopies keeper="box" keeperName="Box" selfId="me" selfName="Home" view={view} copies={copies} />);

describe('StoreCopies', () => {
  it('storage off: each device with its size and age; this device has no restore', () => {
    show();
    const rows = within(screen.getByRole('list', { name: 'Stored on Box' })).getAllByRole('listitem');
    expect(rows.map((r) => r.textContent)).toEqual([
      'Home1.2 GB, 4 min ago',
      'Pc310 MB, 1 h agoRestore here',
      'Removed device2.0 MB, 3 days agoRestore here',
    ]);
    expect(screen.queryByRole('button', { name: 'Restore Home here' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore Removed device here' })).toBeInTheDocument();
  });

  it('storage on: how far each upload is, and why one waits', () => {
    const now = Date.now();
    view = {
      ...view, on: true, owners: [
        up('me', 'Home', { state: 'uploading', bytes_done: 300 * MB, bytes_total: 1200 * MB }),
        up('pc', 'Pc', { up_to_date_at: now - 2 * MIN }),
        up('lap', 'Laptop', { state: 'waiting', reason: 'no_space' }),
      ],
    };
    copies = [{ owner: 'pc', name: 'Pc', ts: now, files: 1, bytes: MB, digest: '' }];
    show();
    expect(screen.getAllByRole('listitem').map((r) => r.textContent)).toEqual([
      'Homeuploading300 MB of 1.2 GB', 'Pcup to date, 2 min agoRestore here', 'Laptopwaiting, no space left',
    ]);
    expect(screen.getByRole('progressbar', { name: 'Uploading Home' })).toHaveAttribute('aria-valuenow', '25');
    // Nothing whole of it there yet: nothing to restore.
    expect(screen.queryByRole('button', { name: 'Restore Laptop here' })).not.toBeInTheDocument();
  });

  it('an older storage device tells no progress: its copies are listed', () => {
    view = { ...view, on: true, old_version: true, reachable: false, used: null, free: null, owners: [up('me', 'Home', { up_to_date_at: Date.now() })] };
    show();
    expect(screen.getAllByRole('listitem').map((r) => r.textContent)).toEqual([
      'Homeup to date, just now', 'Pc310 MB, 1 h agoRestore here', 'Removed device2.0 MB, 3 days agoRestore here',
    ]);
  });

  it('a restore shows X of Y with a bar, and ends with what it restored', async () => {
    show();
    await userEvent.click(await screen.findByRole('button', { name: 'Restore Pc here' }));
    expect(JSON.parse((calls('POST', '/api/vault/box/restore')[0][1] as RequestInit).body as string)).toEqual({
      owner: 'pc',
    });
    restore = status({ files_done: 100, bytes_done: 128 * MB });
    expect(await screen.findByText('128 MB of 310 MB')).toBeInTheDocument();
    const bar = screen.getByRole('progressbar', { name: 'Restoring Pc' });
    expect(bar).toHaveAttribute('aria-valuenow', '41');
    expect(screen.getByText('Files land in Private as they arrive.')).toBeInTheDocument();
    // One restore at a time: the other copies wait.
    expect(screen.queryByRole('button', { name: 'Restore Pc here' })).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore Removed device here' })).toBeDisabled();
    restore = status({ state: 'done', files_done: 214, bytes_done: 310 * MB, restored: 214 });
    expect(await screen.findByText('Pc: 214 files restored')).toBeInTheDocument();
    expect(screen.queryByRole('progressbar')).not.toBeInTheDocument();
  });

  it('a finished restore says what failed and what was already here, without the check', async () => {
    show();
    await userEvent.click(await screen.findByRole('button', { name: 'Restore Pc here' }));
    restore = status({ state: 'done', files_done: 214, restored: 190, skipped: 10, failed: 14 });
    expect(await screen.findByText('Pc: 190 files restored, 10 already here, 14 failed')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument();
  });

  it('a restore that vanished (the server restarted) stops showing progress', async () => {
    show();
    await userEvent.click(await screen.findByRole('button', { name: 'Restore Pc here' }));
    await screen.findByRole('progressbar');
    restore = null;
    await waitFor(() => expect(screen.queryByRole('progressbar')).not.toBeInTheDocument());
    expect(screen.getByRole('button', { name: 'Restore Pc here' })).toBeEnabled();
    expect(screen.getByRole('button', { name: 'Restore Removed device here' })).toBeEnabled();
  });

  it('a second click while the start is on its way sends one request', async () => {
    let release: () => void = () => undefined;
    const slow = new Promise<void>((r) => (release = r));
    const inner = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (u: string, i?: RequestInit) => {
      if (u === '/api/vault/box/restore') await slow;
      return inner(u, i);
    });
    show();
    const btn = await screen.findByRole('button', { name: 'Restore Pc here' });
    await userEvent.click(btn);
    expect(btn).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Restore Removed device here' })).toBeDisabled();
    await userEvent.click(btn);
    release();
    await screen.findByRole('progressbar');
    expect(calls('POST', '/api/vault/box/restore')).toHaveLength(1);
  });

  it('a restore that was running when the row opened shows its progress', async () => {
    restore = status({ files_done: 10, bytes_done: 31 * MB });
    show();
    expect(await screen.findByText('31.0 MB of 310 MB')).toBeInTheDocument();
  });

  it('an old finished restore is not shown again', async () => {
    restore = status({ state: 'done', restored: 214 });
    show();
    await screen.findByRole('list', { name: 'Stored on Box' });
    await act(async () => {});
    expect(screen.queryByText(/files restored/)).not.toBeInTheDocument();
  });

  it('cancel stops it and offers to go on', async () => {
    show();
    await userEvent.click(await screen.findByRole('button', { name: 'Restore Pc here' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Cancel' }));
    expect(calls('DELETE', '/api/vault/restore')).toHaveLength(1);
    expect(await screen.findByText('Pc: 92 of 214 files restored')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument();
  });

  it('a restore that stops says why; Try again starts it once more', async () => {
    show();
    await userEvent.click(await screen.findByRole('button', { name: 'Restore Pc here' }));
    restore = status({ state: 'failed', files_done: 92, restored: 92, error: 'node unreachable', status: 502 });
    expect(await screen.findByText('Pc: 92 of 214 files restored')).toBeInTheDocument();
    expect(screen.getByText('Box went offline.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(calls('POST', '/api/vault/box/restore')).toHaveLength(2);
  });

  it('nothing restored and out of space: says so', async () => {
    show();
    await userEvent.click(await screen.findByRole('button', { name: 'Restore Pc here' }));
    restore = status({
      state: 'failed', error: 'not enough space here: 325058560 bytes needed, 125829120 free', status: 507,
    });
    expect(await screen.findByText('Pc: not restored')).toBeInTheDocument();
    expect(screen.getByText('Not enough space on this device: needs 310 MB, 120 MB free.')).toBeInTheDocument();
  });

  it('a restore refused up front says why in place', async () => {
    started = json({ error: 'a restore is already running' }, 409);
    show();
    await userEvent.click(await screen.findByRole('button', { name: 'Restore Pc here' }));
    expect(await screen.findByText('a restore is already running')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore Pc here' })).toBeInTheDocument();
  });
});
