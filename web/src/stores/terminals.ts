import { create } from 'zustand';
import { api, ApiError, type TerminalSize } from '../api/client';
import { errMsg } from '../lib/format';
import { terminalOf, terminalWindow, usePinsStore } from './pins';
import { useSshStore, viaOf, type SshDevice } from './ssh';
import type { SshCheck, TerminalEnd } from '../api/types';

export type TerminalState =
  /** On its way to the server, or back to the device that holds it. */
  | { kind: 'connecting' }
  | { kind: 'secret'; what: 'password' | 'passphrase'; wrong: boolean }
  /** `access`: how the server is signed in to has to change first. */
  | { kind: 'failed'; problem: string; access: boolean }
  | { kind: 'open' }
  /** It is read somewhere else now. */
  | { kind: 'taken' }
  | { kind: 'ended'; end: TerminalEnd };

/** A terminal tab. */
export interface Term {
  key: string;
  /** The server it is on, as `SshDevice.key`. */
  server: string;
  name: string;
  state: TerminalState;
}

/** Where the output of a terminal goes. */
export interface Screen {
  /** Resolves once `data` is shown. `replay`: another reader saw it, so questions in it are answered. */
  write: (data: Uint8Array, replay: boolean) => Promise<void>;
  /** A new shell starts. */
  reset: () => void;
}

/** What the tab of a terminal does not show. */
interface Run {
  /** The device that holds it, as the API wants it. */
  via: string | null;
  from: string;
  host: string;
  /** Its id there; null until it is open. */
  id: string | null;
  /** Bytes shown so far. */
  at: number;
  opening: boolean;
  size: TerminalSize | null;
  sent: TerminalSize | null;
  sizing: boolean;
  typed: string;
  typing: boolean;
  screen: Screen | null;
  reading: AbortController | null;
}

interface TerminalsState {
  terms: Term[];
  /** Asks the devices of `ways` for the terminals they hold on those servers. */
  load: (ways: SshDevice[]) => Promise<void>;
  /** A new tab; it connects once its screen is there. Returns its key. */
  open: (d: SshDevice, name?: string) => string;
  /** The open terminal of that name, or a new one. */
  openNamed: (d: SshDevice, name: string) => Promise<string>;
  /** Connects (again) with a new shell. */
  connect: (key: string, secret?: string) => Promise<void>;
  /** The question for a password was closed. */
  dismiss: (key: string) => void;
  /** Shows the terminal on `screen` until the returned function is called. */
  attach: (key: string, screen: Screen, size: TerminalSize) => () => void;
  /** Reads a terminal here that was taken over. */
  take: (key: string) => void;
  type: (key: string, data: string) => void;
  resize: (key: string, size: TerminalSize) => void;
  rename: (key: string, name: string) => void;
  close: (key: string) => void;
  /** The server was removed. */
  forget: (server: string) => void;
}

/** A device closes a terminal nobody uses for 10 minutes: hidden tabs say they are there. */
export const KEEP_MS = 4 * 60_000;
const SIZE_AGAIN_MS = 2000;
/** Output handed to the screen and not shown yet; with more the device is not read. */
const AHEAD = 256 * 1024;
const MAX_NAME = 64;
const MAX_INPUT = 16_384;
const LOST: TerminalEnd = { reason: 'lost' };

const runs = new Map<string, Run>();
let keys = 0;
/** Grows per device when a terminal is opened or closed: a list asked for before is old. */
const changes = new Map<string, number>();
const changed = (from: string) => changes.set(from, (changes.get(from) ?? 0) + 1);

/** `password`: one was given for this once. */
function failure(c: SshCheck, password: boolean): TerminalState {
  const failed = (problem: string, access = true): TerminalState => ({ kind: 'failed', problem, access });
  switch (c.state) {
    case 'needs_password':
      return { kind: 'secret', what: 'password', wrong: false };
    case 'needs_passphrase':
      return { kind: 'secret', what: 'passphrase', wrong: c.wrong };
    case 'auth_failed':
      return password ? { kind: 'secret', what: 'password', wrong: true } : failed('The server did not accept this sign-in');
    case 'unknown_key':
      return failed('The key of this server is not confirmed yet');
    case 'changed_key':
      return failed('The server has a different key than the one saved');
    case 'key_unreadable':
      return failed('The key file is missing or is not a private key');
    case 'unreachable':
      return failed(c.error, false);
    case 'ok':
      return failed('The server gives no terminal', false);
  }
}

const pause = (ms: number, signal: AbortSignal) =>
  new Promise<void>((done) => {
    const timer = setTimeout(done, ms);
    signal.addEventListener('abort', () => {
      clearTimeout(timer);
      done();
    });
  });

/** The first `max` characters at most, without cutting one in two. */
function head(s: string, max: number): string {
  if (s.length <= max) return s;
  const last = s.charCodeAt(max - 1);
  return s.slice(0, last >= 0xd800 && last < 0xdc00 ? max - 1 : max);
}

export const useTerminalsStore = create<TerminalsState>((set, get) => {
  const term = (key: string) => get().terms.find((t) => t.key === key);
  const patch = (key: string, p: Partial<Term>) =>
    set({ terms: get().terms.map((t) => (t.key === key ? { ...t, ...p } : t)) });
  const become = (key: string, state: TerminalState) => patch(key, { state });

  let keeping: ReturnType<typeof setInterval> | undefined;
  const keep = () => {
    if (runs.size === 0) {
      clearInterval(keeping);
      keeping = undefined;
    }
    keeping ??= runs.size === 0 ? undefined : setInterval(() => {
      for (const [key, r] of runs) {
        const { id } = r;
        const kind = term(key)?.state.kind;
        if (r.reading || id === null || (kind !== 'open' && kind !== 'connecting')) continue;
        api.terminalKeep(r.via, id).catch((e: unknown) => {
          if (e instanceof ApiError && e.status === 404 && r.id === id && !r.reading) become(key, { kind: 'ended', end: LOST });
        });
      }
    }, KEEP_MS);
  };

  const add = (d: { server: string; name: string }, run: Pick<Run, 'via' | 'from' | 'host' | 'id'>): string => {
    const key = `t${++keys}`;
    runs.set(key, { ...run, at: 0, opening: false, size: null, sent: null, sizing: false, typed: '', typing: false, screen: null, reading: null });
    set({ terms: [...get().terms, { key, ...d, state: { kind: 'connecting' } }] });
    keep();
    return key;
  };

  const drop = (key: string) => {
    runs.get(key)?.reading?.abort();
    runs.delete(key);
    set({ terms: get().terms.filter((t) => t.key !== key) });
    keep();
  };

  /** One at a time, the newest size last. */
  const sendSize = async (r: Run) => {
    if (r.sizing) return;
    r.sizing = true;
    while (r.id !== null && r.size !== null && r.size !== r.sent) {
      const size = r.size;
      r.sent = size;
      try {
        await api.terminalSize(r.via, r.id, size);
      } catch {
        // Again soon: the output can go on without a break. After one it is sent anyway.
        r.sent = null;
        setTimeout(() => {
          if (r.reading) void sendSize(r);
        }, SIZE_AGAIN_MS);
        break;
      }
    }
    r.sizing = false;
  };

  /** One request after another: they must not overtake each other. */
  const sendTyped = async (r: Run) => {
    if (r.typing) return;
    r.typing = true;
    while (r.id !== null && r.typed !== '') {
      const data = head(r.typed, MAX_INPUT);
      r.typed = r.typed.slice(data.length);
      try {
        await api.terminalInput(r.via, r.id, data);
      } catch {
        // It may have arrived: it is not sent twice, and what follows it makes no sense alone.
        r.typed = '';
      }
    }
    r.typing = false;
  };

  /** Reads the terminal to its screen until it ends, is taken over or leaves the screen. */
  const read = async (key: string, r: Run) => {
    r.reading?.abort();
    const ctl = new AbortController();
    const { signal } = ctl;
    r.reading = ctl;
    let resume = false;
    let ahead = 0;
    const stop = (state: TerminalState) => {
      if (signal.aborted) return;
      r.reading = null;
      become(key, state);
    };
    for (let wait = 1000; !signal.aborted; wait = Math.min(wait * 2, 8000)) {
      const { id, screen } = r;
      if (id === null || screen === null) return;
      try {
        let seen = 0;
        for await (const e of await api.terminalOutput(r.via, id, r.at, resume, signal)) {
          if (signal.aborted) return;
          if (e.type === 'start') {
            ({ seen } = e);
            resume = true;
            wait = 1000;
            // Another window may have given it its own.
            r.sent = null;
            void sendSize(r);
            become(key, { kind: 'open' });
          } else if (e.type === 'output') {
            const fresh = e.data.subarray(Math.max(0, r.at - e.at));
            r.at = Math.max(r.at, e.at + e.data.length);
            // Many small parts one by one would take a timer tick each.
            ahead += fresh.length;
            const drawn = screen.write(fresh, e.at < seen).then(() => {
              ahead -= fresh.length;
            });
            if (ahead > AHEAD) await drawn;
          } else if (e.type === 'ended') {
            stop({ kind: 'ended', end: e.end });
            return;
          } else {
            stop({ kind: 'taken' });
            return;
          }
        }
      } catch (e) {
        if (e instanceof ApiError && e.status === 404) return stop({ kind: 'ended', end: LOST });
        if (e instanceof ApiError && e.status === 403) return stop({ kind: 'failed', problem: errMsg(e), access: false });
      }
      if (signal.aborted) return;
      become(key, { kind: 'connecting' });
      await pause(wait, signal);
    }
  };

  /** Its new name; its pin goes by the name and follows. */
  const named = (key: string, old: string, name: string) => {
    const r = runs.get(key);
    if (!r) return;
    patch(key, { name });
    const pins = usePinsStore.getState();
    const from = terminalWindow(r.from, r.host, old);
    if (pins.find(r.from, 'terminal', from.ref)) void pins.move(from, terminalWindow(r.from, r.host, name));
  };

  const loadFrom = async (ways: SshDevice[]) => {
    const { from } = ways[0];
    const via = viaOf(from);
    const before = changes.get(from.node_id);
    const list = await api.terminals(via).catch(() => null);
    if (list === null || changes.get(from.node_id) !== before) return;
    const known = new Map([...runs].flatMap(([key, r]) => (r.id !== null && r.from === from.node_id ? [[r.id, key] as const] : [])));
    for (const i of list) {
      const key = known.get(i.id);
      const way = ways.find((w) => w.host.id === i.host_id);
      if (key !== undefined) {
        const t = term(key);
        if (t && t.name !== i.name) named(key, t.name, i.name);
      } else if (way && !i.ended) {
        add({ server: way.key, name: i.name }, { via, from: from.node_id, host: i.host_id, id: i.id });
      }
    }
    for (const [id, key] of known) {
      const r = runs.get(key);
      const here = list.find((i) => i.id === id);
      if (!r || r.reading || (here && !here.ended) || term(key)?.state.kind === 'ended') continue;
      // Never shown here: there is nothing to tell about it.
      if (r.at === 0) drop(key);
      else become(key, { kind: 'ended', end: here?.ended ?? LOST });
    }
  };

  /** Names the tabs and pins of a server have, but for `except`: a pin finds its terminal by them. */
  const namesOn = (server: string, from: string, host: string, except?: string) =>
    new Set([
      ...get().terms.filter((t) => t.server === server).map((t) => t.name),
      ...usePinsStore.getState().pins.filter((p) => p.device_id === from && p.kind === 'terminal').map((p) => terminalOf(p.ref)).filter((x) => x.host === host).map((x) => x.name),
    ].filter((n) => n !== except));

  /** `base` with the next free number. */
  const numbered = (base: string, first: number, used: Set<string>): string => {
    let n = first;
    while (used.has(`${base} ${n}`)) n += 1;
    return `${base} ${n}`;
  };

  return {
    terms: [],
    load: async (ways) => {
      const from = [...new Set(ways.map((w) => w.from.node_id))];
      await Promise.all(from.map((id) => loadFrom(ways.filter((w) => w.from.node_id === id))));
    },
    open: (d, name) =>
      add({ server: d.key, name: name ?? numbered('Terminal', 1, namesOn(d.key, d.from.node_id, d.host.id)) }, { via: viaOf(d.from), from: d.from.node_id, host: d.host.id, id: null }),
    openNamed: async (d, name) => {
      const find = () => get().terms.find((t) => t.server === d.key && t.name === name)?.key;
      const key = find();
      if (key !== undefined) return key;
      await get().load([d]);
      return find() ?? get().open(d, name);
    },
    connect: async (key, secret) => {
      const r = runs.get(key);
      const t = term(key);
      if (!r || !t || r.opening) return;
      const old = r.id;
      Object.assign(r, { opening: true, id: null, at: 0, typed: '' });
      r.reading?.abort();
      r.reading = null;
      r.screen?.reset();
      become(key, { kind: 'connecting' });
      changed(r.from);
      if (old !== null) await api.terminalClose(r.via, old).catch(() => {});
      let state: TerminalState;
      try {
        const o = await api.terminalOpen(r.via, r.host, { ...(r.size ?? { cols: 80, rows: 24 }), name: t.name, secret });
        if (o.state === 'open') {
          r.id = o.id;
          state = { kind: 'open' };
        } else {
          const auth = useSshStore.getState().hosts[r.from]?.find((h) => h.id === r.host)?.auth.kind;
          state = failure(o.check, secret !== undefined && auth !== 'key');
        }
      } catch (e) {
        state = { kind: 'failed', problem: errMsg(e), access: false };
      }
      r.opening = false;
      changed(r.from);
      const now = term(key);
      if (!now) {
        // Closed meanwhile.
        if (r.id !== null) await api.terminalClose(r.via, r.id).catch(() => {});
        return;
      }
      become(key, state);
      if (r.id === null) return;
      if (now.name !== t.name) void api.terminalRename(r.via, r.id, now.name).catch(() => {});
      if (r.screen) void read(key, r);
    },
    dismiss: (key) => become(key, { kind: 'failed', problem: 'Not signed in', access: false }),
    attach: (key, screen, size) => {
      const r = runs.get(key);
      if (!r) return () => {};
      r.screen = screen;
      r.size = size;
      const kind = term(key)?.state.kind;
      if (r.id !== null && kind !== 'ended' && kind !== 'failed') void read(key, r);
      else if (r.id === null && kind === 'connecting') void get().connect(key);
      return () => {
        if (r.screen !== screen) return;
        r.screen = null;
        r.reading?.abort();
        r.reading = null;
      };
    },
    take: (key) => {
      const r = runs.get(key);
      if (!r || r.id === null) return;
      become(key, { kind: 'connecting' });
      void read(key, r);
    },
    type: (key, data) => {
      const r = runs.get(key);
      if (!r || term(key)?.state.kind !== 'open') return;
      r.typed += data;
      void sendTyped(r);
    },
    resize: (key, size) => {
      const r = runs.get(key);
      if (!r || (r.size?.cols === size.cols && r.size.rows === size.rows)) return;
      r.size = size;
      if (r.reading) void sendSize(r);
    },
    rename: (key, name) => {
      const r = runs.get(key);
      const t = term(key);
      const wanted = head(name.trim().replace(/\s+/g, ' '), MAX_NAME);
      if (!r || !t || wanted === '' || wanted === t.name) return;
      const used = namesOn(t.server, r.from, r.host, t.name);
      const next = used.has(wanted) ? numbered(head(wanted, MAX_NAME - 4), 2, used) : wanted;
      named(key, t.name, next);
      changed(r.from);
      if (r.id !== null) void api.terminalRename(r.via, r.id, next).catch(() => {}).finally(() => changed(r.from));
    },
    close: (key) => {
      const r = runs.get(key);
      if (!r) return;
      drop(key);
      changed(r.from);
      if (r.id !== null) void api.terminalClose(r.via, r.id).catch(() => {}).finally(() => changed(r.from));
    },
    forget: (server) => {
      for (const t of get().terms.filter((x) => x.server === server)) drop(t.key);
    },
  };
});
