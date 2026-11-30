import { useEffect, useState } from 'react';
import { Monitor, X } from 'lucide-react';
import { useSharesStore } from '../stores/shares';
import { useNodesStore } from '../stores/nodes';
import { nodeName } from '../lib/shareTree';

/** What is being shared: a Private path in place, a new empty folder, or a unit already shared. */
export type ShareTarget = { kind: 'path'; path: string; dir: boolean } | { kind: 'new' } | { kind: 'unit'; id: string };

const baseName = (p: string) => p.slice(p.lastIndexOf('/') + 1);

/** Pick the devices (only those that are Mine) a Private folder or file is shared with. */
export function ShareDialog({ target, onClose }: { target: ShareTarget; onClose: () => void }) {
  const nodes = useNodesStore((s) => s.nodes);
  const unit = useSharesStore((s) => (target.kind === 'unit' ? s.units.find((u) => u.id === target.id) : undefined));
  const [picked, setPicked] = useState<Set<string>>(new Set());
  const [name, setName] = useState('');
  const [removing, setRemoving] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const error = useSharesStore((s) => s.error);
  // An error from before the dialog opened is not about it.
  useEffect(() => useSharesStore.setState({ error: null }), []);

  useEffect(() => {
    const onKey =(e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('keydown', onKey);
    return () => document.removeEventListener('keydown', onKey);
  }, [onClose]);

  const me = nodes.find((n) => n.is_self)?.node_id ?? null;
  const members = new Set(unit?.members ?? []);
  // Devices that are Mine, plus members this device does not list (yet).
  const ids = [
    ...nodes.filter((n) => !n.is_self && n.trust === 'full').map((n) => n.node_id),
    ...[...members].filter((m) => m !== me && !nodes.some((n) => n.node_id === m)),
  ];
  const title =
    target.kind === 'new' ? 'New shared folder' : `Share ${target.kind === 'path' ? baseName(target.path) : (unit?.name ?? '')}`;
  const what = (target.kind === 'unit' ? unit?.kind === 'file' : target.kind === 'path' && !target.dir) ? 'file' : 'folder';

  const toggle = (id: string, on: boolean) => {
    if (target.kind !== 'unit') {
      setPicked((p) => {
        const next = new Set(p);
        if (on) next.add(id);
        else next.delete(id);
        return next;
      });
      return;
    }
    if (on) void useSharesStore.getState().addMember(target.id, id);
    else setRemoving(id);
  };

  const submit = async () => {
    if (target.kind === 'unit') return onClose();
    setBusy(true);
    const what = target.kind === 'path' ? { from_path: target.path } : { name: name.trim() };
    const u = await useSharesStore.getState().share(what, [...picked]);
    setBusy(false);
    if (u) onClose();
  };
  const ready = target.kind === 'unit' || (picked.size > 0 && (target.kind === 'path' || name.trim() !== ''));

  const btn = 'h-10 rounded-lg px-4 text-sm max-md:h-12';
  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center p-4 max-md:p-0">
      <div className="absolute inset-0 bg-slate-900/30" onClick={onClose} />
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="share-title"
        className="relative flex max-h-[85vh] w-full max-w-sm flex-col gap-4 overflow-y-auto rounded-xl border border-slate-200 bg-white p-5 shadow-xl max-md:h-full max-md:max-h-none max-md:max-w-none max-md:rounded-none max-md:border-0 max-md:p-4"
      >
        <div className="flex items-center justify-between gap-2">
          <h2 id="share-title" className="truncate text-base font-semibold text-slate-800">
            {title}
          </h2>
          <button
            aria-label="Close"
            onClick={onClose}
            className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg text-slate-500 hover:bg-slate-100 hover:text-slate-800 max-md:h-11 max-md:w-11"
          >
            <X size={16} />
          </button>
        </div>
        {target.kind === 'new' && (
          <input
            autoFocus
            aria-label="Folder name"
            placeholder="Folder name"
            value={name}
            onChange={(e) => setName(e.target.value)}
            className="h-10 rounded-lg border border-slate-300 px-3 text-sm text-slate-800 outline-none focus:border-indigo-500 max-md:h-12"
          />
        )}
        {ids.length === 0 ? (
          <p className="text-sm text-slate-500">No other device is Mine. Change that in Settings → Network.</p>
        ) : (
          <ul className="flex flex-col divide-y divide-slate-200 rounded-lg border border-slate-200">
            {ids.map((id) => {
              const n = nodes.find((x) => x.node_id === id);
              const label = nodeName(id, nodes);
              const checked = target.kind === 'unit' ? members.has(id) : picked.has(id);
              return (
                <li key={id} className="flex flex-col">
                  <label className="flex cursor-pointer items-center gap-3 px-3 py-2.5 max-md:py-3.5">
                    <Monitor size={16} className="shrink-0 text-slate-500" />
                    <span className="min-w-0 flex-1 truncate text-sm text-slate-800">{label}</span>
                    {n && !n.online && <span className="text-xs text-slate-400">Offline</span>}
                    <input
                      type="checkbox"
                      aria-label={label}
                      checked={checked}
                      onChange={(e) => toggle(id, e.target.checked)}
                      className="h-4 w-4 shrink-0 accent-indigo-500 max-md:h-5 max-md:w-5"
                    />
                  </label>
                  {removing === id && unit && (
                    <div className="flex flex-wrap gap-2 bg-red-50 px-3 py-2">
                      <button
                        onClick={() => {
                          setRemoving(null);
                          void useSharesStore.getState().removeMember(unit.id, id);
                        }}
                        className="h-9 rounded-md bg-red-500 px-3 text-sm font-medium text-slate-50 hover:bg-red-600 max-md:h-11"
                      >
                        Remove {label} from this {what}
                      </button>
                      <button onClick={() => setRemoving(null)} className="h-9 rounded-md px-3 text-sm text-slate-600 hover:bg-red-100 max-md:h-11">
                        Cancel
                      </button>
                    </div>
                  )}
                </li>
              );
            })}
          </ul>
        )}
        {error && (
          <p role="alert" className="text-sm text-red-500">
            {error}
          </p>
        )}
        <div className="flex justify-end gap-2">
          {target.kind !== 'unit' && (
            <button onClick={onClose} className={`${btn} text-slate-600 hover:bg-slate-100`}>
              Cancel
            </button>
          )}
          <button
            disabled={!ready || busy}
            onClick={() => void submit()}
            className={`${btn} bg-indigo-500 font-semibold text-slate-50 hover:bg-indigo-400 disabled:opacity-40`}
          >
            {target.kind === 'unit' ? 'Done' : 'Share'}
          </button>
        </div>
      </div>
    </div>
  );
}
