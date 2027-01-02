import { useState } from 'react';
import { Copy, Lock, SquareTerminal } from 'lucide-react';
import { Permission } from './Permission';
import { QrCode } from './QrCode';
import { ScanDialog } from './ScanDialog';
import { canScan } from '../lib/camera';
import { classifyCode, codeHost } from '../lib/relay';
import { area, btn, cancelBtn, card, primary } from '../lib/styles';
import type { Pairing } from '../lib/usePairing';
import type { NodeInfo } from '../api/types';

const privateIcon = <Lock size={13} className="text-violet-300" />;
const agentsIcon = <SquareTerminal size={13} className="text-indigo-500" />;

function clock(ms: number): string {
  const s = Math.max(0, Math.ceil(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** Where a running pairing is: the code, the numbers to compare, or waiting. */
export function PairingCard({
  pairing, selfName, members, bare = false, onCancelled = () => {},
}: {
  pairing: Pairing;
  selfName: string;
  /** The other devices of this network, whom a new device will meet. */
  members: NodeInfo[];
  /** Without a frame of its own (the dialog has one). */
  bare?: boolean;
  onCancelled?: () => void;
}) {
  const { mode, pending, left, trustPrivate, allowAgents } = pairing;
  const frame = bare ? '' : `${card} p-4`;
  const cancel = async () => {
    if (await pairing.cancel()) onCancelled();
  };
  if (pending) {
    const peer = pending.peer_name || 'The new device';
    return (
      <div className={`${bare ? '' : `${card} border-indigo-500 p-4`} flex flex-col gap-4`}>
        <div className="flex flex-col gap-1">
          <h3 className="font-semibold text-slate-800">Check and allow</h3>
          <p className="text-sm text-slate-500">Both screens must show the same number.</p>
        </div>
        <span className="text-center font-mono text-3xl tracking-[0.3em] text-slate-800">{pending.sas}</span>
        <div className="flex flex-col gap-2">
          <span className="text-xs font-semibold text-slate-500">What {peer} may do on {selfName}</span>
          {mode.kind === 'invite' && (
            <Permission
              icon={privateIcon}
              title="Mine"
              detail={`Private folders can be shared with ${peer}`}
              label="Trust private"
              checked={trustPrivate}
              onChange={pairing.setTrustPrivate}
            />
          )}
          <Permission
            icon={agentsIcon}
            title="Run agents here"
            detail={`${peer} can start Claude and Antigravity on ${selfName}`}
            label="Allow agents"
            checked={allowAgents}
            onChange={pairing.setAllowAgents}
          />
        </div>
        {mode.kind === 'invite' && members.length > 0 && (
          <div className="flex flex-col gap-1.5 rounded-lg border border-slate-200 bg-slate-50 p-3 text-xs">
            <span className="font-semibold text-slate-600">{peer} will also meet</span>
            <ul aria-label={`${peer} will also meet`} className="flex flex-col gap-1">
              {members.map((n) => (
                <li key={n.node_id} className="flex justify-between gap-3 text-slate-500">
                  <span className="truncate text-slate-700">{n.name}</span>
                  {trustPrivate && n.trust === 'full' ? (
                    <span className="text-violet-300">private files</span>
                  ) : (
                    <span>public files only</span>
                  )}
                </li>
              ))}
            </ul>
          </div>
        )}
        <div className="flex gap-2">
          <button aria-label="Reject" onClick={() => void pairing.answer(false)} className={`${btn} flex-1 max-md:h-11`}>
            Numbers differ
          </button>
          <button aria-label="Confirm" onClick={() => void pairing.answer(true)} className={`${primary} flex-1 max-md:h-11`}>
            Confirm
          </button>
        </div>
      </div>
    );
  }
  if (mode.kind === 'invite') {
    return (
      <div className={`${frame} flex flex-col gap-3`}>
        <p className="text-sm text-slate-600">
          On the new device open Add device and scan this code. It works once.
        </p>
        <QrCode text={mode.code} label="QR code to add a device" />
        <div className="flex items-center gap-3">
          <span className="text-sm text-slate-500">
            Valid <span className="tabular-nums">{clock(left)}</span>
          </span>
          <CopyCode key={mode.code} code={mode.code} />
        </div>
        <div className="flex items-center gap-3 border-t border-slate-200 pt-3">
          <span className="text-xs text-slate-400">Waiting for the other device</span>
          <button onClick={() => void cancel()} className={cancelBtn}>
            Cancel
          </button>
        </div>
      </div>
    );
  }
  if (mode.kind === 'finishing') return <div className={`${frame} text-sm text-slate-500`}>Waiting for the other device</div>;
  if (mode.kind === 'joining') {
    return (
      <div className={`${frame} flex items-center gap-3 text-sm text-slate-500`}>
        Connecting to the other device
        <button onClick={() => void cancel()} className={cancelBtn}>
          Cancel
        </button>
      </div>
    );
  }
  return null;
}

/** For a device without a camera. Where the browser gives no clipboard the code is shown. */
function CopyCode({ code }: { code: string }) {
  const [shown, setShown] = useState(false);
  const copy = async () => {
    try {
      await navigator.clipboard.writeText(code);
    } catch {
      setShown(true);
    }
  };
  if (shown) {
    return (
      <code className="min-w-0 flex-1 select-all break-all rounded-lg border border-slate-200 bg-slate-50 p-3 font-mono text-xs text-slate-800">
        {code}
      </code>
    );
  }
  return (
    <button onClick={() => void copy()} className={`${btn} ml-auto max-md:h-11`}>
      <Copy size={14} />
      Copy code
    </button>
  );
}

/** Takes the code another device shows. */
export function JoinForm({ onJoin, onRelayCode }: { onJoin: (code: string) => Promise<unknown>; onRelayCode: (code: string) => void }) {
  const [code, setCode] = useState('');
  const [scanning, setScanning] = useState(false);
  const [camera] = useState(canScan);
  const kind = classifyCode(code);
  const scanned = (c: string) => {
    setScanning(false);
    setCode(c);
    if (classifyCode(c) === 'device') void onJoin(c);
  };
  return (
    <>
      {scanning && <ScanDialog onCode={scanned} onClose={() => setScanning(false)} />}
      <ol className="flex flex-col gap-2.5 text-sm text-slate-600">
        <li className="flex gap-2.5">
          <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-slate-100 text-xs font-semibold text-slate-800">1</span>
          On a device already in the network open Add device.
        </li>
        <li className="flex gap-2.5">
          <span className="flex h-5 w-5 shrink-0 items-center justify-center rounded-full bg-slate-100 text-xs font-semibold text-slate-800">2</span>
          {camera ? 'Scan the code it shows, or copy it and paste it here.' : 'Copy the code it shows and paste it here.'}
        </li>
      </ol>
      {camera && (
        <button onClick={() => setScanning(true)} className={`${primary} max-md:h-11`}>
          Scan QR code
        </button>
      )}
      <textarea
        aria-label="Code from the other device"
        placeholder="Code from the other device"
        rows={3}
        value={code}
        onChange={(e) => setCode(e.target.value)}
        className={area}
      />
      {kind === 'device' && <span className="text-sm text-slate-500">Joins the network on {codeHost(code)}</span>}
      {kind === 'invalid' && <span className="text-sm text-slate-500">This is not a code from Octo.</span>}
      {kind === 'relay' && (
        <span className="flex flex-wrap items-center gap-x-2 text-sm text-slate-500">
          This is a relay code.
          <button
            onClick={() => onRelayCode(code)}
            className="text-indigo-500 underline-offset-2 hover:underline"
          >
            Create a network with it
          </button>
        </span>
      )}
      <button disabled={kind !== 'device'} onClick={() => void onJoin(code)} className={camera ? `${btn} max-md:h-11` : primary}>
        Join
      </button>
    </>
  );
}
