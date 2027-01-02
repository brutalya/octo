import { useEffect, useState } from 'react';
import { api } from '../api/client';
import { RemoveButton, Row } from './Card';
import { NodeCard } from './NodeCard';
import { RelayCard } from './RelayCard';
import { SshForm } from './SshForm';
import { btn, card } from '../lib/cardStyles';
import { formatAddress, shortKey } from '../lib/sshAddress';
import { atWork, useNodeRunsStore } from '../stores/nodeRuns';
import { useNodesStore } from '../stores/nodes';
import { signInKey, sshLine, sshOf, useSshStore, viaOf, type SshDevice } from '../stores/ssh';
import { usePortsStore } from '../stores/ports';
import { useTerminalsStore } from '../stores/terminals';
import { useViewStore, type DeviceTab } from '../stores/view';
import { DeviceTabs } from './DeviceTabs';
import { WebPorts } from './WebPorts';
import type { NodeInfo } from '../api/types';

const reload = (from: NodeInfo) => void useSshStore.getState().loadFrom(from);

async function remove(d: SshDevice): Promise<void> {
  await api.sshRemove(viaOf(d.from), d.host.id);
  useSshStore.getState().drop(d.from, d.host.id);
  useTerminalsStore.getState().forget(d.key);
  usePortsStore.getState().forget(d.key);
}

/** Something is being done on the server: its entry is needed until that ends. */
const useAtWork = (id: string) => useNodeRunsStore((s) => atWork(s.runs[id]));

function SshRows({ d }: { d: SshDevice }) {
  const work = useAtWork(d.host.id);
  const [editing, setEditing] = useState(false);
  // A new key can be trusted there without saving the form.
  const close = () => {
    setEditing(false);
    reload(d.from);
  };
  return (
    <>
      <Row label="SSH" action={<button disabled={work} onClick={() => setEditing(true)} className={`${btn} disabled:opacity-40`}>Edit</button>}>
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
export function SshPage({ d, tab }: { d: SshDevice; tab: DeviceTab }) {
  const work = useAtWork(d.host.id);
  return (
    <DeviceTabs name={d.host.name} how={`SSH ${formatAddress(d.host)} · from ${d.from.name}`} tabs={['overview']} tab={tab} ways={[d]}>
      {() => (
        <>
          {d.from.is_self && <NodeCard key={`node ${signInKey(d)}`} d={d} />}
          {d.from.is_self && <RelayCard key={`relay ${signInKey(d)}`} d={d} />}
          <section aria-label="Connection" className={card}>
            <h2 className="font-semibold text-slate-800">Connection</h2>
            <Row label="Relay">no</Row>
            <SshRows d={d} />
          </section>
          <WebPorts key={formatAddress(d.host)} d={d} />
          <RemoveButton
            label="Remove..."
            disabled={work}
            question={`Remove ${d.host.name}? ${d.from.name} forgets its address, sign-in and key. Nothing changes on the server.`}
            onRemove={async () => {
              await remove(d);
              useViewStore.getState().closePage();
            }}
          />
        </>
      )}
    </DeviceTabs>
  );
}

/** The SSH part of a network device's Connection card. */
export function SshAccess({ n }: { n: NodeInfo }) {
  const nodes = useNodesStore((s) => s.nodes);
  const hosts = useSshStore((s) => s.hosts);
  const [adding, setAdding] = useState(false);
  const runs = useNodeRunsStore((s) => s.runs);
  useEffect(() => void useSshStore.getState().load(), []);
  const ways = sshOf(n.node_id, nodes, hosts);
  return (
    <>
      {ways.map((d) => (
        <div key={d.key} className="flex flex-col gap-3">
          <SshRows d={d} />
          <RemoveButton
            label="Remove SSH access..."
            disabled={atWork(runs[d.host.id])}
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
