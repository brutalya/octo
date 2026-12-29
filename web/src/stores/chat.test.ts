import { describe, it, expect, vi, beforeEach } from 'vitest';
import { useChatStore } from './chat';
import { useThreadsStore } from './threads';
import { setNodeBase } from '../api/client';
import type { Message, Thread } from '../api/types';

function sse(...events: object[]): Response {
  const enc = new TextEncoder();
  const body = new ReadableStream<Uint8Array>({
    start(c) {
      for (const e of events) c.enqueue(enc.encode(`data: ${JSON.stringify(e)}\n\n`));
      c.close();
    },
  });
  return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
}

const json = (v: unknown, status = 200) =>
  new Response(JSON.stringify(v), { status, headers: { 'content-type': 'application/json' } });

const thread: Thread = {
  id: 't1', title: '', provider: 'claude', space: 'public', approval: 'confirm', model: null, effort: null, cwd: null, origin: 'octo', context: null, created_at: 1, updated_at: 1,
};

beforeEach(() => {
  useChatStore.setState({ messages: {}, streaming: {} });
  useThreadsStore.setState({ threads: [thread], providers: [], activeId: 't1' });
});

describe('chat store', () => {
  it('send streams deltas then persists assistant message', async () => {
    const fetchMock = vi.fn(async (...args: [string, RequestInit?]) => {
      const url = args[0];
      if (url.endsWith('/messages') ) {
        return sse(
          { type: 'session', id: 's' },
          { type: 'text_delta', text: 'Hel' },
          { type: 'text_delta', text: 'lo' },
          { type: 'done' },
        );
      }
      return json([thread]); // threads refresh
    });
    vi.stubGlobal('fetch', fetchMock);

    await useChatStore.getState().send('t1', 'hi');

    const msgs = useChatStore.getState().messages['t1'];
    expect(msgs.map((m) => [m.role, m.content])).toEqual([
      ['user', 'hi'],
      ['assistant', 'Hello'],
    ]);
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
    const call = fetchMock.mock.calls.find(([u]) => u === '/api/threads/t1/messages');
    expect(call).toBeDefined();
    expect(JSON.parse(String(call?.[1]?.body))).toEqual({ content: 'hi' });
  });

  it('exposes partial text while streaming', async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => (release = r));
    const enc = new TextEncoder();
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      if (!url.endsWith('/messages')) return json([thread]);
      const body = new ReadableStream<Uint8Array>({
        async start(c) {
          c.enqueue(enc.encode('data: {"type":"text_delta","text":"par"}\n\n'));
          await gate;
          c.enqueue(enc.encode('data: {"type":"done"}\n\n'));
          c.close();
        },
      });
      return new Response(body);
    }));
    const p = useChatStore.getState().send('t1', 'x');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('par'));
    release();
    await p;
    expect(useChatStore.getState().messages['t1'].at(-1)?.content).toBe('par');
  });

  it('keeps attachments on the optimistic user message while streaming', async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((r) => (release = r));
    const enc = new TextEncoder();
    const refs = [{ space: 'public' as const, path: 'docs/a.txt' }];
    vi.stubGlobal('fetch', vi.fn(async (url: string) => {
      if (url.endsWith('/messages')) {
        const body = new ReadableStream<Uint8Array>({
          async start(c) {
            await gate;
            c.enqueue(enc.encode('data: {"type":"done"}\n\n'));
            c.close();
          },
        });
        return new Response(body);
      }
      return json([thread]);
    }));
    const p = useChatStore.getState().send('t1', 'read it', refs);
    await vi.waitFor(() => expect(useChatStore.getState().messages['t1']).toHaveLength(1));
    expect(useChatStore.getState().messages['t1'][0].attachments).toEqual(refs);
    release();
    await p;
  });

  it('error event persists as error message', async () => {
    vi.stubGlobal('fetch', vi.fn(async (url: string) =>
      url.endsWith('/messages')
        ? sse({ type: 'text_delta', text: 'partial' }, { type: 'error', message: 'boom' })
        : json([thread]),
    ));
    await useChatStore.getState().send('t1', 'hi');
    const msgs = useChatStore.getState().messages['t1'];
    expect(msgs.at(-1)).toMatchObject({ role: 'error', content: 'boom' });
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
  });

  it('http failure becomes an error message', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('busy', { status: 409 })));
    await useChatStore.getState().send('t1', 'hi');
    expect(useChatStore.getState().messages['t1'].at(-1)?.role).toBe('error');
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
  });

  it('a send refused while the Public folder moves shows why', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (_url: string, init?: RequestInit) =>
        init?.method === 'POST' ? json({ error: 'Public folder is moving' }, 409) : json([thread]),
      ),
    );
    const ok = await useChatStore.getState().send('t1', 'hi');
    expect(ok).toBe(false);
    expect(useChatStore.getState().messages['t1'].at(-1)).toMatchObject({
      role: 'error',
      content: 'Public folder is moving',
    });
  });

  it('a send the server rejects keeps nothing but the error and resolves false', async () => {
    // [1/3] the server refuses before storing anything (e.g. unsupported attachment)
    const stored: Message[] = [];
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: string, init?: RequestInit) =>
        init?.method === 'POST'
          ? json({ error: 'blob.bin: unsupported file type' }, 415)
          : url.endsWith('/messages')
            ? json(stored)
            : json([thread]),
      ),
    );
    // [2/3] send
    const ok = await useChatStore.getState().send('t1', 'what is in this file?', [{ space: 'public', path: 'blob.bin' }]);
    // [3/3] the input gets its text back (false); no ghost user bubble, the reason stays visible
    expect(ok).toBe(false);
    const msgs = useChatStore.getState().messages['t1'];
    expect(msgs.map((m) => m.role)).toEqual(['error']);
    expect(msgs[0].content).toContain('unsupported file type');
  });

  it('stop aborts the request, posts cancel and reloads history', async () => {
    const history: Message[] = [
      { id: 'm1', thread_id: 't1', role: 'user', content: 'hi', attachments: [], created_at: 1 },
    ];
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST') {
        return new Promise<Response>((_, reject) => {
          init.signal?.addEventListener('abort', () =>
            reject(new DOMException('aborted', 'AbortError')),
          );
        });
      }
      if (url.endsWith('/cancel')) return new Response(null, { status: 204 });
      if (url.endsWith('/messages')) return json(history);
      return json([thread]);
    });
    vi.stubGlobal('fetch', fetchMock);

    const p = useChatStore.getState().send('t1', 'hi');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
    await useChatStore.getState().stop('t1');
    await p;

    expect(fetchMock.mock.calls.some(([u]) => u === '/api/threads/t1/cancel')).toBe(true);
    expect(useChatStore.getState().streaming['t1']).toBeUndefined();
    expect(useChatStore.getState().messages['t1']).toEqual(history);
  });

  it('reloads history after a finished send so local ids are replaced', async () => {
    const saved: Message[] = [
      { id: 'srv1', thread_id: 't1', role: 'user', content: 'hi', attachments: [], created_at: 1 },
      { id: 'srv2', thread_id: 't1', role: 'assistant', content: 'yo', attachments: [], created_at: 2 },
    ];
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST') return sse({ type: 'text_delta', text: 'yo' }, { type: 'done' });
      if (url.endsWith('/messages')) return json(saved);
      return json([thread]);
    }));
    await useChatStore.getState().send('t1', 'hi');
    expect(useChatStore.getState().messages['t1']).toEqual(saved);
  });

  it('a stream that ends without done shows an error', async () => {
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) =>
      url.endsWith('/messages') && init?.method === 'POST'
        ? sse({ type: 'text_delta', text: 'half' })
        : new Response('bad', { status: 500 }),
    ));
    await useChatStore.getState().send('t1', 'hi');
    expect(useChatStore.getState().messages['t1'].at(-1)?.role).toBe('error');
  });

  it('stop posts cancel before aborting the fetch', async () => {
    const order: string[] = [];
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST') {
        return new Promise<Response>((_, reject) => {
          init.signal?.addEventListener('abort', () => {
            order.push('abort');
            reject(new DOMException('aborted', 'AbortError'));
          });
        });
      }
      if (url.endsWith('/cancel')) {
        order.push('cancel');
        return new Response(null, { status: 204 });
      }
      return json([]);
    }));
    const p = useChatStore.getState().send('t1', 'hi');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
    await useChatStore.getState().stop('t1');
    await p;
    expect(order).toEqual(['cancel', 'abort']);
  });

  it('a stop whose stream closes before the cancel answers ends as cancelled, not as an error (#108)', async () => {
    console.log('[Step 1/3] a run on another device streams its session event and stays open');
    setNodeBase('b');
    const enc = new TextEncoder();
    let closeStream: () => void = () => {};
    let answerCancel: () => void = () => {};
    const history: Message[] = [
      { id: 'm1', thread_id: 't1', role: 'user', content: 'SLOW please', attachments: [], created_at: 1 },
    ];
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url === '/api/nodes/b/threads/t1/messages' && init?.method === 'POST') {
        const body = new ReadableStream<Uint8Array>({
          start(c) {
            c.enqueue(enc.encode('event: session\ndata: {"type":"session","id":"s"}\n\n'));
            closeStream = () => c.close();
          },
        });
        return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      if (url === '/api/nodes/b/threads/t1/cancel') {
        // The device kills the run and the tunneled stream closes before the 204 reaches the UI.
        closeStream();
        return new Promise<Response>((r) => (answerCancel = () => r(new Response(null, { status: 204 }))));
      }
      if (url === '/api/nodes/b/threads/t1/messages') return json(history);
      return json([thread]);
    }));
    try {
      const p = useChatStore.getState().send('t1', 'SLOW please');
      await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']).toBeDefined());
      console.log('[Step 2/3] the user stops; the stream ends while the cancel is in flight');
      const stopped = useChatStore.getState().stop('t1');
      await p;
      answerCancel();
      await stopped;
      console.log('[Step 3/3] no error is shown; history is the stored prompt');
      const msgs = useChatStore.getState().messages['t1'];
      expect(msgs.some((m) => m.role === 'error')).toBe(false);
      expect(msgs).toEqual(history);
      expect(useChatStore.getState().streaming['t1']).toBeUndefined();
    } finally {
      setNodeBase(null);
    }
  });

  it('keeps the partial reply after Stop until the device has saved it (#140)', async () => {
    const prompt: Message = { id: 'm1', thread_id: 't1', role: 'user', content: 'hi', attachments: [], created_at: 1 };
    const partial: Message = { id: 'm2', thread_id: 't1', role: 'assistant', content: 'Half a rep', attachments: [], created_at: 2 };
    const enc = new TextEncoder();
    let saved = false;
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST') {
        const body = new ReadableStream<Uint8Array>({
          start(c) {
            c.enqueue(enc.encode('data: {"type":"text_delta","text":"Half a rep"}\n\n'));
            init.signal?.addEventListener('abort', () => c.error(new DOMException('aborted', 'AbortError')));
          },
        });
        return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      if (url.endsWith('/cancel')) return new Response(null, { status: 204 });
      if (url.endsWith('/run')) return json({ running: !saved });
      if (url.endsWith('/messages')) return json(saved ? [prompt, partial] : [prompt]);
      return json([thread]);
    }));
    const p = useChatStore.getState().send('t1', 'hi');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('Half a rep'));
    // What the feed shows, at every change from the stop on.
    const shown: boolean[] = [];
    const off = useChatStore.subscribe((s) =>
      shown.push(s.streaming['t1']?.text === 'Half a rep' || s.messages['t1'].some((m) => m.content === 'Half a rep')),
    );
    try {
      await useChatStore.getState().stop('t1');
      await p;
      expect(useChatStore.getState().messages['t1'].map((m) => m.content)).toEqual(['hi', 'Half a rep']);
      saved = true;
      await vi.waitFor(() => expect(useChatStore.getState().messages['t1']).toEqual([prompt, partial]));
    } finally {
      off();
    }
    expect(shown).not.toContain(false);
  });

  it('a new message sent right after Stop is not wiped by the late reload', async () => {
    const enc = new TextEncoder();
    let posts = 0;
    let running = true;
    let runAsked = 0;
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST') {
        const text = ++posts === 1 ? 'first' : 'second';
        const body = new ReadableStream<Uint8Array>({
          start(c) {
            c.enqueue(enc.encode(`data: {"type":"text_delta","text":"${text}"}\n\n`));
            init.signal?.addEventListener('abort', () => c.error(new DOMException('aborted', 'AbortError')));
          },
        });
        return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      if (url.endsWith('/cancel')) return new Response(null, { status: 204 });
      if (url.endsWith('/run')) {
        runAsked++;
        return json({ running });
      }
      if (url.endsWith('/messages')) return json([]);
      return json([thread]);
    }));
    const p = useChatStore.getState().send('t1', 'one');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('first'));
    await useChatStore.getState().stop('t1');
    await p;
    await vi.waitFor(() => expect(runAsked).toBeGreaterThan(0));
    const second = useChatStore.getState().send('t1', 'two');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('second'));
    running = false;
    await new Promise((r) => setTimeout(r, 600));
    expect(useChatStore.getState().messages['t1'].map((m) => m.content)).toContain('two');
    await useChatStore.getState().stop('t1');
    await second;
  });

  it('a send refused right after Stop keeps the partial reply and the reason (#140)', async () => {
    const prompt: Message = { id: 'm1', thread_id: 't1', role: 'user', content: 'one', attachments: [], created_at: 1 };
    const partial: Message = { id: 'm2', thread_id: 't1', role: 'assistant', content: 'Half a rep', attachments: [], created_at: 2 };
    const enc = new TextEncoder();
    let saved = false;
    let posts = 0;
    vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
      if (url.endsWith('/messages') && init?.method === 'POST') {
        if (++posts > 1) return json({ error: 'a run is already in progress for this thread' }, 409);
        const body = new ReadableStream<Uint8Array>({
          start(c) {
            c.enqueue(enc.encode('data: {"type":"text_delta","text":"Half a rep"}\n\n'));
            init.signal?.addEventListener('abort', () => c.error(new DOMException('aborted', 'AbortError')));
          },
        });
        return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      if (url.endsWith('/cancel')) return new Response(null, { status: 204 });
      if (url.endsWith('/run')) return json({ running: !saved });
      if (url.endsWith('/messages')) return json(saved ? [prompt, partial] : [prompt]);
      return json([thread]);
    }));
    const roles = () => useChatStore.getState().messages['t1'].map((m) => m.role);
    const p = useChatStore.getState().send('t1', 'one');
    await vi.waitFor(() => expect(useChatStore.getState().streaming['t1']?.text).toBe('Half a rep'));
    await useChatStore.getState().stop('t1');
    await p;
    expect(await useChatStore.getState().send('t1', 'two')).toBe(false);
    expect(await useChatStore.getState().send('t1', 'two')).toBe(false);
    expect(roles()).toEqual(['user', 'assistant', 'error']);
    saved = true;
    await vi.waitFor(() => expect(useChatStore.getState().messages['t1'][1]).toEqual(partial));
    expect(roles()).toEqual(['user', 'assistant', 'error']);
  });

  it('load fetches messages for a thread', async () => {
    const m: Message = { id: 'm', thread_id: 't1', role: 'assistant', content: 'yo', attachments: [], created_at: 2 };
    vi.stubGlobal('fetch', vi.fn(async () => json([m])));
    await useChatStore.getState().load('t1');
    expect(useChatStore.getState().messages['t1']).toEqual([m]);
  });
});

describe('chat store: a send that starts while the thread loads', () => {
  it('keeps the sent message and the approval card the stream brought', async () => {
    const enc = new TextEncoder();
    let finish: () => void = () => {};
    let answerLoad: () => void = () => {};
    const loaded = new Promise<void>((r) => (answerLoad = r));
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url === '/api/threads/t1/messages' && init?.method === 'POST') {
        const body = new ReadableStream<Uint8Array>({
          start(c) {
            c.enqueue(enc.encode(`data: ${JSON.stringify({ type: 'approval', id: 'a1', tool: 'run_command', summary: 'ls', detail: null })}\n\n`));
            finish = () => c.close();
          },
        });
        return new Response(body, { status: 200, headers: { 'content-type': 'text/event-stream' } });
      }
      if (url === '/api/threads/t1/messages' || url === '/api/threads/t1/approvals') {
        await loaded;
        return json([]);
      }
      return json([thread]);
    });
    vi.stubGlobal('fetch', fetchMock);

    const st = useChatStore.getState();
    const loading = Promise.all([st.load('t1'), st.loadApprovals('t1')]);
    const sending = st.send('t1', 'ASK');
    await vi.waitFor(() => expect(useChatStore.getState().approvals['t1']?.map((a) => a.id)).toEqual(['a1']));
    answerLoad();
    await loading;

    const s = useChatStore.getState();
    expect(s.messages['t1']?.map((m) => [m.role, m.content])).toEqual([['user', 'ASK']]);
    expect(s.approvals['t1']?.map((a) => a.id)).toEqual(['a1']);
    finish();
    await sending;
  });
});

describe('threads store', () => {
  it('create adds thread on top and activates it', async () => {
    const created: Thread = { ...thread, id: 't2', provider: 'antigravity' };
    const fetchMock = vi.fn(async () => json(created));
    vi.stubGlobal('fetch', fetchMock);
    await useThreadsStore.getState().create('antigravity', 'public', 'confirm');
    const s = useThreadsStore.getState();
    expect(s.threads.map((t) => t.id)).toEqual(['t2', 't1']);
    expect(s.activeId).toBe('t2');
    expect(JSON.parse(String((fetchMock.mock.calls[0] as unknown as [string, RequestInit])[1].body)))
      .toEqual({ provider: 'antigravity', space: 'public', approval: 'confirm' });
  });

  it('remove deletes and clears active', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(null, { status: 204 })));
    await useThreadsStore.getState().remove('t1');
    expect(useThreadsStore.getState().threads).toEqual([]);
    expect(useThreadsStore.getState().activeId).toBeNull();
  });

  it('loadProviders keeps only installed', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => json([
      { kind: 'claude', installed: true, version: '1', is_local: false },
      { kind: 'antigravity', installed: false, version: null, is_local: false },
    ])));
    await useThreadsStore.getState().loadProviders();
    expect(useThreadsStore.getState().providers.map((p) => p.kind)).toEqual(['claude']);
  });

});

describe('context use', () => {
  const stale = { ...thread, context: { used: 100, limit: 200_000 } };
  /** Context use of t1 in every store update during a turn. */
  async function turn(...events: object[]) {
    vi.stubGlobal('fetch', vi.fn(async (url: string) =>
      // the refresh after the turn answers with what the thread had before
      url.endsWith('/messages') ? sse(...events) : json([stale]),
    ));
    const seen: unknown[] = [];
    const off = useThreadsStore.subscribe((s) => seen.push(s.threads.find((t) => t.id === 't1')?.context));
    await useChatStore.getState().send('t1', 'hi');
    off();
    return seen;
  }

  it('a report without a limit keeps the known one', async () => {
    useThreadsStore.setState({ threads: [stale] });
    const seen = await turn({ type: 'text_delta', text: 'ok' }, { type: 'usage', used: 18_125, limit: null }, { type: 'done' });
    expect(seen).toContainEqual({ used: 18_125, limit: 200_000 });
  });

  it('a report with a limit takes it', async () => {
    const seen = await turn({ type: 'usage', used: 42, limit: 8192 }, { type: 'done' });
    expect(seen).toContainEqual({ used: 42, limit: 8192 });
  });
});
