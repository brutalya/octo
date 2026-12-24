import type { AgentEvent, TerminalEnd } from './types';

interface SseMessage {
  event: string;
  data: string;
}

/** Parse as many complete SSE messages as `buffer` holds; returns the unconsumed tail. */
export function parseSse(buffer: string): { messages: SseMessage[]; rest: string } {
  const text = buffer.replace(/\r\n/g, '\n');
  const blocks = text.split('\n\n');
  const rest = blocks.pop() ?? '';
  const messages: SseMessage[] = [];
  for (const block of blocks) {
    let event = 'message';
    const data: string[] = [];
    let hasData = false;
    for (const line of block.split('\n')) {
      if (line === '' || line.startsWith(':')) continue;
      const i = line.indexOf(':');
      const field = i === -1 ? line : line.slice(0, i);
      let value = i === -1 ? '' : line.slice(i + 1);
      if (value.startsWith(' ')) value = value.slice(1);
      if (field === 'event') event = value;
      else if (field === 'data') {
        data.push(value);
        hasData = true;
      }
    }
    if (hasData) messages.push({ event, data: data.join('\n') });
  }
  return { messages, rest };
}

const KNOWN = new Set(['session', 'text_delta', 'tool', 'approval', 'approval_done', 'usage', 'done', 'error']);

export function toAgentEvent(msg: SseMessage): AgentEvent | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(msg.data);
  } catch {
    return null;
  }
  if (typeof parsed !== 'object' || parsed === null) return null;
  const obj = parsed as Record<string, unknown>;
  const type = typeof obj.type === 'string' ? obj.type : msg.event;
  if (!KNOWN.has(type)) return null;
  return { ...obj, type } as AgentEvent;
}

/** Rejects when `p` takes longer than `ms`. */
async function within<T>(p: Promise<T>, ms: number): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const late = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new Error('no answer')), ms);
  });
  try {
    return await Promise.race([p, late]);
  } finally {
    clearTimeout(timer);
  }
}

/** The messages of an event stream; `idleMs`: it fails when nothing at all comes for that long. */
async function* readSse(body: ReadableStream<Uint8Array>, idleMs?: number): AsyncGenerator<SseMessage> {
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let buffer = '';
  let ended = false;
  try {
    for (;;) {
      const { done, value } = await (idleMs ? within(reader.read(), idleMs) : reader.read());
      if (done) {
        ended = true;
        buffer += decoder.decode();
        if (buffer.trim()) buffer += '\n\n';
      } else {
        buffer += decoder.decode(value, { stream: true });
      }
      const parsed = parseSse(buffer);
      buffer = parsed.rest;
      yield* parsed.messages;
      if (ended) break;
    }
  } finally {
    if (!ended) await reader.cancel().catch(() => {});
    reader.releaseLock();
  }
}

export async function* readAgentEvents(body: ReadableStream<Uint8Array>): AsyncGenerator<AgentEvent> {
  for await (const m of readSse(body)) {
    const e = toAgentEvent(m);
    if (e) yield e;
  }
}

/** `written`: bytes from before this reader; `at`: bytes written before `data`. */
export type TerminalEvent =
  | { type: 'start'; written: number }
  | { type: 'output'; at: number; data: Uint8Array }
  | { type: 'ended'; end: TerminalEnd }
  | { type: 'taken' };

/** The server sends something every 15 s, output or not. */
const TERMINAL_IDLE_MS = 40_000;

export async function* readTerminalEvents(body: ReadableStream<Uint8Array>): AsyncGenerator<TerminalEvent> {
  for await (const m of readSse(body, TERMINAL_IDLE_MS)) {
    if (m.event === 'start') yield { type: 'start', written: (JSON.parse(m.data) as { written: number }).written };
    else if (m.event === 'output') {
      const { at, data } = JSON.parse(m.data) as { at: number; data: string };
      yield { type: 'output', at, data: Uint8Array.from(atob(data), (c) => c.charCodeAt(0)) };
    } else if (m.event === 'ended') yield { type: 'ended', end: JSON.parse(m.data) as TerminalEnd };
    else if (m.event === 'taken') yield { type: 'taken' };
  }
}
