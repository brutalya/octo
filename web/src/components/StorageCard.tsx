import { useCallback, useEffect, useRef, useState } from 'react';
import { Lock } from 'lucide-react';
import { api } from '../api/client';
import type { OnlyThere } from '../api/client';
import type { NodeInfo, PublicStorageView, StorageView, WaitReason } from '../api/types';
import { btn, card } from '../lib/cardStyles';
import { errMsg } from '../lib/format';
import { useNodesStore } from '../stores/nodes';
import { Bar } from './Bar';
import { Row } from './Card';
import { Confirm, list } from './DeviceControls';
import { PublicStorage } from './PublicStorage';
import { RecoveryPhrase } from './RecoveryPhrase';
import { fmtBytes } from './Transfers';

const POLL_MS = 3000;
const text = 'text-[13px] leading-relaxed text-slate-700';

const waits: Record<WaitReason, string> = {
  offline: 'waiting, offline',
  no_space: 'waiting, no space left',
  not_ready: 'waiting',
  old_version: 'waiting, older Octo there',
  no_phrase: 'waiting, no recovery phrase',
  error: 'waiting, trying again',
};

type Ask = { kind: 'delete'; loss: OnlyThere } | { kind: 'update' } | { kind: 'phrase'; words: string[] };

interface Props {
  n: NodeInfo;
  selfName: string;
}

/** What a device keeps for the others: every Public file, and (another device) every Private one,
 * encrypted. */
export function StorageCard(p: Props) {
  const id = p.n.node_id;
  const [open, setOpen] = useState<PublicStorageView | null>(null);
  /** The Private part as it was last seen; null until it answered. */
  const [sealed, setSealed] = useState<{ free: number | null } | null>(null);
  const live = useRef(true);
  // Only the newest answer counts, as below.
  const asked = useRef(0);
  const load = useCallback(async () => {
    const at = ++asked.current;
    const v = await api.publicStorage(id).catch(() => null);
    if (v && live.current && at === asked.current) setOpen(v);
  }, [id]);
  useEffect(() => {
    live.current = true;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      await load();
      if (live.current) timer = setTimeout(() => void poll(), POLL_MS);
    };
    void poll();
    return () => {
      live.current = false;
      clearTimeout(timer);
    };
  }, [load]);
  const free = open?.free ?? sealed?.free ?? null;
  return (
    <section aria-label="Storage" hidden={!open && !sealed} className={open || sealed ? card : undefined}>
      <h2 className="font-semibold text-slate-800">Storage</h2>
      {free !== null && <Row label="Free">{fmtBytes(free)}</Row>}
      {open && <PublicStorage id={id} name={p.n.name} view={open} onChanged={load} />}
      {open && sealed && <hr className="border-slate-200" />}
      {!p.n.is_self && <PrivateStorage {...p} onSeen={setSealed} />}
    </section>
  );
}

/** The Private storage of another device: turn it on or off, how far the upload is, and deleting
 * what is stored once it is off. For a device with Private access. */
function PrivateStorage({ n, selfName, onSeen }: Props & { onSeen: (v: { free: number | null } | null) => void }) {
  const id = n.node_id;
  const nodes = useNodesStore((s) => s.nodes);
  const [view, setView] = useState<StorageView | null>(null);
  const [ask, setAsk] = useState<Ask | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const live = useRef(true);
  // Only the newest answer counts: one asked before a change must not undo what it shows.
  const asked = useRef(0);

  const load = useCallback(async () => {
    const at = ++asked.current;
    const v = await api.storage(id).catch(() => null);
    if (v && live.current && at === asked.current) setView(v);
  }, [id]);
  useEffect(() => {
    live.current = true;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      await load();
      if (live.current) timer = setTimeout(() => void poll(), POLL_MS);
    };
    void poll();
    return () => {
      live.current = false;
      clearTimeout(timer);
    };
  }, [load]);

  const answers = view !== null && (view.reachable || view.old_version);
  const empty = view !== null && !view.on && answers && !((view.used ?? 0) > 0);
  const seen = view !== null;
  const free = view?.free ?? null;
  useEffect(() => onSeen(seen ? { free } : null), [seen, free, onSeen]);
  if (!view) return null;

  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    try {
      await f();
      if (live.current) setError(null);
    } catch (e) {
      if (live.current) setError(errMsg(e));
    }
    void useNodesStore.getState().load();
    await load();
    if (live.current) setBusy(false);
  };
  const turnOn = () =>
    run(async () => {
      // Sealed with the network's key, which is made with the phrase.
      const { key, made } = await api.recovery();
      if (key || made) await api.setNodeStorage(id, true);
      else setAsk({ kind: 'phrase', words: await api.draftPhrase() });
    });
  const turnOff = () => {
    // With access an older one stores nothing.
    if (view.old_version && n.private !== 'full') setAsk({ kind: 'update' });
    else void run(() => api.setNodeStorage(id, false));
  };
  const askDelete = () =>
    run(async () => {
      const loss = await api.storedOnly(id);
      if (live.current) setAsk({ kind: 'delete', loss });
    });
  const remove = () => {
    setAsk(null);
    void run(() => api.deleteStored(id));
  };

  // Out of reach with everything there is no reason to wait.
  const waiting = view.waits !== null && (view.waits !== 'offline' || view.done < view.total);
  const reason = waiting && view.waits ? waits[view.waits] : null;
  const space = view.used === null ? (n.online ? 'unknown' : `${n.name} is offline`) : fmtBytes(view.used);
  return (
    <section aria-label="Private storage" className="flex flex-col gap-3">
      <div className="flex items-center gap-2">
        <Lock size={13} aria-hidden="true" className="shrink-0 text-violet-400" />
        <h3 className="min-w-0 flex-1 text-sm font-semibold text-slate-800">Private</h3>
        {ask ? null : view.on ? (
          // Out of reach it could be an older one, which would delete everything.
          <button disabled={busy || !answers} onClick={turnOff} className={`${btn} disabled:opacity-40`}>
            Turn off
          </button>
        ) : (
          <button disabled={busy} onClick={() => void turnOn()} className={`${btn} disabled:opacity-40`}>
            Turn on
          </button>
        )}
      </div>
      {empty && (
        <span className="text-sm text-slate-500">
          {n.name} can keep your Private files encrypted, so your devices get them when the others are off.
          {n.private === 'full' ? '' : ' It cannot open them.'}
        </span>
      )}
      {empty && ask?.kind !== 'phrase' && (
        <Row label="Needs">{fmtBytes(view.total)}</Row>
      )}
      {!empty && !view.on && <span className="text-sm text-slate-500">Off. New changes are not uploaded. What is stored stays.</span>}
      {!empty && <Row label={view.on ? 'Uses' : 'Stored'}>{space}</Row>}
      {view.on && (view.done < view.total || reason) && (
        <div className="flex flex-col gap-2 rounded-lg bg-slate-100/50 p-3">
          <div className="flex items-center justify-between gap-2">
            <span className="text-sm text-slate-800">{reason ? `Uploading: ${reason}` : 'Uploading'}</span>
            <span className="shrink-0 text-xs text-slate-500">
              {fmtBytes(view.done)} of {fmtBytes(view.total)}
            </span>
          </div>
          <Bar label="Uploading" done={view.done} total={view.total} />
        </div>
      )}
      {ask?.kind === 'phrase' ? (
        <RecoveryPhrase
          nodes={nodes}
          selfName={selfName}
          create={{
            words: ask.words,
            onEnd: (saved) => {
              setAsk(null);
              if (saved) void run(() => api.setNodeStorage(id, true));
            },
          }}
        />
      ) : ask?.kind === 'update' ? (
        <Confirm tone="plain" title={`Update ${n.name} first`} onNo={() => setAsk(null)}>
          <span className={text}>It runs an older Octo, which deletes everything it stores when storage is turned off.</span>
        </Confirm>
      ) : ask?.kind === 'delete' ? (
        <Confirm tone="remove" title={`Delete stored files on ${n.name}?`} yes="Delete" onNo={() => setAsk(null)} onYes={remove}>
          <LossList loss={ask.loss} members={nodes.filter((x) => x.node_id !== id && (x.is_self || x.private === 'full')).map((x) => (x.is_self ? selfName : x.name))} />
          {view.used !== null && <span className={text}>Frees {fmtBytes(view.used)}.</span>}
        </Confirm>
      ) : (
        !view.on && !empty && (
          <div>
            <button
              disabled={busy || !view.reachable}
              onClick={() => void askDelete()}
              className="flex h-9 shrink-0 items-center rounded-lg border border-red-200 px-3 text-sm text-red-400 hover:bg-red-50 disabled:opacity-40 max-md:h-11"
            >
              Delete stored files...
            </button>
          </div>
        )
      )}
      {error && <span role="alert" className="text-sm text-red-500">{error}</span>}
    </section>
  );
}

const count = (k: number, one: string) => `${k} ${one}${k === 1 ? '' : 's'}`;

/** What is lost for good first, then what stays. */
function LossList({ loss, members }: { loss: OnlyThere; members: string[] }) {
  const names = members.length > 1 ? `${members.slice(0, -1).join(', ')} and ${members[members.length - 1]}` : members[0];
  return (
    <ul className={list}>
      {loss.files > 0 && (
        <li>
          Lost for good: {count(loss.files, 'file')}, {fmtBytes(loss.bytes)}, stored only here
        </li>
      )}
      {loss.old > 0 && <li>Lost for good: {count(loss.old, 'deleted or replaced file')}, stored only here</li>}
      {names && <li>The files on {names} stay</li>}
    </ul>
  );
}
