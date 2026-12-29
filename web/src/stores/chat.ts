import { create } from 'zustand';
import { ApiError, api, currentNodeId, nodeGeneration } from '../api/client';
import { friendlyError, isRefusal } from '../lib/deviceError';
import { useNodesStore } from './nodes';
import type { AttachmentRef, Message, PendingApproval } from '../api/types';
import { useThreadsStore } from './threads';

interface Streaming {
  text: string;
  tool: string | null;
}

interface ChatState {
  messages: Record<string, Message[]>;
  streaming: Record<string, Streaming | undefined>;
  /** Open approval requests per thread. */
  approvals: Record<string, PendingApproval[]>;
  loadApprovals: (threadId: string) => Promise<void>;
  resolveApproval: (threadId: string, id: string, allow: boolean) => Promise<void>;
  load: (threadId: string) => Promise<void>;
  /** Resolves false when the message was not accepted (nothing was appended). */
  send: (threadId: string, content: string, attachments?: AttachmentRef[]) => Promise<boolean>;
  stop: (threadId: string) => Promise<void>;
  /**
   * Back in front, or the device is back: catch up with the thread's run. An open stream is
   * kept while its run goes on and dropped once the run has ended; a run without a stream is
   * followed until it ends; a reply missed while the device was unreachable is fetched.
   */
  resume: (threadId: string) => Promise<void>;
  /** Abort every running stream and forget all chat state (node switch). */
  reset: () => void;
}

/** How often a run whose stream was lost is asked about until it ends. */
const FOLLOW_EVERY_MS = 2000;
/** A device that did not answer is asked once more this much later before it counts as offline. */
const RECHECK_MS = 1000;
/** A stream still open this long after its run ended is dead (lost in the background). */
const DEAD_STREAM_MS = 1500;
/** After a stop the device saves the partial reply when the run ends: asked this often, this many times. */
const SETTLE_EVERY_MS = 250;
const SETTLE_TRIES = 40;
/** Abort reason of a stream given up for polling: not a stop by the user. */
const DETACH = 'detach';
/** The stream's own end said the tunnel to the device broke (not that the agent failed). */
const LINK_LOST = /^node unreachable$/i;

/** Open streams, per thread. */
const controllers = new Map<string, AbortController>();
/** Sends started per thread: a load that a send overtook must not wipe what the send shows. */
const sendCount = new Map<string, number>();
const sendsOf = (threadId: string) => sendCount.get(threadId) ?? 0;
/** Runs followed without a stream, per thread; aborted by a stop or a node switch. */
const halts = new Map<string, AbortController>();
/** Runs the user stopped: the stream may close before the cancel request answers (#108). */
const stopping = new WeakSet<AbortController>();
/** Open streams being checked against their run after a resume. */
const watching = new WeakSet<AbortController>();
/** Threads whose reply was lost to an unreachable device; fetched again on resume. */
const lost = new Set<string>();
/** Partial replies of stopped runs, per thread, until the device has stored them. */
const partials = new Map<string, Message>();
let localId = 0;

function local(
  threadId: string,
  role: Message['role'],
  content: string,
  attachments: AttachmentRef[] = [],
): Message {
  return { id: `local-${++localId}`, thread_id: threadId, role, content, attachments, created_at: Date.now() };
}

const up = () => document.visibilityState === 'visible' && navigator.onLine !== false;

/** Resolves once the page is shown and online (at once if it is), or when `signal` aborts. */
function awake(signal: AbortSignal): Promise<void> {
  if (up() || signal.aborted) return Promise.resolve();
  return new Promise((resolve) => {
    const check = () => {
      if (!up() && !signal.aborted) return;
      document.removeEventListener('visibilitychange', check);
      window.removeEventListener('online', check);
      signal.removeEventListener('abort', check);
      resolve();
    };
    document.addEventListener('visibilitychange', check);
    window.addEventListener('online', check);
    signal.addEventListener('abort', check);
  });
}

function sleep(ms: number, signal: AbortSignal): Promise<void> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve();
    const done = () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', done);
      resolve();
    };
    const timer = setTimeout(done, ms);
    signal.addEventListener('abort', done);
  });
}

/** The device (or the link to it) did not answer, as opposed to answering with an error. */
const noAnswer = (e: unknown) => !(e instanceof ApiError) || e.status === 502 || e.status === 504;

/**
 * Two checks in a row got no answer: another open device is offline, whether the tunnel said so
 * (502) or the check timed out while it was still trying to reach it.
 */
const unreachableText = (e: unknown) =>
  currentNodeId() !== null ? friendlyError(new ApiError(502, 'node unreachable')) : friendlyError(e);

type Verdict =
  | { kind: 'ended' }
  | { kind: 'unreachable'; error: unknown }
  | { kind: 'unknown' }
  | { kind: 'stopped' };

/**
 * Asks the device about the thread's run until it ends. Waits while the page is hidden or
 * offline, so a client that is away never calls the device offline; a device counts as
 * unreachable only when two checks in a row get no answer.
 */
async function follow(threadId: string, halt: AbortSignal, live: () => boolean, checked = false): Promise<Verdict> {
  // Just asked and still running: the next question waits its turn.
  if (checked) await sleep(FOLLOW_EVERY_MS, halt);
  let missed = false;
  for (;;) {
    await awake(halt);
    if (halt.aborted || !live()) return { kind: 'stopped' };
    try {
      const { running } = await api.runState(threadId);
      if (!running) return { kind: 'ended' };
      missed = false;
      await sleep(FOLLOW_EVERY_MS, halt);
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return { kind: 'ended' };
      if (!noAnswer(e)) return { kind: 'unknown' };
      // A second miss, or a miss the device list agrees with (no slow second check needed).
      if ((missed || useNodesStore.getState().selectedOffline()) && up()) return { kind: 'unreachable', error: e };
      missed = true;
      await sleep(RECHECK_MS, halt);
    }
  }
}

export const useChatStore = create<ChatState>((set, get) => {
  const append = (threadId: string, m: Message) =>
    set((s) => ({ messages: { ...s.messages, [threadId]: [...(s.messages[threadId] ?? []), m] } }));
  const setStreaming = (threadId: string, v: Streaming | undefined) =>
    set((s) => ({ streaming: { ...s.streaming, [threadId]: v } }));

  const setApprovals = (threadId: string, f: (l: PendingApproval[]) => PendingApproval[]) =>
    set((s) => ({ approvals: { ...s.approvals, [threadId]: f(s.approvals[threadId] ?? []) } }));

  /**
   * Replace the local-N messages with the persisted ones, keeping a local error the server did not
   * store and the partial reply of a stopped run it has not stored yet.
   */
  const refetch = async (threadId: string, live: () => boolean, failure: Message | null) => {
    try {
      const fresh = await api.messages(threadId);
      if (live()) {
        const merged = [...fresh];
        const partial = partials.get(threadId);
        if (fresh.at(-1)?.role === 'assistant') partials.delete(threadId);
        else if (partial) merged.push(partial);
        if (failure && !fresh.some((m) => m.role === 'error' && m.content === failure.content)) merged.push(failure);
        set((s) => ({ messages: { ...s.messages, [threadId]: merged } }));
      }
    } catch {
      // keep the local messages
    }
  };

  /** After a stop: loads the history once more when the run has ended and its partial reply is saved (#140). */
  const settle = async (threadId: string, live: () => boolean, failure: Message | null) => {
    const sends = sendsOf(threadId);
    // A send started meanwhile shows its turn and reloads the history when it ends.
    const current = () => live() && sends === sendsOf(threadId);
    for (let i = 0; i < SETTLE_TRIES && current(); i++) {
      const state = await api.runState(threadId).catch(() => null);
      if (state && !state.running) return refetch(threadId, current, failure);
      await new Promise((done) => setTimeout(done, SETTLE_EVERY_MS));
    }
  };

  /** Checks an open stream against its run; a stream whose run has ended is dropped. */
  const watch = async (threadId: string, ctrl: AbortController) => {
    if (watching.has(ctrl)) return;
    watching.add(ctrl);
    const open = () => controllers.get(threadId) === ctrl && !ctrl.signal.aborted;
    try {
      let missed = false;
      while (open()) {
        let running: boolean | null = null;
        try {
          running = (await api.runState(threadId)).running;
        } catch (e) {
          if (e instanceof ApiError && e.status === 404) running = false;
        }
        if (running === false) {
          await sleep(DEAD_STREAM_MS, ctrl.signal);
          if (open()) ctrl.abort(DETACH);
          return;
        }
        if (running === null) {
          // No answer twice: let the stream go; following the run decides whether the device is offline.
          if (missed) {
            if (open()) ctrl.abort(DETACH);
            return;
          }
          missed = true;
        } else {
          missed = false;
        }
        await sleep(running === null ? RECHECK_MS : FOLLOW_EVERY_MS, ctrl.signal);
      }
    } finally {
      watching.delete(ctrl);
    }
  };

  return {
    messages: {},
    streaming: {},
    approvals: {},

    loadApprovals: async (threadId) => {
      const gen = nodeGeneration();
      const sends = sendsOf(threadId);
      const list = await api.approvals(threadId).catch(() => null);
      if (!list || gen !== nodeGeneration()) return;
      // A send started meanwhile may have brought cards this answer predates: keep them.
      setApprovals(threadId, (cur) =>
        sends === sendsOf(threadId) ? list : [...list, ...cur.filter((a) => !list.some((x) => x.id === a.id))],
      );
    },

    resolveApproval: async (threadId, id, allow) => {
      await api.resolveApproval(threadId, id, allow);
      setApprovals(threadId, (l) => l.filter((a) => a.id !== id));
    },

    load: async (threadId) => {
      const gen = nodeGeneration();
      const sends = sendsOf(threadId);
      const msgs = await api.messages(threadId);
      // A send started meanwhile shows its turn and reloads the history when it ends.
      if (gen === nodeGeneration() && sends === sendsOf(threadId)) set((s) => ({ messages: { ...s.messages, [threadId]: msgs } }));
    },

    send: async (threadId, content, attachments) => {
      if (get().streaming[threadId]) return false;
      sendCount.set(threadId, sendsOf(threadId) + 1);
      const gen = nodeGeneration();
      const live = () => gen === nodeGeneration();
      const ctrl = new AbortController();
      const halt = new AbortController();
      controllers.set(threadId, ctrl);
      halts.set(threadId, halt);
      lost.delete(threadId);
      const cancelled = () =>
        stopping.has(ctrl) || halt.signal.aborted || (ctrl.signal.aborted && ctrl.signal.reason !== DETACH);
      const mine = local(threadId, 'user', content, attachments);
      append(threadId, mine);
      // An HTTP error instead of a stream: the server stored nothing, the input gets the text back.
      let rejected = false;
      setStreaming(threadId, { text: '', tool: null });
      let text = '';
      let sawDone = false;
      /** Why the stream ended early while the run may go on: the run is then followed. */
      let broke: unknown = null;
      let failure: Message | null = null;
      const fail = (message: string) => {
        if (text) append(threadId, local(threadId, 'assistant', text));
        text = '';
        failure = local(threadId, 'error', message);
        append(threadId, failure);
      };
      try {
        try {
          for await (const e of api.send(threadId, content, ctrl.signal, attachments)) {
            if (!live()) break;
            if (e.type === 'text_delta') {
              text += e.text;
              setStreaming(threadId, { text, tool: null });
            } else if (e.type === 'tool') {
              setStreaming(threadId, { text, tool: e.summary || e.name });
            } else if (e.type === 'approval') {
              setApprovals(threadId, (l) =>
                l.some((a) => a.id === e.id) ? l : [...l, { id: e.id, tool: e.tool, summary: e.summary, detail: e.detail }],
              );
            } else if (e.type === 'usage') {
              useThreadsStore.getState().setContext(threadId, e.used, e.limit);
            } else if (e.type === 'approval_done') {
              setApprovals(threadId, (l) => l.filter((a) => a.id !== e.id));
            } else if (e.type === 'error') {
              sawDone = true;
              if (LINK_LOST.test(e.message)) broke = new Error(e.message);
              else fail(friendlyError(new Error(e.message)));
              break;
            } else if (e.type === 'done') {
              sawDone = true;
              break;
            }
          }
          if (!sawDone) broke = new Error('Stream ended unexpectedly');
        } catch (err) {
          if (err instanceof ApiError && live()) {
            rejected = true;
            set((s) => ({ messages: { ...s.messages, [threadId]: (s.messages[threadId] ?? []).filter((m) => m !== mine) } }));
          }
          const open = currentNodeId();
          if (live() && open && isRefusal(err)) useNodesStore.getState().revoke(open);
          else if (err instanceof ApiError) {
            if (live() && !cancelled()) fail(friendlyError(err));
          } else broke = err;
        }
        if (controllers.get(threadId) === ctrl) controllers.delete(threadId);
        if (live() && !cancelled()) {
          if (broke !== null) {
            // The stream is gone, not necessarily the run: it goes on on the device (#113).
            const v = await follow(threadId, halt.signal, live);
            if (v.kind === 'ended') {
              if (text) append(threadId, local(threadId, 'assistant', text));
            } else if (v.kind === 'unreachable') {
              lost.add(threadId);
              fail(unreachableText(v.error));
            } else if (v.kind === 'unknown') {
              fail(friendlyError(broke));
            }
          } else if (sawDone && text) {
            append(threadId, local(threadId, 'assistant', text));
          }
        }
        // A run that was taken started after the one before had ended and stored its reply.
        if (live() && !rejected) partials.delete(threadId);
        if (live() && cancelled() && text) {
          const partial = local(threadId, 'assistant', text);
          partials.set(threadId, partial);
          append(threadId, partial);
        }
      } finally {
        if (controllers.get(threadId) === ctrl) controllers.delete(threadId);
        if (halts.get(threadId) === halt) halts.delete(threadId);
        if (live()) {
          setStreaming(threadId, undefined);
          setApprovals(threadId, () => []);
        }
      }
      if (!live()) return true;
      await refetch(threadId, live, failure);
      if (cancelled() || partials.has(threadId)) void settle(threadId, live, failure);
      await useThreadsStore.getState().load();
      return !rejected;
    },

    stop: async (threadId) => {
      const ctrl = controllers.get(threadId);
      const halt = halts.get(threadId);
      if (ctrl) stopping.add(ctrl);
      await api.cancel(threadId).catch(() => {});
      ctrl?.abort();
      halt?.abort();
    },

    resume: async (threadId) => {
      const ctrl = controllers.get(threadId);
      if (ctrl) {
        // In the background: the stream's own end (or its drop) finishes the send.
        void watch(threadId, ctrl);
        return;
      }
      if (halts.has(threadId)) return; // already followed
      const gen = nodeGeneration();
      const live = () => gen === nodeGeneration();
      let running: boolean;
      try {
        running = (await api.runState(threadId)).running;
      } catch {
        return; // not reachable now: asked again on the next resume
      }
      if (!live() || halts.has(threadId) || controllers.has(threadId)) return;
      if (!running) {
        if (lost.delete(threadId)) await refetch(threadId, live, null);
        return;
      }
      lost.delete(threadId);
      const halt = new AbortController();
      halts.set(threadId, halt);
      setStreaming(threadId, { text: '', tool: null });
      let failure: Message | null = null;
      try {
        const v = await follow(threadId, halt.signal, live, true);
        if (v.kind === 'unreachable' && live()) {
          lost.add(threadId);
          failure = local(threadId, 'error', unreachableText(v.error));
        }
      } finally {
        if (halts.get(threadId) === halt) halts.delete(threadId);
        if (live()) setStreaming(threadId, undefined);
      }
      if (!live()) return;
      await refetch(threadId, live, failure);
      if (halt.signal.aborted) void settle(threadId, live, failure);
      await useThreadsStore.getState().load();
    },

    reset: () => {
      for (const c of controllers.values()) c.abort();
      for (const h of halts.values()) h.abort();
      controllers.clear();
      halts.clear();
      partials.clear();
      lost.clear();
      set({ messages: {}, streaming: {}, approvals: {} });
    },
  };
});
