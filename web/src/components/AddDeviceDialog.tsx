import { useEffect, useRef, useState, type ReactNode } from 'react';
import { api } from '../api/client';
import { useNodesStore } from '../stores/nodes';
import { sshKey } from '../stores/ssh';
import { useViewStore } from '../stores/view';
import { Dialog } from './Dialog';
import { NameForm } from './DeviceName';
import { JoinForm, PairingCard } from './Pairing';
import { Segmented } from './Segmented';
import { SshForm } from './SshForm';
import { errMsg } from '../lib/format';
import { GUEST_NOTE } from '../lib/pairing';
import { btn, primary } from '../lib/styles';
import { usePairing, type Pairing } from '../lib/usePairing';
import type { NetworkView, NodeInfo, SettingsView } from '../api/types';

const TITLE = 'Add device';
export type Way = 'relay' | 'ssh';
const WAYS: { value: Way; label: string }[] = [{ value: 'relay', label: 'Relay' }, { value: 'ssh', label: 'SSH' }];

interface Props {
  pairing: Pairing;
  /** Null until it is known. */
  net: NetworkView | null;
  selfName: string;
  members: NodeInfo[];
  error: string | null;
  onClose: () => void;
  way: Way;
  setWay: (way: Way) => void;
  /** Comes first: shown instead, and no code is asked for. */
  children?: ReactNode;
}

/** The dialog itself. Closing it leaves a code that is out valid; Cancel ends it. */
export function AddDevice({ pairing, net, selfName, members, error, onClose, way, setWay, children }: Props) {
  // In a network the code is what the dialog is for: ask for one unless a pairing already runs.
  const asked = useRef(false);
  const ready = !children && net !== null && net.joined && !net.guest && pairing.known;
  useEffect(() => {
    if (!ready || asked.current) return;
    asked.current = true;
    if (!pairing.active) void pairing.invite();
  }, [ready, pairing]);

  const toCreate = (code: string) => {
    onClose();
    useViewStore.getState().openCreate(code);
  };

  let content: ReactNode = null;
  if (children) {
    content = children;
  } else if (pairing.active) {
    content = <PairingCard bare pairing={pairing} selfName={selfName} members={members} onCancelled={onClose} />;
  } else if (net?.guest) {
    content = <p className="text-sm text-slate-500">{GUEST_NOTE}</p>;
  } else if (net?.joined && pairing.tried) {
    content = (
      <button disabled={pairing.asking} onClick={() => void pairing.invite()} className={`${primary} max-md:h-12`}>
        New code
      </button>
    );
  } else if (net && !net.joined && pairing.known) {
    content = (
      <>
        <JoinForm onJoin={(c) => pairing.join(c, selfName)} onRelayCode={toCreate} />
        <p className="text-sm text-slate-500">
          Is this your first device?{' '}
          <button onClick={() => toCreate('')} className="text-indigo-500 underline-offset-2 hover:underline">
            Create a network
          </button>
        </p>
      </>
    );
  } else if (net?.joined) {
    content = <p className="text-sm text-slate-500">Getting a code</p>;
  }

  const ways = !children && (
    <Segmented label="How to add" value={way} options={WAYS} onChange={setWay} />
  );
  if (way === 'ssh') {
    return (
      <SshForm
        title={TITLE}
        top={
          <>
            {ways}
            {pairing.pending && (
              <div role="status" className="flex items-center gap-3 rounded-lg border border-indigo-500 p-3 text-sm text-slate-800">
                <span className="min-w-0 flex-1 break-words">{pairing.pending.peer_name || 'The new device'} is waiting for your answer</span>
                <button onClick={() => setWay('relay')} className={`${btn} max-md:h-11`}>
                  Show
                </button>
              </div>
            )}
          </>
        }
        onClose={onClose}
        onSaved={(from, host) => {
          onClose();
          useViewStore.getState().openDevice(sshKey(from, host));
        }}
      />
    );
  }
  return (
    <Dialog title={TITLE} onClose={onClose}>
      {ways}
      {error && (
        <p role="alert" className="text-sm text-red-500">
          {error}
        </p>
      )}
      {content}
    </Dialog>
  );
}

/** Add device outside Settings (which has the dialog itself, over its own pairing). */
export function AddDeviceDialog() {
  const open = useViewStore((s) => s.adding);
  return open ? <Standalone /> : null;
}

const close = () => useViewStore.getState().openAdd(false);

function Standalone() {
  const nodes = useNodesStore((s) => s.nodes);
  const [net, setNet] = useState<NetworkView | null>(null);
  const [settings, setSettings] = useState<SettingsView | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [way, setWay] = useState<Way>('relay');
  const pairing = usePairing({
    setError,
    onEnd: (failed) => {
      // On the SSH way it would take the form along.
      if (!failed && way === 'relay') close();
    },
  });

  useEffect(() => {
    Promise.all([api.network(), api.settings()]).then(([n, s]) => {
      setSettings(s);
      setNet(n);
    }).catch((e: unknown) => setError(errMsg(e)));
  }, []);

  const self = nodes.find((n) => n.is_self);
  return (
    <AddDevice
      pairing={pairing}
      net={net}
      selfName={settings?.node_name || self?.name || 'this device'}
      members={nodes.filter((n) => !n.is_self)}
      error={error}
      onClose={close}
      way={way}
      setWay={setWay}
    >
      {settings?.node_name === null && (
        <div className="flex flex-col gap-1">
          <span className="text-xs text-slate-500">This device, as others see it</span>
          <NameForm
            initial={settings.suggested_name}
            label="Node name"
            submit="Save name"
            onSave={async (n) => setSettings(await api.patchSettings({ node_name: n }))}
          />
        </div>
      )}
    </AddDevice>
  );
}
