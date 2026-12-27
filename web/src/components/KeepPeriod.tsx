import { useEffect, useState } from 'react';
import { api } from '../api/client';
import { errMsg } from '../lib/format';
import { Confirm } from './DeviceControls';

const DAYS = [0, 7, 30, 90];
const label = (d: number) => (d === 0 ? 'Do not keep' : `${d} days`);

/** How long every device keeps deleted Public files and old versions. */
export function KeepPeriod() {
  const [days, setDays] = useState<number | null>(null);
  const [guest, setGuest] = useState(true);
  const [ask, setAsk] = useState<{ days: number; files: number } | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    const load = () => api.publicPeriod().then((d) => live && setDays(d), () => {});
    void load();
    api.network().then((v) => live && setGuest(v.guest === true), () => live && setGuest(false));
    return () => {
      live = false;
    };
  }, []);
  if (typeof days !== 'number') return null;

  const change = async (to: number) => {
    setAsk(null);
    setError(null);
    try {
      await api.setPublicPeriod(to);
      setDays(to);
    } catch (e) {
      setError(errMsg(e));
    }
  };
  const pick = async (to: number) => {
    if (to === days) return setAsk(null);
    if (to > days) return change(to);
    try {
      const files = await api.publicPeriodLoses(to);
      setAsk({ days: to, files });
    } catch (e) {
      setError(errMsg(e));
    }
  };

  return (
    <section className="flex flex-col gap-3 rounded-xl border border-slate-200 bg-white p-4">
      <label className="flex items-center gap-3">
        <span className="flex min-w-0 flex-1 flex-col gap-0.5">
          <span className="text-sm font-medium text-slate-800">Keep deleted files and old versions</span>
          <span className="text-xs text-slate-500">Applies on every device.</span>
        </span>
        <select
          aria-label="Keep deleted files and old versions"
          value={ask?.days ?? days}
          disabled={guest}
          onChange={(e) => void pick(Number(e.target.value))}
          className="h-11 shrink-0 rounded-lg border border-slate-300 bg-slate-50 px-3 text-sm text-slate-800 outline-none focus:border-indigo-500 disabled:opacity-40"
        >
          {DAYS.map((d) => (
            <option key={d} value={d}>
              {label(d)}
            </option>
          ))}
        </select>
      </label>
      {ask && (
        <Confirm
          tone="remove"
          title={ask.days === 0 ? 'Stop keeping them?' : `Keep them for ${ask.days} days instead of ${days}?`}
          yes="Change"
          onNo={() => setAsk(null)}
          onYes={() => void change(ask.days)}
        >
          <span className="text-[13px] leading-relaxed text-slate-700">
            {ask.files === 0
              ? 'Nothing is lost now.'
              : `${ask.files} ${ask.files === 1 ? 'file' : 'files'} deleted or replaced${ask.days === 0 ? '' : ` more than ${ask.days} days ago`} ${ask.files === 1 ? 'is' : 'are'} lost for good.`}
          </span>
        </Confirm>
      )}
      {error && (
        <span role="alert" className="text-sm text-red-500">
          {error}
        </span>
      )}
    </section>
  );
}
