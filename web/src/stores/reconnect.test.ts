import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { api } from '../api/client';
import type { NodeInfo } from '../api/types';
import { TRY_MS, useNodesStore } from './nodes';

const node = (node_id: string, online: boolean, is_self = false): NodeInfo =>
  ({ node_id, name: node_id, is_self, online, trust: is_self ? null : 'full', agents: is_self ? null : true }) as NodeInfo;
let pc = true;
const me = node('me', true, true);
const load = () => useNodesStore.getState().load();
const trying = () => useNodesStore.getState().trying;

beforeEach(() => {
  vi.useFakeTimers();
  localStorage.clear();
  pc = true;
  vi.spyOn(api, 'nodes').mockImplementation(async () => [me, node('pc', pc)]);
  vi.spyOn(api, 'wake').mockResolvedValue(undefined);
  useNodesStore.setState({ nodes: [], selectedId: null });
});
afterEach(async () => {
  await vi.advanceTimersByTimeAsync(TRY_MS + 1000);
  vi.restoreAllMocks();
  vi.useRealTimers();
});

describe('trying to reach a device', () => {
  it('a device that stops answering is tried for a limited time, then left offline', async () => {
    await load();
    expect(trying()).toEqual([]);
    pc = false;
    await load();
    expect(trying()).toEqual(['pc']);
    await vi.advanceTimersByTimeAsync(TRY_MS - 100);
    await load();
    expect(trying()).toEqual(['pc']);
    await vi.advanceTimersByTimeAsync(200);
    expect(trying()).toEqual([]);
    await load();
    await load();
    expect(trying()).toEqual([]);
  });

  it('a device offline in the first list is tried too: nobody has asked it yet', async () => {
    pc = false;
    await load();
    expect(trying()).toEqual(['pc']);
  });

  it('reconnect wakes the link once, asks often for the same limited time, then stops', async () => {
    useNodesStore.setState({ nodes: [me, node('pc', false)] });
    pc = false;
    useNodesStore.getState().reconnect('pc');
    useNodesStore.getState().reconnect('pc');
    useNodesStore.getState().reconnect('pc');
    expect(trying()).toEqual(['pc']);
    expect(api.wake).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(TRY_MS + 100);
    expect(trying()).toEqual([]);
    const asked = vi.mocked(api.nodes).mock.calls.length;
    expect(asked).toBeGreaterThanOrEqual(5);
    expect(asked).toBeLessThanOrEqual(12);
    await vi.advanceTimersByTimeAsync(TRY_MS);
    expect(vi.mocked(api.nodes).mock.calls.length).toBe(asked);
  });

  it('ends as soon as the device answers', async () => {
    useNodesStore.setState({ nodes: [me, node('pc', false)] });
    pc = false;
    useNodesStore.getState().reconnect('pc');
    await vi.advanceTimersByTimeAsync(3000);
    pc = true;
    await vi.advanceTimersByTimeAsync(3000);
    expect(trying()).toEqual([]);
    expect(useNodesStore.getState().nodes[1].online).toBe(true);
    const asked = vi.mocked(api.nodes).mock.calls.length;
    await vi.advanceTimersByTimeAsync(TRY_MS);
    expect(vi.mocked(api.nodes).mock.calls.length).toBe(asked);
  });

  it('a device back without a press goes online by itself', async () => {
    pc = false;
    await load();
    await vi.advanceTimersByTimeAsync(TRY_MS + 100);
    pc = true;
    await load();
    expect(useNodesStore.getState().nodes[1].online).toBe(true);
    expect(trying()).toEqual([]);
  });

  it('a device that left the network is not tried any more', async () => {
    pc = false;
    await load();
    vi.mocked(api.nodes).mockResolvedValue([me]);
    await load();
    expect(trying()).toEqual([]);
  });

  it('does nothing for an online or unknown device', () => {
    useNodesStore.setState({ nodes: [me, node('pc', true)] });
    useNodesStore.getState().reconnect('pc');
    useNodesStore.getState().reconnect('gone');
    expect(trying()).toEqual([]);
    expect(api.wake).not.toHaveBeenCalled();
  });
});
