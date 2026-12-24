import { useEffect, useState } from 'react';
import { api } from '../api/client';
import { RemoveButton, Row } from './Card';
import { SshForm } from './SshForm';
import { btn, card } from '../lib/cardStyles';
import { formatAddress, shortKey } from '../lib/sshAddress';
import { useNodesStore } from '../stores/nodes';
import { sshLine, sshOf, useSshStore, viaOf, type SshDevice } from '../stores/ssh';
import { useViewStore } from '../stores/view';
import type { NodeInfo } from '../api/types';

const reload = (from: NodeInfo) => void useSshStore.getState().loadFrom(from);

async function remove(d: SshDevice): Promise<void> {
  await api.sshRemove(viaOf(d.from), d.host.id);
  useSshStore.getState().drop(d.from, d.host.id);
}

function SshRows({ d }: { d: SshDevice }) {
  const [editing, setEditing] = useState(false);
  // A new key can be trusted there without saving the form.
  const close = () => {
    setEditing(false);
    reload(d.from);
  };
  return (
    <>
      <Row label="SSH" action={<button onClick={() => setEditing(true)} className={btn}>Edit</button>}>
        <span className="min-w-0 break-words">{sshLine(d)}</span>
      </Row>
      {d.host.host_key && (
        <Row label="Host key">
          <span title={d.host.host_key} className="font-mono text-xs">{shortKey(d.host.host_key)}</span>
        </Row>
      )}
      {editing && <SshForm title={`SSH access to ${d.host.name}`} edit={d} onClose={close} onSaved={close} />}
    </>
  );
}

/** A server known by SSH only. */
export function SshPage({ d }: { d: SshDevice }) {
  return (
    <div className="flex min-h-0 flex-1 flex-col">
      <div className="flex flex-col border-b border-slate-200 bg-white px-4 pt-2 max-md:px-2 max-md:pt-0">
        <h1 className="truncate text-sm font-semibold text-slate-800 max-md:hidden">{d.host.name}</h1>
        <span className="truncate text-xs text-slate-500 max-md:hidden">
          SSH {formatAddress(d.host)} · from {d.from.name}
        </span>
        <div role="tablist" aria-label={d.host.name} className="-mb-px mt-1.5 flex gap-1">
          <button role="tab" aria-selected className="flex h-10 items-center border-b-2 border-indigo-500 px-3 text-sm font-medium text-slate-800">
            Overview
          </button>
        </div>
      </div>
      <div role="tabpanel" aria-label="Overview" className="min-h-0 flex-1 overflow-y-auto">
        <div className="mx-auto flex max-w-2xl flex-col gap-4 px-6 py-6 max-md:px-3 max-md:py-4">
          <section aria-label="Connection" className={card}>
            <h2 className="font-semibold text-slate-800">Connection</h2>
            <Row label="Relay">no</Row>
            <SshRows d={d} />
          </section>
          <RemoveButton
            label="Remove..."
            question={`Remove ${d.host.name}? ${d.from.name} forgets its address, sign-in and key. Nothing changes on the server.`}
            onRemove={async () => {
              await remove(d);
              useViewStore.getState().closePage();
            }}
          />
        </div>
      </div>
    </div>
  );
}

/** The SSH part of a network device's Connection card. */
export function SshAccess({ n }: { n: NodeInfo }) {
  const nodes = useNodesStore((s) => s.nodes);
  const hosts = useSshStore((s) => s.hosts);
  const [adding, setAdding] = useState(false);
  useEffect(() => void useSshStore.getState().load(), []);
  const ways = sshOf(n.node_id, nodes, hosts);
  return (
    <>
      {ways.map((d) => (
        <div key={d.key} className="flex flex-col gap-3">
          <SshRows d={d} />
          <RemoveButton
            label="Remove SSH access..."
            question={`Remove SSH access to ${n.name}? ${d.from.name} forgets its address, sign-in and key. ${n.name} stays in the network.`}
            onRemove={() => remove(d)}
          />
        </div>
      ))}
      {ways.length === 0 && (
        <Row label="SSH" action={<button onClick={() => setAdding(true)} className={btn}>Add SSH access</button>}>
          not set
        </Row>
      )}
      {adding && <SshForm title={`SSH access to ${n.name}`} device={n} onClose={() => setAdding(false)} onSaved={() => setAdding(false)} />}
    </>
  );
}
