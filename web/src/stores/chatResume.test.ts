import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { useChatStore } from './chat';
import { useThreadsStore } from './threads';
import { useNodesStore } from './nodes';
import { setNodeBase } from '../api/client';
import type { Message, NodeInfo, Thread, PendingApproval } from '../api/types';

// #113: a client that loses the stream of a run on another device (app in the background)
// must show the reply that finished there, and call the device offline only when it is.

const enc = new TextEncoder();
const thread: Thread = {
  id: 't1', title: '', provider: 'claude', space: 'public', approval: 'confirm', model: null, effort: null, cwd: null, origin: 'octo', context: null, created_at: 1, updated_at: 1,
};
const beta: NodeInfo = { node_id: 'b', name: 'Beta', is_self: false, online: true, trust: 'full', agents: true };
const BASE = '/api/nodes/b/threads/t1';
const prompt: Message = { id: 'm1', thread_id: 't1', role: 'user', content: 'SLOW please', attachments: [], created_at: 1 };
const reply: Message = { id: 'm2', thread_id: 't1', role: 'assistant', content: 'the whole reply', attachments: [], created_at: 2 };

const json = (v: unknown, status = 200) =>
  new Response(JSON.stringify(v), { status, headers: { 'content-type': 'application/json' } });
const unreachable = () => json({ error: 'node unreachable' }, 502);

/** A stream that sends `frames` and then stays open; `cut` breaks it like a lost connection. */
function openStream(...frames: object[]) {
  let ctl: ReadableStreamDefaultController<Uint8Array> | null = null;
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      ctl = c;
      for (const f of frames) c.enqueue(enc.encode(`data: ${JSON.stringify(f)}\n\n`));
    },
  });
  return {
    /** Like a real fetch, aborting the request's signal errors the body. */
    response: (signal?: AbortSignal | null) => {
      signal?.addEventListener('abort', () => ctl?.error(new DOMException('aborted', 'AbortError')));
      return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
    },
    cut: () => ctl?.error(new TypeError('network error')),
  };
}

interface Device {
  /** Answers of GET .../run, one per call; the last one repeats. */
  run: (() => Response)[];
  stored: Message[];
  stream: (signal?: AbortSignal | null) => Response;
  approvals?: () => PendingApproval[];
}

function device(d: Device) {
  const calls: string[] = [];
  let runCalls = 0;
  const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
    const method = init?.method ?? 'GET';
    calls.push(`${method} ${url}`);
    if (url === `${BASE}/messages` && method === 'POST') return d.stream(init?.signal);
    if (url === `${BASE}/run`) return d.run[Math.min(runCalls++, d.run.length - 1)]();
    if (url === `${BASE}/messages`) return json(d.stored);
    if (url === `${BASE}/cancel`) return new Response(null, { status: 204 });
    if (url === `${BASE}/approvals`) return json(d.approvals?.() ?? []);
    return json([thread]);
  });
  vi.stubGlobal('fetch', fetchMock);
  return { calls, runCalls: () => calls.filter((c) => c === `GET ${BASE}/run`).length };
}

function setVisible(visible: boolean) {
  Object.defineProperty(document, 'visibilityState', { configurable: true, get: () => (visible ? 'visible' : 'hidden') });
  document.dispatchEvent(new Event('visibilitychange'));
}

const msgs = () => useChatStore.getState().messages['t1'] ?? [];
const errors = () => msgs().filter((m) => m.role === 'error');

beforeEach(() => {
  useChatStore.getState().reset();
  useThreadsStore.setState({ threads: [thread], providers: [], activeId: 't1' });
  useNodesStore.setState({ nodes: [beta], selectedId: 'b' });
  setNodeBase('b');
});

afterEach(() => {
  useChatStore.getState().reset();
  setNodeBase(null);
  setVisible(true);
  vi.useRealTimers();
});

describe('a remote run whose stream is lost (#113)', () => {
  it('a broken stream while the run goes on shows the stored reply when it ends, not offline', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    console.log('[Step 1/4] a run on Beta streams part of its reply');
    const s = openStream({ type: 'session', id: 's' }, { type: 'text_delta', text: 'the who' });
    const dev = device({ run: [() => json({ running: true }), () => json({ running: false })], stored: [prompt, reply], stream: s.response });
    const p = useChatStore.getState().send('t1', 'SLOW please');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('the who'));
    console.log('[Step 2/4] the connection to the client breaks (app in the background)');
    s.cut();
    await vi.waitFor(() => expect(dev.runCalls()).toBe(1));
    console.log('[Step 3/4] the device still runs it: the chat keeps showing a run, no error');
    expect(useChatStore.getState().streaming['t1']).toBeDefined();
    expect(errors()).toEqual([]);
    await vi.advanceTimersByTimeAsync(5000);
    await p;
    console.log('[Step 4/4] the run ended on Beta: its stored reply shows');
    expect(msgs()).toEqual([prompt, reply]);
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
  });

  it('a "node unreachable" stream end while the device still answers is not shown as offline', async () => {
    const s = openStream({ type: 'session', id: 's' }, { type: 'error', message: 'node unreachable' });
    device({ run: [() => json({ running: false })], stored: [prompt, reply], stream: s.response });
    await useChatStore.getState().send('t1', 'SLOW please');
    expect(errors()).toEqual([]);
    expect(msgs()).toEqual([prompt, reply]);
  });

  it('a device that really is offline is shown offline after a fresh check', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const s = openStream({ type: 'session', id: 's' }, { type: 'error', message: 'node unreachable' });
    const dev = device({ run: [unreachable], stored: [prompt], stream: s.response });
    const p = useChatStore.getState().send('t1', 'SLOW please');
    await vi.advanceTimersByTimeAsync(5000);
    await p;
    expect(dev.runCalls()).toBeGreaterThanOrEqual(1);
    expect(errors().map((m) => m.content)).toEqual(['Beta is offline']);
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
  });

  it('one failed check is enough when the device list already shows the device offline', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const s = openStream({ type: 'session', id: 's' }, { type: 'error', message: 'node unreachable' });
    const dev = device({ run: [unreachable], stored: [prompt], stream: s.response });
    useNodesStore.setState({ nodes: [{ ...beta, online: false }] });
    await useChatStore.getState().send('t1', 'SLOW please');
    expect(dev.runCalls()).toBe(1);
    expect(errors().map((m) => m.content)).toEqual(['Beta is offline']);
  });

  it('checks that time out (the tunnel still dialing a stopped device) also say the device is offline', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const s = openStream({ type: 'session', id: 's' });
    const hang = new Promise<Response>(() => {});
    const dev = device({ run: [() => hang as unknown as Response], stored: [prompt], stream: s.response });
    // Like a real fetch, the request's timeout signal rejects it with its reason.
    const inner = globalThis.fetch;
    vi.stubGlobal('fetch', vi.fn((url: string, init?: RequestInit) =>
      url.endsWith('/run')
        ? new Promise<Response>((_, reject) => {
            void inner(url, init);
            init?.signal?.addEventListener('abort', () => reject(init.signal?.reason));
          })
        : inner(url, init),
    ));
    const p = useChatStore.getState().send('t1', 'SLOW please');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
    s.cut();
    await vi.advanceTimersByTimeAsync(30_000);
    await p;
    expect(dev.runCalls()).toBe(2);
    expect(errors().map((m) => m.content)).toEqual(['Beta is offline']);
  });

  it('the offline error clears once the device answers again, with the reply that finished there', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    console.log('[Step 1/3] Beta is unreachable when the stream ends');
    const s = openStream({ type: 'session', id: 's' }, { type: 'error', message: 'node unreachable' });
    device({ run: [unreachable], stored: [prompt], stream: s.response });
    const p = useChatStore.getState().send('t1', 'SLOW please');
    await vi.advanceTimersByTimeAsync(5000);
    await p;
    expect(errors()).toHaveLength(1);
    console.log('[Step 2/3] Beta is back; the run had finished there');
    device({ run: [() => json({ running: false })], stored: [prompt, reply], stream: s.response });
    await useChatStore.getState().resume('t1');
    console.log('[Step 3/3] the error is gone and the reply shows');
    expect(msgs()).toEqual([prompt, reply]);
  });

  it('nothing is concluded while the page is hidden; the check runs once it is shown again', async () => {
    console.log('[Step 1/3] the stream breaks while the app is in the background');
    const s = openStream({ type: 'session', id: 's' });
    const dev = device({ run: [() => json({ running: false })], stored: [prompt, reply], stream: s.response });
    const p = useChatStore.getState().send('t1', 'SLOW please');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
    setVisible(false);
    s.cut();
    await new Promise((r) => setTimeout(r, 50));
    console.log('[Step 2/3] hidden: no check, no error, still shown as running');
    expect(dev.runCalls()).toBe(0);
    expect(errors()).toEqual([]);
    expect(useChatStore.getState().streaming['t1']).toBeDefined();
    console.log('[Step 3/3] shown again: the device is asked and the stored reply shows');
    setVisible(true);
    await p;
    expect(dev.runCalls()).toBe(1);
    expect(msgs()).toEqual([prompt, reply]);
  });

  it('resume on a stream that silently died after its run ended drops it and shows the reply', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    console.log('[Step 1/3] a stream that will never deliver another byte (dead after the background)');
    const s = openStream({ type: 'session', id: 's' });
    device({ run: [() => json({ running: false })], stored: [prompt, reply], stream: s.response });
    const p = useChatStore.getState().send('t1', 'SLOW please');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
    console.log('[Step 2/3] back in front: the device says the run is over');
    await useChatStore.getState().resume('t1');
    await vi.advanceTimersByTimeAsync(5000);
    await p;
    console.log('[Step 3/3] the dead stream is dropped; the reply shows without an error');
    expect(msgs()).toEqual([prompt, reply]);
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
  });

  it('resume keeps a live stream while the run goes on', async () => {
    const s = openStream({ type: 'session', id: 's' }, { type: 'text_delta', text: 'still ' });
    device({ run: [() => json({ running: true })], stored: [prompt], stream: s.response });
    void useChatStore.getState().send('t1', 'SLOW please');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('still '));
    await useChatStore.getState().resume('t1');
    expect(useChatStore.getState().streaming['t1']?.text).toBe('still ');
    expect(errors()).toEqual([]);
  });

  it('resume on a thread whose run goes on without a stream (reopened app) follows it to the reply', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    device({ run: [() => json({ running: true }), () => json({ running: false })], stored: [prompt, reply], stream: () => unreachable() });
    useChatStore.setState({ messages: { t1: [prompt] } });
    const p = useChatStore.getState().resume('t1');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
    await vi.advanceTimersByTimeAsync(5000);
    await p;
    expect(msgs()).toEqual([prompt, reply]);
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
  });

  it('a question that a restarted device asks again replaces the old one', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const ask = (id: string) => ({ id, tool: 'Bash', summary: 'Bash: ls', detail: '{}' });
    const s = openStream({ type: 'approval', ...ask('old') });
    device({
      run: [() => json({ running: true }), () => json({ running: true }), () => json({ running: false })],
      stored: [prompt, reply],
      stream: s.response,
      approvals: () => [ask('new')],
    });
    const ids = () => (useChatStore.getState().approvals['t1'] ?? []).map((a) => a.id);
    const p = useChatStore.getState().send('t1', 'hi');
    await vi.waitFor(() => expect(ids()).toEqual(['old']));
    s.cut();
    await vi.waitFor(() => expect(ids()).toEqual(['new']));
    await vi.advanceTimersByTimeAsync(5000);
    await p;
    expect(ids()).toEqual([]);
  });

  it('a followed run shows its reply so far', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    device({
      run: [
        () => json({ running: true, text: 'one' }),
        () => json({ running: true, text: 'one two' }),
        () => json({ running: false, text: null }),
      ],
      stored: [prompt, reply],
      stream: () => unreachable(),
    });
    useChatStore.setState({ messages: { t1: [prompt] } });
    const p = useChatStore.getState().resume('t1');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('one'));
    await vi.advanceTimersByTimeAsync(2100);
    expect(useChatStore.getState().streaming['t1']?.text).toBe('one two');
    await vi.advanceTimersByTimeAsync(2100);
    await p;
    expect(msgs()).toEqual([prompt, reply]);
  });

  it('stop while following a run whose stream was lost cancels it and shows no error', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const s = openStream({ type: 'session', id: 's' });
    const dev = device({ run: [() => json({ running: true })], stored: [prompt], stream: s.response });
    const p = useChatStore.getState().send('t1', 'SLOW please');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
    s.cut();
    await vi.waitFor(() => expect(dev.runCalls()).toBe(1));
    await useChatStore.getState().stop('t1');
    await p;
    expect(dev.calls).toContain(`POST ${BASE}/cancel`);
    expect(errors()).toEqual([]);
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
  });
});
