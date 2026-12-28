import { create } from 'zustand';
import { api, ApiError } from '../api/client';
import { errMsg } from '../lib/format';
import { failure, type NotSignedIn } from '../lib/sshFailure';
import { authOf, useSshStore, viaOf, type SshDevice } from './ssh';
import { useNodesStore } from './nodes';
import type { PortOpen } from '../api/types';

export type PortState =
  | { kind: 'connecting' }
  | NotSignedIn
  /** It answers on this device's port `local`. `embeds`: its page may be shown in a tab. */
  | { kind: 'open'; local: number; embeds: boolean; /** Grows when the page is to load again. */ load: number };

/** The tab of a server's web port. */
export interface PortTab {
  key: string;
  /** The server it is on, as `SshDevice.key`. */
  server: string;
  port: number;
  state: PortState;
  /** Signs in to the page: goes after `#`, so it is sent to no server. In memory only. */
  token?: string;
}

/** What the tab does not show. */
interface Run {
  via: string | null;
  from: string;
  host: string;
  /** The open port here; null until there is one. */
  id: string | null;
  local?: number;
  embeds: boolean;
  loads: number;
  opening: boolean;
  /** It is the page of the server's own Octo node, which is signed in to. */
  node: boolean;
  /** Just given by the server; asked for again before any other load. */
  given?: SignIn;
}

interface SignIn { token: string; secret?: string }

interface PortsState {
  ports: PortTab[];
  /** The tab of a port, made and connected if there is none. Returns its key. `token`: see PortTab; `secret`: as for connect. */
  open: (d: SshDevice, port: number, signIn?: SignIn) => string;
  /** Connects (again) and loads the page anew. */
  connect: (key: string, secret?: string) => Promise<void>;
  /** The question for a password was closed. */
  dismiss: (key: string) => void;
  close: (key: string) => void;
  /** The server was removed. */
  forget: (server: string) => void;
}

/** The device closes a port no tab asked for in 5 minutes. */
export const PORT_KEEP_MS = 60_000;

const runs = new Map<string, Run>();

/** Ports open on the device Octo runs on: a browser on another one has its own 127.0.0.1. */
export const isHere = (host: string): boolean => ['127.0.0.1', 'localhost', '[::1]'].includes(host);

export const usePortsStore = create<PortsState>((set, get) => {
  const tab = (key: string) => get().ports.find((p) => p.key === key);
  const become = (key: string, state: PortState) => set({ ports: get().ports.map((p) => (p.key === key ? { ...p, state } : p)) });

  const took = (r: Run, o: PortOpen) => {
    if (o.state === 'open') Object.assign(r, { id: o.id, local: o.local, embeds: o.embeds });
  };

  /** Opens the port here, on its earlier number if that is free. */
  const start = async (key: string, r: Run, secret?: string): Promise<PortOpen> => {
    const port = tab(key)?.port ?? 0;
    const o = await api.portOpen({ via: r.via, host: r.host, port, secret, local: r.local });
    // Closed meanwhile. A tab opened since has the same one.
    if (o.state === 'open' && !runs.has(key)) void api.portClose(o.id).catch(() => {});
    took(r, o);
    return o;
  };

  const shown = (r: Run): PortState => ({ kind: 'open', local: r.local ?? 0, embeds: r.embeds, load: r.loads });

  const say = (key: string, r: Run, c: PortOpen, password: boolean): PortState => {
    switch (c.state) {
      case 'open':
        return shown(r);
      case 'refused':
        return { kind: 'failed', problem: `Nothing answers on port ${tab(key)?.port}`, access: false };
      case 'forbidden':
        return { kind: 'failed', problem: 'This server does not allow port forwarding', access: false };
      case 'failed':
        return failure(c.check, password, 'The connection was lost');
    }
  };

  /** Says that the tabs are still open. A port closed meanwhile (the device slept) opens again. */
  const keep = async (key: string, r: Run) => {
    if (r.id === null || r.opening) return;
    const { id, local } = r;
    try {
      await api.portKeep(id);
    } catch (e) {
      if (!(e instanceof ApiError) || e.status !== 404 || r.id !== id || r.opening) return;
      r.id = null;
      if (r.node) {
        await get().connect(key);
        return;
      }
      r.opening = true;
      const c = await start(key, r).catch((x: unknown): PortState => ({ kind: 'failed', problem: errMsg(x), access: false }));
      r.opening = false;
      if (runs.get(key) !== r) return;
      if (r.given) {
        await get().connect(key, r.given.secret);
        return;
      }
      // On another number the page in the tab leads nowhere.
      if (r.local !== local) r.loads += 1;
      become(key, 'kind' in c ? c : say(key, r, c, false));
    }
  };
  /** The token of the node that holds the port, or why there is none. */
  const tokenOf = async (r: Run, port: number, secret?: string): Promise<string | PortState> => {
    const a = await api.serverNodePage(r.host, secret);
    const failed = (problem: string): PortState => ({ kind: 'failed', problem, access: false });
    switch (a.state) {
      case 'page':
        return a.port === port ? a.token : failed('The node is on another port now. Use "Open page" again');
      case 'failed':
        return failure(a.check, secret !== undefined && authOf(r.from, r.host) !== 'key', 'The connection was lost');
      default:
        return failed(a.state === 'refused' ? a.why : 'The server gave another answer than expected');
    }
  };

  /** Ends an attempt to connect. */
  const finish = (key: string, r: Run, state: PortState) => {
    r.opening = false;
    if (runs.get(key) !== r) return;
    // Asked to sign in meanwhile.
    if (r.given) void get().connect(key, r.given.secret);
    else become(key, state);
  };

  const keepAll = () => {
    for (const [key, r] of runs) void keep(key, r);
  };
  const back = () => {
    if (document.visibilityState === 'visible') keepAll();
  };
  let keeping: ReturnType<typeof setInterval> | undefined;
  const watch = () => {
    if (runs.size > 0 && keeping === undefined) {
      keeping = setInterval(keepAll, PORT_KEEP_MS);
      document.addEventListener('visibilitychange', back);
    } else if (runs.size === 0 && keeping !== undefined) {
      clearInterval(keeping);
      keeping = undefined;
      document.removeEventListener('visibilitychange', back);
    }
  };

  const drop = (key: string) => {
    const r = runs.get(key);
    runs.delete(key);
    set({ ports: get().ports.filter((p) => p.key !== key) });
    watch();
    if (r?.id) void api.portClose(r.id).catch(() => {});
  };

  return {
    ports: [],
    open: (d, port, signIn) => {
      const key = `${d.key}/${port}`;
      if (runs.has(key)) {
        const r = runs.get(key);
        const p = tab(key);
        if (r && signIn && (p?.state.kind !== 'open' || p.token !== signIn.token || r.opening)) {
          r.node = true;
          r.given = signIn;
          // Busy: what it does now takes it up at its end.
          if (!r.opening) void get().connect(key, signIn.secret);
        }
        return key;
      }
      runs.set(key, { via: viaOf(d.from), from: d.from.node_id, host: d.host.id, id: null, embeds: true, loads: 0, opening: false, node: signIn !== undefined, given: signIn });
      set({ ports: [...get().ports, { key, server: d.key, port, state: { kind: 'connecting' } }] });
      watch();
      void get().connect(key, signIn?.secret);
      return key;
    },
    connect: async (key, secret) => {
      const r = runs.get(key);
      const port = tab(key)?.port;
      if (!r || r.opening || port === undefined) return;
      if (!isHere(window.location.hostname)) {
        become(key, { kind: 'failed', problem: 'Web ports open only on the device Octo runs on', access: false });
        return;
      }
      r.opening = true;
      become(key, { kind: 'connecting' });
      const { given } = r;
      r.given = undefined;
      let state: PortState;
      try {
        // Another program may have the port by now: the server tells again whether it is the node.
        const signed = r.node ? (given?.token ?? await tokenOf(r, port, secret)) : undefined;
        if (typeof signed === 'object') {
          finish(key, r, signed);
          return;
        }
        let c: PortOpen | null = null;
        if (r.id !== null) {
          c = await api.portCheck(r.id, secret).catch((e: unknown) => {
            if (e instanceof ApiError && e.status === 404) return null;
            throw e;
          });
          if (c === null) r.id = null;
          else took(r, c);
        }
        c ??= await start(key, r, secret);
        if (c.state === 'open') {
          r.loads += 1;
          set({ ports: get().ports.map((p) => (p.key === key ? { ...p, token: signed } : p)) });
        }
        state = say(key, r, c, secret !== undefined && authOf(r.from, r.host) !== 'key');
      } catch (e) {
        state = { kind: 'failed', problem: errMsg(e), access: false };
      }
      finish(key, r, state);
    },
    dismiss: (key) => become(key, { kind: 'failed', problem: 'Not signed in', access: false }),
    close: drop,
    forget: (server) => {
      for (const p of get().ports.filter((x) => x.server === server)) drop(p.key);
    },
  };
});

/** A port whose server is gone, however that came, has no tab any more: it closes here. */
function sweep() {
  const { nodes } = useNodesStore.getState();
  const { hosts } = useSshStore.getState();
  // Not loaded yet.
  if (nodes.length === 0) return;
  const { ports, forget } = usePortsStore.getState();
  for (const { key, server } of ports) {
    const r = runs.get(key);
    if (r && !(nodes.some((n) => n.node_id === r.from) && hosts[r.from]?.some((h) => h.id === r.host))) forget(server);
  }
}
useSshStore.subscribe(sweep);
useNodesStore.subscribe(sweep);
