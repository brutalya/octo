import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { usePinsStore, chatWindow, terminalWindow } from './pins';
import type { Window as Pin } from '../api/types';

let saved: Pin[];
let rev: number;
let f: ReturnType<typeof vi.fn>;
/** PUTs wait for this when set (a slow device). */
let gate: Promise<void> | null;

const device = async (url: string, init?: RequestInit) => {
  if (url !== '/api/windows/pins') return new Response('nope', { status: 404 });
  if (init?.method === 'PUT') {
    if (gate) await gate;
    const match = new Headers(init.headers).get('if-match');
    if (match !== null && match !== `"${rev}"`) return new Response('{"error":"pins changed elsewhere"}', { status: 409 });
    saved = JSON.parse(String(init.body)) as Pin[];
    rev += 1;
  }
  return new Response(JSON.stringify(saved), { headers: { etag: `"${rev}"` } });
};

beforeEach(() => {
  localStorage.clear();
  saved = [];
  rev = 0;
  gate = null;
  usePinsStore.getState().reset();
  f = vi.fn(device);
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

const pins = () => usePinsStore.getState().pins;
const puts = () => f.mock.calls.filter(([, init]) => (init as RequestInit | undefined)?.method === 'PUT');
const chat = (device: string, ref: string, title = ref) => chatWindow(device, ref, title);

describe('pins store', () => {
  it('pins a window to Pinned or to its device, in order, and saves the list', async () => {
    const s = usePinsStore.getState();
    await s.pin(chat('pc', 't1', 'Taxes'), 'pinned');
    await s.pin(chat('lin', 't2'), 'device');
    await s.pin({ device_id: 'lin', kind: 'port', ref: '3000', title: ':3000' }, 'pinned');
    expect(pins().map((p) => [p.device_id, p.ref, p.place])).toEqual([
      ['pc', 't1', 'pinned'],
      ['lin', 't2', 'device'],
      ['lin', '3000', 'pinned'],
    ]);
    expect(saved).toEqual(pins());
    expect(pins()[0].title).toBe('Taxes');
  });

  it('pinning again moves the window between Pinned and its device, keeping its place in line', async () => {
    const s = usePinsStore.getState();
    await s.pin(chat('pc', 't1'), 'pinned');
    await s.pin(chat('pc', 't2'), 'pinned');
    await s.rename('pc', 'chat', 't1', 'Mine');
    await s.pin(chat('pc', 't1'), 'device');
    expect(pins().map((p) => [p.ref, p.place, p.label])).toEqual([
      ['t1', 'device', 'Mine'],
      ['t2', 'pinned', undefined],
    ]);
    expect(s.find('pc', 'chat', 't1')?.place).toBe('device');
    expect(saved[0].place).toBe('device');
  });

  it('unpins and renames; an empty name goes back to the window title', async () => {
    const s = usePinsStore.getState();
    await s.pin(chat('pc', 't1', 'Taxes'), 'pinned');
    await s.pin(chat('pc', 't2'), 'pinned');
    await s.rename('pc', 'chat', 't1', '  Money  ');
    expect(pins()[0].label).toBe('Money');
    await s.rename('pc', 'chat', 't1', ' ');
    expect(pins()[0].label).toBeUndefined();
    await s.unpin('pc', 'chat', 't1');
    expect(pins().map((p) => p.ref)).toEqual(['t2']);
    expect(saved.map((p) => p.ref)).toEqual(['t2']);
  });

  it('load takes the device list, and moves pins kept in this browser to their device once', async () => {
    saved = [{ ...chat('pc', 't9'), place: 'pinned' }];
    localStorage.setItem('octo.pins', JSON.stringify(['lin/l1', 'pc/t9', 'bad']));
    await usePinsStore.getState().load();
    expect(pins().map((p) => [p.device_id, p.ref, p.place])).toEqual([
      ['pc', 't9', 'pinned'],
      ['lin', 'l1', 'device'],
    ]);
    expect(saved).toEqual(pins());
    expect(localStorage.getItem('octo.pins')).toBeNull();
  });

  it('a failed save puts the list back as the device has it and says so', async () => {
    const s = usePinsStore.getState();
    await s.pin(chat('pc', 't1'), 'pinned');
    f.mockImplementation(async (_url: string, init?: RequestInit) =>
      init?.method === 'PUT' ? new Response('{"error":"disk full"}', { status: 500 }) : new Response(JSON.stringify(saved)),
    );
    await s.pin(chat('pc', 't2'), 'pinned');
    expect(pins().map((p) => p.ref)).toEqual(['t1']);
    expect(usePinsStore.getState().error).toBe('disk full');
  });

  it('two changes made while a save is on its way both stay', async () => {
    const s = usePinsStore.getState();
    await s.load();
    let open!: () => void;
    gate = new Promise((r) => (open = r));
    const a = s.pin(chat('pc', 'a'), 'pinned');
    const b = s.pin(chat('pc', 'b'), 'pinned');
    expect(pins().map((p) => p.ref)).toEqual(['a', 'b']);
    open();
    await Promise.all([a, b]);
    expect(pins().map((p) => p.ref)).toEqual(['a', 'b']);
    expect(saved.map((p) => p.ref)).toEqual(['a', 'b']);
  });

  it('a change made before the list is loaded is applied to the device list, never over it', async () => {
    saved = [{ ...chat('pc', 'old'), place: 'pinned' }];
    rev = 4;
    await usePinsStore.getState().pin(chat('pc', 'new'), 'pinned');
    expect(saved.map((p) => p.ref)).toEqual(['old', 'new']);
    expect(pins().map((p) => p.ref)).toEqual(['old', 'new']);
  });

  it('when the list cannot be loaded nothing is saved over it, and it says so', async () => {
    saved = [{ ...chat('pc', 'old'), place: 'pinned' }];
    f.mockImplementation(async (url: string, init?: RequestInit) =>
      init?.method === 'PUT' ? device(url, init) : new Response('{"error":"starting"}', { status: 503 }),
    );
    await usePinsStore.getState().load();
    await usePinsStore.getState().pin(chat('pc', 'new'), 'pinned');
    expect(puts()).toHaveLength(0);
    expect(saved.map((p) => p.ref)).toEqual(['old']);
    expect(usePinsStore.getState().error).toBe('starting');

    f.mockImplementation(device);
    await usePinsStore.getState().pin(chat('pc', 'new'), 'pinned');
    expect(saved.map((p) => p.ref)).toEqual(['old', 'new']);
    expect(usePinsStore.getState().error).toBeNull();
  });

  it('a change from another window in between is kept: the save is redone on the fresh list', async () => {
    const s = usePinsStore.getState();
    await s.load();
    // Another window pins a chat.
    saved = [{ ...chat('pc', 'other'), place: 'pinned' }];
    rev += 1;
    await s.pin(chat('pc', 'mine'), 'device');
    expect(saved.map((p) => p.ref)).toEqual(['other', 'mine']);
    expect(pins().map((p) => p.ref)).toEqual(['other', 'mine']);
    expect(usePinsStore.getState().error).toBeNull();
  });

  it('a pin another window moved already is not lost when this one moves it too', async () => {
    const s = usePinsStore.getState();
    const [old, renamed] = [terminalWindow('me', 'h1', 'Terminal 1'), terminalWindow('me', 'h1', 'build')];
    await s.pin(old, 'pinned');
    saved = [{ ...renamed, place: 'pinned' }];
    rev += 1;
    await s.move(old, renamed);
    expect(saved).toEqual([{ ...renamed, place: 'pinned' }]);
    expect(pins()).toEqual(saved);
  });

  it('bad or extra browser pins are skipped and the device list is still shown', async () => {
    saved = [{ ...chat('pc', 'keep'), place: 'pinned' }];
    const many = Array.from({ length: 250 }, (_, i) => `lin/t${i}`);
    localStorage.setItem('octo.pins', JSON.stringify(['bad id/x', `pc/${'r'.repeat(300)}`, ...many]));
    await usePinsStore.getState().load();
    expect(saved).toHaveLength(200);
    expect(saved[0].ref).toBe('keep');
    expect(saved.every((p) => p.device_id !== 'bad id' && p.ref.length <= 256)).toBe(true);
    expect(localStorage.getItem('octo.pins')).toBeNull();
  });

  it('a refused migration still shows the device list and forgets the browser pins', async () => {
    saved = [{ ...chat('pc', 'keep'), place: 'pinned' }];
    localStorage.setItem('octo.pins', JSON.stringify(['lin/l1']));
    f.mockImplementation(async (url: string, init?: RequestInit) =>
      init?.method === 'PUT' ? new Response('{"error":"no"}', { status: 400 }) : device(url, init),
    );
    await usePinsStore.getState().load();
    expect(pins().map((p) => p.ref)).toEqual(['keep']);
    expect(localStorage.getItem('octo.pins')).toBeNull();
  });

  it('forgetDevice drops the pins of a device that left', async () => {
    const s = usePinsStore.getState();
    await s.pin(chat('pc', 't1'), 'pinned');
    await s.pin(chat('gone', 't2'), 'device');
    await s.forgetDevices(['pc', 'me']);
    expect(pins().map((p) => p.device_id)).toEqual(['pc']);
  });
});
