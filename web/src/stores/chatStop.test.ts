import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { useChatStore } from './chat';
import { useThreadsStore } from './threads';
import type { Message } from '../api/types';

const json = (v: unknown, status = 200) =>
  new Response(JSON.stringify(v), { status, headers: { 'content-type': 'application/json' } });
const msg = (id: string, role: Message['role'], content: string): Message => ({ id, thread_id: 't1', role, content, attachments: [], created_at: 1 });
const PROMPT = msg('m1', 'user', 'one');
const REPLY = msg('m2', 'assistant', 'Half a rep');
const BUSY = 'a run is already in progress for this thread';

/** A device whose run stores its partial reply only when the test says so (`stored`, `running`). */
function device() {
  const d = {
    running: true,
    stored: [PROMPT] as Message[],
    /** What the next posts do; the last one repeats. */
    posts: [] as ((signal: AbortSignal) => Promise<Response>)[],
    /** Holds back the next answer to GET /messages. */
    holdMessages: null as Promise<void> | null,
    holdRun: null as Promise<void> | null,
    runAsked: 0,
    cut: () => {},
  };
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    if (url.endsWith('/messages') && init?.method === 'POST') {
      const post = d.posts.length > 1 ? d.posts.shift() : d.posts[0];
      if (post && init.signal) return post(init.signal);
    }
    if (url.endsWith('/cancel')) return new Response(null, { status: 204 });
    if (url.endsWith('/run')) {
      d.runAsked++;
      const running = d.running;
      if (d.holdRun) await d.holdRun;
      return json({ running: d.holdRun ? d.running : running });
    }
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

const streams = (d: ReturnType<typeof device>, text: string) => async (signal: AbortSignal) => {
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      c.enqueue(new TextEncoder().encode(`data: ${JSON.stringify({ type: 'text_delta', text })}\n\n`));
      signal.addEventListener('abort', () => c.error(new DOMException('aborted', 'AbortError')));
      d.cut = () => c.close();
    },
  });
  return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
};
const refuses = async () => json({ error: BUSY }, 409);
const neverAnswers = (signal: AbortSignal) =>
  new Promise<Response>((_, reject) => signal.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError'))));

const chat = () => useChatStore.getState();
const shown = () => (chat().messages['t1'] ?? []).map((m) => m.content);
const gate = () => {
  let open: () => void = () => {};
  const wait = new Promise<void>((r) => (open = r));
  return { wait, open };
};

/** Sends 'one', waits for its text and stops it; the device has not stored the reply yet. */
async function stopped(d: ReturnType<typeof device>) {
  d.posts.push(streams(d, 'Half a rep'));
  const p = chat().send('t1', 'one');
  await vi.waitFor(() => expect(chat().streaming['t1']?.text).toBe('Half a rep'));
  await chat().stop('t1');
  return p;
}

beforeEach(() => {
  chat().reset();
  useChatStore.setState({ messages: {}, streaming: {}, approvals: {} });
  useThreadsStore.setState({ threads: [], providers: [], activeId: 't1' });
});
afterEach(() => chat().reset());

describe('after Stop, until the device has stored the partial reply (#140)', () => {
  it('a message sent while the history is still loading stays', async () => {
    const d = device();
    const slow = gate();
    d.holdMessages = slow.wait;
    const first = stopped(d);
    await vi.waitFor(() => expect(shown()).toEqual(['one', 'Half a rep']));
    d.posts = [streams(d, 'second')];
    const second = chat().send('t1', 'two');
    await vi.waitFor(() => expect(chat().streaming['t1']?.text).toBe('second'));
    slow.open();
    await first;
    expect(shown()).toEqual(['one', 'Half a rep', 'two']);
    await chat().stop('t1');
    await second;
  });

  it('a refused message does not end the wait for a reply this client never saw', async () => {
    const d = device();
    useChatStore.setState({ messages: { t1: [PROMPT] } });
    const p = chat().resume('t1');
    await vi.waitFor(() => expect(chat().streaming['t1']).toBeDefined());
    await chat().stop('t1');
    await p;
    d.posts = [refuses];
    expect(await chat().send('t1', 'two')).toBe(false);
    d.running = false;
    d.stored = [PROMPT, REPLY];
    await vi.waitFor(() => expect(chat().messages['t1'].map((m) => m.role)).toEqual(['user', 'assistant', 'error']));
  });

  it('opening the thread again keeps it', async () => {
    const d = device();
    await stopped(d);
    await chat().load('t1');
    expect(shown()).toEqual(['one', 'Half a rep']);
    d.running = false;
    d.stored = [PROMPT, REPLY];
    await vi.waitFor(() => expect(chat().messages['t1']).toEqual([PROMPT, REPLY]));
  });

  it('is shown once when the run ends while the stop is on its way', async () => {
    const d = device();
    d.posts = [streams(d, 'Half a rep')];
    const p = chat().send('t1', 'one');
    await vi.waitFor(() => expect(chat().streaming['t1']?.text).toBe('Half a rep'));
    const late = gate();
    const slow = gate();
    d.holdRun = late.wait;
    d.holdMessages = slow.wait;
    d.cut();
    await vi.waitFor(() => expect(d.runAsked).toBe(1));
    await chat().stop('t1');
    d.running = false;
    d.stored = [PROMPT, REPLY];
    late.open();
    await vi.waitFor(() => expect(chat().streaming['t1']).toBeUndefined());
    expect(shown()).toEqual(['one', 'Half a rep']);
    slow.open();
    await p;
  });

  it('stays when the next message is stopped before the device answered it', async () => {
    const d = device();
    await stopped(d);
    d.posts = [neverAnswers];
    const second = chat().send('t1', 'two');
    await chat().stop('t1');
    await second;
    expect(shown()).toEqual(['one', 'Half a rep']);
  });

  it('is not added again below a later message', async () => {
    const d = device();
    await stopped(d);
    const next = msg('m3', 'user', 'two');
    d.stored = [PROMPT, REPLY, next];
    d.posts = [neverAnswers];
    const second = chat().send('t1', 'two');
    await chat().stop('t1');
    await second;
    expect(chat().messages['t1']).toEqual([PROMPT, REPLY, next]);
  });
});
