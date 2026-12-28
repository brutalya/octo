import { useEffect, useRef, useState } from 'react';
import { Dialog } from './Dialog';
import { readFrame } from '../lib/camera';
import { classifyCode } from '../lib/relay';

const EVERY = 200;

function why(e: unknown): string {
  const name = e instanceof Error ? e.name : '';
  if (name === 'NotAllowedError') return 'Octo may not use the camera. Allow it in the settings of this device, or paste the code.';
  if (name === 'NotFoundError') return 'This device has no camera. Paste the code instead.';
  return 'The camera does not start. Paste the code instead.';
}

/** Looks through the camera for a code of Octo. The camera is off again once this is gone. */
export function ScanDialog({ onCode, onClose }: { onCode: (code: string) => void; onClose: () => void }) {
  const video = useRef<HTMLVideoElement>(null);
  const [error, setError] = useState<string | null>(null);
  const [other, setOther] = useState(false);
  const found = useRef(onCode);
  useEffect(() => {
    found.current = onCode;
  });

  useEffect(() => {
    let stopped = false;
    let stream: MediaStream | null = null;
    let timer: ReturnType<typeof setTimeout>;
    const canvas = document.createElement('canvas');
    const look = () => {
      const text = video.current && readFrame(video.current, canvas);
      const kind = text ? classifyCode(text) : 'empty';
      if (text && (kind === 'device' || kind === 'relay')) {
        found.current(text);
        return;
      }
      if (text) setOther(true);
      timer = setTimeout(look, EVERY);
    };
    const start = async () => {
      try {
        const s = await navigator.mediaDevices.getUserMedia({ video: { facingMode: 'environment' }, audio: false });
        stream = s;
        if (stopped || !video.current) {
          s.getTracks().forEach((t) => t.stop());
          return;
        }
        video.current.srcObject = s;
        await video.current.play();
        if (!stopped) look();
      } catch (e) {
        if (!stopped) setError(why(e));
      }
    };
    void start();
    return () => {
      stopped = true;
      clearTimeout(timer);
      stream?.getTracks().forEach((t) => t.stop());
    };
  }, []);

  return (
    <Dialog title="Scan QR code" onClose={onClose}>
      {error ? (
        <p role="alert" className="text-sm text-red-500">{error}</p>
      ) : (
        <div className="relative min-h-64 flex-1 overflow-hidden rounded-lg bg-slate-50">
          <video ref={video} muted playsInline aria-label="Camera" className="absolute inset-0 h-full w-full object-cover" />
          <div aria-hidden="true" className="absolute inset-0 flex items-center justify-center">
            <div className="aspect-square w-2/3 max-w-72 rounded-2xl border-[3px] border-indigo-500" />
          </div>
        </div>
      )}
      {other && !error && <p role="status" className="text-sm text-slate-500">This is not a code from Octo.</p>}
    </Dialog>
  );
}
