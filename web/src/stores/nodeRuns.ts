import { create } from 'zustand';
import { api, ApiError, type NodeAction } from '../api/client';
import { errMsg } from '../lib/format';
import { failure, type NotSignedIn } from '../lib/sshFailure';
import { useNodesStore } from './nodes';
import { sshKey, useSshStore, type SshDevice } from './ssh';
import { useViewStore } from './view';
import type { NodeRun, RunEnd } from '../api/types';

export interface NodeRunState {
  /** Tells runs on one server apart. */
  no: number;
  d: SshDevice;
  /** Absent for one that this window did not start. */
  action?: NodeAction;
  /** Given for it, for what is asked right after it. */
  secret?: string;
  /** It did not start: why. */
  problem: NotSignedIn | null;
  /** Null until the server is reached. */
  run: NodeRun | null;
  log: string[];
  cancelling: boolean;
}

interface NodeRunsState {
  /** The last run on each server of this device, by host id. */
  runs: Record<string, NodeRunState>;
  /** The server whose run is on screen. */
  shown: string | null;
  show: (host: string | null) => void;
  /** How it ended; null when it did not start. */
  start: (d: SshDevice, action: NodeAction, secret?: string) => Promise<RunEnd | null>;
  /** Goes on with a run that this window does not know, as after a reload. */
  resume: (d: SshDevice) => Promise<void>;
  cancel: (host: string) => Promise<void>;
}

let last = 0;

const ASK_MS = 700;
const LOG_LINES = 2000;
/** How often the lists are asked for after a run, until they have what it changed. */
const SETTLE = 15;

/** Whether something is being done on the server now. */
export const atWork = (r: NodeRunState | undefined): boolean => r !== undefined && r.problem === null && (r.run === null || r.run.end === null);

const wait = (ms: number) => new Promise<void>((done) => {
  setTimeout(done, ms);
});

/** The server became a device of the network, or is none any more: its open page goes along.
 * False while the device is not in the list yet. */
function follow(d: SshDevice, was: Set<string>): boolean {
  const host = useSshStore.getState().hosts[d.from.node_id]?.find((h) => h.id === d.host.id);
  if (!host) return true;
  const member = useNodesStore.getState().nodes.find((n) => n.node_id === host.device_id);
  const now = member?.node_id ?? sshKey(d.from, d.host);
  was.add(now);
  const { page, movePage } = useViewStore.getState();
  if (page && page.device !== now && was.has(page.device)) movePage(now);
  return !host.device_id || member !== undefined;
}

export const useNodeRunsStore = create<NodeRunsState>((set, get) => {
  const put = (id: string, r: NodeRunState) => set({ runs: { ...get().runs, [id]: r } });

  /** An answer about the run `no`; false when that is not the one here any more. */
  const take = (id: string, no: number, run: NodeRun): boolean => {
    const r: NodeRunState | undefined = get().runs[id];
    if (r?.no !== no) return false;
    put(id, { ...r, run, log: run.log.length ? [...r.log, ...run.log].slice(-LOG_LINES) : r.log });
    return true;
  };

  /** Asks how far it is until it ends. */
  const watch = async (d: SshDevice, no: number, first: NodeRun): Promise<RunEnd | null> => {
    const { id } = d.host;
    const was = new Set([sshKey(d.from, d.host), ...(d.host.device_id ? [d.host.device_id] : [])]);
    const lists = () => Promise.all([useNodesStore.getState().load(), useSshStore.getState().loadFrom(d.from)]);
    // The lists are asked for by others too, also in the middle of it.
    const stop = [useNodesStore.subscribe(() => follow(d, was)), useSshStore.subscribe(() => follow(d, was))];
    let run: NodeRun | null = first;
    while (run && !run.end) {
      await wait(ASK_MS);
      let next: NodeRun;
      try {
        next = await api.nodeRun(id, run.next);
      } catch (e) {
        // Octo itself was restarted: nobody knows the run any more. Anything else passes.
        if (!(e instanceof ApiError) || e.status !== 404) continue;
        next = { ...run, log: [], cancellable: false, end: { state: 'failed', why: 'Octo was closed in the middle of it', undone: false } };
      }
      run = take(id, no, next) ? next : null;
    }
    await lists();
    // A list that was on its way already may be older than the end of the run.
    for (let i = 0; i < SETTLE && !follow(d, was); i++) {
      await wait(ASK_MS);
      await lists();
    }
    stop.forEach((f) => f());
    return run?.end ?? null;
  };

  return {
    runs: {},
    shown: null,
    show: (host) => set({ shown: host }),
    start: async (d, action, secret) => {
      const { id } = d.host;
      if (atWork(get().runs[id])) {
        set({ shown: id });
        return null;
      }
      const fresh: NodeRunState = { d, action, secret, problem: null, run: null, log: [], no: ++last, cancelling: false };
      put(id, fresh);
      set({ shown: id });
      let run: NodeRun;
      try {
        const r = await api.nodeRunStart(id, action, secret);
        if (r.state === 'failed') {
          put(id, { ...fresh, problem: failure(r.check, secret !== undefined && d.host.auth.kind === 'password', 'The connection was lost') });
          return null;
        }
        run = r.run;
        take(id, fresh.no, run);
      } catch (e) {
        put(id, { ...fresh, problem: { kind: 'failed', problem: errMsg(e), access: false } });
        // Another window is at work there, or the answer was lost and this one is.
        void get().resume(d);
        return null;
      }
      return watch(d, fresh.no, run);
    },
    resume: async (d) => {
      const { id } = d.host;
      if (atWork(get().runs[id])) return;
      let run: NodeRun;
      try {
        run = await api.nodeRun(id, 0);
      } catch {
        return;
      }
      if (run.end || atWork(get().runs[id])) return;
      const no = ++last;
      put(id, { d, no, problem: null, run: null, log: [], cancelling: false });
      take(id, no, run);
      await watch(d, no, run);
    },
    cancel: async (host) => {
      const r = get().runs[host];
      if (!r) return;
      put(host, { ...r, cancelling: true });
      try {
        await api.nodeRunCancel(host);
      } catch {
        // Too late, or it ended: the next answer tells.
        put(host, { ...get().runs[host], cancelling: false });
      }
    },
  };
});
