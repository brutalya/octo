import { useMemo } from 'react';
import encodeQR from 'qr';

/** `text` as a QR code: dark on white in every theme, so that any scanner reads it. */
export function QrCode({ text, label }: { text: string; label: string }) {
  const rows = useMemo(() => encodeQR(text, 'raw', { ecc: 'low', border: 4 }), [text]);
  const d = rows.flatMap((row, y) => row.flatMap((dark, x) => (dark ? [`M${x} ${y}h1v1h-1z`] : []))).join('');
  return (
    <div className="self-center overflow-hidden rounded-lg" style={{ background: '#fff' }}>
      <svg role="img" aria-label={label} viewBox={`0 0 ${rows.length} ${rows.length}`} shapeRendering="crispEdges" className="block h-64 w-64 max-md:h-72 max-md:w-72">
        <path fill="#111" d={d} />
      </svg>
    </div>
  );
}
