import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useChatStore } from './chat';
import { useThreadsStore } from './threads';
import type { Message } from '../api/types';

const json = (v: unknown) => new Response(JSON.stringify(v), { status: 200, headers: { 'content-type': 'application/json' } });
const msg = (id: string, role: Message['role'], content: string): Message => ({ id, thread_id: 't1', role, content, attachments: [], created_at: 1 });
const PROMPT = msg('m1', 'user', 'one');
const REPLY = msg('m2', 'assistant', 'Half a rep');

const gate = () => {
  let open: () => void = () => {};
  const wait = new Promise<void>((r) => (open = r));
  return { wait, open };
};

/** A device that stores the partial reply when the run ends and only then answers the cancel. */
function device() {
  const d = {
    running: true,
    stored: [PROMPT] as Message[],
    /** Holds back the end of a cancelled run. */
    ending: null as Promise<void> | null,
    /** Holds back the next answer to GET /messages. */
    holdMessages: null as Promise<void> | null,
    /** The link to the device is gone: nothing answers. */
    gone: false,
    /** Whether the stream closes with the run, before the cancel is answered (#108). */
    closesFirst: false,
    text: 'Half a rep',
    /** Drops the stream; the run goes on. */
    cut: () => close(),
  };
  let close = () => {};
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    if (d.gone) throw new TypeError('Failed to fetch');
    if (url.endsWith('/messages') && init?.method === 'POST') {
      const body = new ReadableStream<Uint8Array>({
        start(c) {
          c.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ type: 'text_delta', text: d.text })}\n\n`));
          close = () => c.close();
          init.signal?.addEventListener('abort', () => c.error(new DOMException('aborted', 'AbortError')));
        },
      });
      return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
    }
    if (url.endsWith('/cancel')) {
      if (d.ending) await d.ending;
      d.running = false;
      d.stored = [PROMPT, REPLY];
      if (d.closesFirst) {
        close();
        await new Promise((r) => setTimeout(r, 20));
      }
      return new Response(null, { status: 204 });
    }
    if (url.endsWith('/run')) return json({ running: d.running });
    if (url.endsWith('/messages')) {
      const answer = json(d.stored);
      const hold = d.holdMessages;
      d.holdMessages = null;
      if (hold) await hold;
      return answer;
    }
    return json([]);
  }));
  return d;
}

const chat = () => useChatStore.getState();
const shown = () => (chat().messages['t1'] ?? []).map((m) => m.content);
const streams = (text: string) => vi.waitFor(() => expect(chat().streaming['t1']?.text).toBe(text));

beforeEach(() => {
  chat().reset();
  useThreadsStore.setState({ threads: [], providers: [], activeId: 't1' });
});
afterEach(() => chat().reset());

describe('the partial reply of a stopped run (#140)', () => {
  for (const closesFirst of [false, true]) {
    it(`never leaves the screen (${closesFirst ? 'stream closes first' : 'cancel answers first'})`, async () => {
      const d = device();
      d.closesFirst = closesFirst;
      const end = gate();
      d.ending = end.wait;
      const sent = chat().send('t1', 'one');
      await streams('Half a rep');
      const visible: boolean[] = [];
      const off = useChatStore.subscribe((s) =>
        visible.push(s.streaming['t1']?.text === 'Half a rep' || s.messages['t1'].some((m) => m.content === 'Half a rep')),
      );
      const stop = chat().stop('t1');
      await new Promise((r) => setTimeout(r, 20));
      expect(chat().streaming['t1']).toBeDefined(); // running until the device says it ended
      end.open();
      await stop;
      await sent;
      off();
      expect(chat().messages['t1']).toEqual([PROMPT, REPLY]);
      expect(chat().streaming['t1']).toBeUndefined();
      expect(visible.length).toBeGreaterThan(0);
      expect(visible).not.toContain(false);
    });
  }

  it('stays when the device is gone, and the thread is read again once it is back', async () => {
    const d = device();
    const sent = chat().send('t1', 'one');
    await streams('Half a rep');
    d.gone = true;
    await chat().stop('t1');
    await sent;
    expect(shown()).toEqual(['one', 'Half a rep']);
    d.gone = false;
    d.running = false;
    d.stored = [PROMPT, REPLY];
    await chat().resume('t1');
    expect(chat().messages['t1']).toEqual([PROMPT, REPLY]);
  });

  it('a message sent while the history is still loading stays', async () => {
    const d = device();
    const slow = gate();
    const first = chat().send('t1', 'one');
    await streams('Half a rep');
    d.holdMessages = slow.wait;
    await chat().stop('t1');
    await vi.waitFor(() => expect(chat().streaming['t1']).toBeUndefined());
    d.text = 'second';
    const second = chat().send('t1', 'two');
    await streams('second');
    slow.open();
    await first;
    expect(shown()).toEqual(['one', 'Half a rep', 'two']);
    await chat().stop('t1');
    await second;
  });

  it('the reason of a refused message stays when the thread is read again later', async () => {
    const reason = 'OpenRouter API key is not configured';
    let gone = true;
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST')
        return new Response(JSON.stringify({ error: reason }), { status: 400, headers: { 'content-type': 'application/json' } });
      if (gone) throw new TypeError('Failed to fetch');
      if (url.endsWith('/run')) return json({ running: false });
      if (url.endsWith('/messages')) return json([PROMPT, REPLY]);
      return json([]);
    }));
    await chat().send('t1', 'two').catch(() => {});
    expect(shown()).toEqual([expect.stringContaining(reason)]);
    gone = false;
    await chat().resume('t1');
    expect(shown()).toEqual([expect.stringContaining(reason)]);
  });

  it('an old reason does not come back below a later reply', async () => {
    const reason = 'OpenRouter API key is not configured';
    let failOld: () => void = () => {};
    let posts = 0;
    let reads = 0;
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST')
        return ++posts === 1
          ? new Response(JSON.stringify({ error: reason }), { status: 400, headers: { 'content-type': 'application/json' } })
          : new Response('data: {"type":"done"}\n\n', { status: 200, headers: { 'content-type': 'text/event-stream' } });
      if (url.endsWith('/run')) return json({ running: false });
      if (url.endsWith('/messages')) {
        if (++reads === 1) await new Promise<void>((_, no) => (failOld = () => no(new TypeError('Failed to fetch'))));
        return json([PROMPT, REPLY]);
      }
      return json([]);
    }));
    const refused = chat().send('t1', 'one');
    await vi.waitFor(() => expect(reads).toBe(1));
    await chat().send('t1', 'one');
    failOld();
    await refused;
    await chat().resume('t1');
    expect(shown()).toEqual(['one', 'Half a rep']);
  });

  it('stays when the stream was lost before and the device does not answer', async () => {
    const d = device();
    const sent = chat().send('t1', 'one');
    await streams('Half a rep');
    d.cut();
    await vi.waitFor(() => expect(vi.mocked(fetch).mock.calls.some(([u]) => String(u).endsWith('/run'))).toBe(true));
    await new Promise((r) => setTimeout(r, 20)); // the answer is in, the next question waits its turn
    d.gone = true;
    await chat().stop('t1');
    await sent;
    expect(shown()).toEqual(['one', 'Half a rep']);
  });
});
