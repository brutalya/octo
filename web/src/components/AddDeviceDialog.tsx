import { useEffect, useRef, useState } from 'react';
import { X } from 'lucide-react';
import { api } from '../api/client';
import { useNodesStore } from '../stores/nodes';
import { useViewStore } from '../stores/view';
import { JoinForm, PairingCard } from './Pairing';
import { useBack } from '../lib/back';
import { errMsg } from '../lib/format';
import { GUEST_NOTE } from '../lib/pairing';
import { primary } from '../lib/styles';
import { usePairing, type Pairing } from '../lib/usePairing';
import type { NetworkView, NodeInfo, SettingsView } from '../api/types';

interface Props {
  pairing: Pairing;
  /** Null until it is known. */
  net: NetworkView | null;
  selfName: string;
  members: NodeInfo[];
  error: string | null;
  onClose: () => void;
}

/** The dialog itself. Closing it leaves a code that is out valid; Cancel ends it. */
export function AddDevice({ pairing, net, selfName, members, error, onClose }: Props) {
  useBack(true, onClose);
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const before = document.activeElement;
    box.current?.focus();
    return () => {
      if (before instanceof HTMLElement) before.focus();
    };
  }, []);

  // On window in the capture phase: Escape closes this dialog only, not Settings under it.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.stopPropagation();
      onClose();
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [onClose]);

  const toCreate = () => {
    onClose();
    useViewStore.getState().openSettings(true);
  };

  let content = null;
  if (pairing.active) {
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
          <button onClick={toCreate} className="text-indigo-500 underline-offset-2 hover:underline">
            Create a network
          </button>
        </p>
      </>
    );
  }

  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center p-4 max-md:p-0">
      <div className="absolute inset-0 bg-slate-900/30" onClick={onClose} />
      <div
        ref={box}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-labelledby="add-device-title"
        className="relative flex max-h-[85vh] w-full max-w-md flex-col gap-4 overflow-y-auto rounded-xl border border-slate-200 bg-white p-5 shadow-xl outline-none max-md:h-full max-md:max-h-none max-md:max-w-none max-md:rounded-none max-md:border-0 max-md:p-4"
      >
        <div className="flex items-center justify-between gap-2">
          <h2 id="add-device-title" className="text-base font-semibold text-slate-800">
            Add device
          </h2>
          <button
            aria-label="Close"
            onClick={onClose}
            className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg text-slate-500 hover:bg-slate-100 hover:text-slate-800 max-md:h-11 max-md:w-11"
          >
            <X size={16} />
          </button>
        </div>
        {error && (
          <p role="alert" className="text-sm text-red-500">
            {error}
          </p>
        )}
        {content}
      </div>
    </div>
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
  const pairing = usePairing({
    setError,
    onEnd: (failed) => {
      if (!failed) close();
    },
  });

  useEffect(() => {
    Promise.all([api.network(), api.settings()]).then(([n, s]) => {
      setSettings(s);
      setNet(n);
    }).catch((e: unknown) => setError(errMsg(e)));
  }, []);

  // In a network the code is what the dialog is for: ask for one unless a pairing already runs.
  const asked = useRef(false);
  const ready = net !== null && net.joined && !net.guest && pairing.known;
  useEffect(() => {
    if (!ready || asked.current) return;
    asked.current = true;
    if (!pairing.active) void pairing.invite();
  }, [ready, pairing]);

  const self = nodes.find((n) => n.is_self);
  return (
    <AddDevice
      pairing={pairing}
      net={net}
      selfName={settings?.node_name || self?.name || 'this device'}
      members={nodes.filter((n) => !n.is_self)}
      error={error}
      onClose={close}
    />
  );
}
