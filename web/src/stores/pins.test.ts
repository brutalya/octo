import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { usePinsStore, chatWindow } from './pins';
import type { Window as Pin } from '../api/types';

let saved: Pin[];
let f: ReturnType<typeof vi.fn>;

beforeEach(() => {
  localStorage.clear();
  saved = [];
  usePinsStore.setState({ pins: [], error: null });
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (url !== '/api/windows/pins') return new Response('nope', { status: 404 });
    if (init?.method === 'PUT') saved = JSON.parse(String(init.body)) as Pin[];
    return new Response(JSON.stringify(saved));
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

const pins = () => usePinsStore.getState().pins;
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

  it('forgetDevice drops the pins of a device that left', async () => {
    const s = usePinsStore.getState();
    await s.pin(chat('pc', 't1'), 'pinned');
    await s.pin(chat('gone', 't2'), 'device');
    await s.forgetDevices(['pc', 'me']);
    expect(pins().map((p) => p.device_id)).toEqual(['pc']);
  });
});
