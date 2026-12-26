import { useState } from 'react';
import { api } from '../api/client';
import type { PublicStorageView } from '../api/types';
import { btn } from '../lib/cardStyles';
import { errMsg } from '../lib/format';
import { Row } from './Card';
import { Bar } from './StoreCopies';
import { fmtBytes } from './Transfers';

/** Whether a device keeps every Public file. Turned off, its files stay as ordinary ones. */
export function PublicStorage({ id, name, view, onChanged }: { id: string; name: string; view: PublicStorageView; onChanged: () => Promise<void> }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const turn = async () => {
    setBusy(true);
    setError(null);
    try {
      await api.setPublicStorage(id, !view.on);
    } catch (e) {
      setError(errMsg(e));
    }
    await onChanged();
    setBusy(false);
  };
  const of = `${fmtBytes(view.done)} of ${fmtBytes(view.total)}`;
  return (
    <section aria-label="Public storage" className="flex flex-col gap-3">
      <div className="flex items-center gap-3">
        <h3 className="min-w-0 flex-1 text-sm font-semibold text-slate-800">Public</h3>
        <button disabled={busy} onClick={() => void turn()} className={`${btn} disabled:opacity-40`}>
          {view.on ? 'Turn off' : 'Turn on'}
        </button>
      </div>
      {view.on ? (
        <>
          <Row label="Uses">{fmtBytes(view.done)}</Row>
          {view.done < view.total && (
            <div className="flex flex-col gap-2 rounded-lg bg-slate-100/50 p-3">
              <div className="flex items-center justify-between gap-2">
                <span className="text-sm text-slate-800">Getting files</span>
                <span className="text-xs text-slate-500">{of}</span>
              </div>
              <Bar label="Getting files" done={view.done} total={view.total} color="bg-indigo-500" />
            </div>
          )}
        </>
      ) : (
        <>
          <span className="text-sm text-slate-500">
            {name} will keep every Public file, so your devices get them when the others are off.
          </span>
          <Row label="Needs">{fmtBytes(view.total)}</Row>
        </>
      )}
      {error && (
        <span role="alert" className="text-sm text-red-500">
          {error}
        </span>
      )}
    </section>
  );
}
