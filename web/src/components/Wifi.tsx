import { useEffect, useState } from 'react';
import { api } from '../api/client';
import { errMsg } from '../lib/format';
import { btn } from '../lib/cardStyles';
import { useNodesStore } from '../stores/nodes';
import { Dot, Row } from './Card';
import { Segmented } from './Segmented';
import type { ConnectOver, LanView, LinkView, NodeInfo } from '../api/types';

const WAYS: { value: ConnectOver; label: string }[] = [
  { value: 'auto', label: 'Automatic' },
  { value: 'wifi', label: 'Wi-Fi' },
  { value: 'relay', label: 'Relay' },
];

/** Which way this device takes to another one. */
export function ConnectOverRow({ n, link }: { n: NodeInfo; link: LinkView }) {
  // Shown until the device list, which still says `from`, has it.
  const [chosen, setChosen] = useState<{ from: ConnectOver; to: ConnectOver } | null>(null);
  const [error, setError] = useState<string | null>(null);
  const choose = (over: ConnectOver) => {
    setChosen({ from: link.over, to: over });
    setError(null);
    api
      .setConnectOver(n.node_id, over)
      .then(() => useNodesStore.getState().load())
      .catch((e: unknown) => {
        setChosen(null);
        setError(errMsg(e));
      });
  };
  return (
    <>
      <Row label="Connect over">
        <Segmented label="Connect over" value={chosen?.from === link.over ? chosen.to : link.over} options={WAYS} onChange={choose} tight />
      </Row>
      {error && <span role="alert" className="text-sm text-red-500">{error}</span>}
    </>
  );
}

function wifiLine(name: string, l: LinkView): string {
  if (l.over === 'relay') return 'not used';
  if (l.wifi) return l.in_use === 'wifi' ? 'connected, in use' : 'connected';
  switch (l.wifi_problem) {
    case 'off_here':
      return 'off on this device';
    // It gave no address to connect to: a phone never does, it connects itself.
    case 'off_there':
      return `no connection from ${name}`;
    case 'unknown':
      return 'address not known yet';
    case 'elsewhere':
      return 'not on this network';
    case 'no_answer':
      return l.address ? `no answer from ${l.address}` : 'no answer';
    default:
      return 'not connected';
  }
}

export function WifiRow({ name, link }: { name: string; link: LinkView }) {
  return (
    <Row label="Wi-Fi">
      <Dot on={link.wifi && link.over !== 'relay'} />
      <span className="min-w-0 break-words">{wifiLine(name, link)}</span>
    </Row>
  );
}

/** Direct connections of this device itself. */
export function OwnWifiRow() {
  const [lan, setLan] = useState<LanView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    const ask = () => void api.lan().then((v) => live && setLan(v)).catch(() => {});
    ask();
    const tick = setInterval(ask, 5000);
    return () => {
      live = false;
      clearInterval(tick);
    };
  }, []);
  if (!lan) return null;
  const turn = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.patchSettings({ lan: !lan.on });
      setLan(await api.lan());
    } catch (e) {
      setError(errMsg(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <>
      <Row
        label="Wi-Fi"
        action={<button disabled={busy} onClick={() => void turn()} className={`${btn} disabled:opacity-40`}>{lan.on ? 'Turn off' : 'Turn on'}</button>}
      >
        <Dot on={lan.on && !lan.error} />
        <span className="min-w-0 break-words">{!lan.on ? 'off' : (lan.error ?? (lan.port ? `on, port ${lan.port}` : 'on'))}</span>
      </Row>
      {error && <span role="alert" className="text-sm text-red-500">{error}</span>}
    </>
  );
}
