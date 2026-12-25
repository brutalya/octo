import { useRef, useState, type ReactNode } from 'react';
import { Check, ChevronDown, FolderOpen } from 'lucide-react';
import { useBack } from '../lib/back';
import type { SshKeyFile } from '../api/types';

const icon = 'flex h-full w-9 shrink-0 items-center justify-center rounded-lg text-slate-500 hover:text-slate-800 disabled:opacity-40 max-md:w-11';

interface Props {
  value: string;
  /** The keys found on the device that connects. */
  keys: SshKeyFile[];
  open: boolean;
  onOpen: (open: boolean) => void;
  onChange: (path: string) => void;
  /** Asks for a file in the native dialog; absent where there is none. */
  onPick?: () => Promise<void>;
}

/** The path of a key file: typed, chosen from the keys found, or picked as a file. */
export function KeyFile({ value, keys, open, onOpen, onChange, onPick }: Props): ReactNode {
  const [picking, setPicking] = useState(false);
  const toggle = useRef<HTMLButtonElement>(null);
  const pick = async () => {
    setPicking(true);
    await onPick?.();
    setPicking(false);
  };
  const shown = open && keys.length > 0;
  useBack(shown, () => onOpen(false));
  return (
    <>
      <div className={`flex h-10 items-center rounded-lg border bg-slate-50 pr-1 focus-within:border-indigo-500 max-md:h-12 ${shown ? 'border-indigo-500' : 'border-slate-200'}`}>
        <input
          aria-label="Key file"
          value={value}
          autoComplete="off"
          autoCapitalize="none"
          spellCheck={false}
          placeholder="Path to the key"
          onChange={(e) => onChange(e.target.value)}
          className="h-full min-w-0 flex-1 bg-transparent pl-3 font-mono text-sm text-slate-800 outline-none placeholder:text-slate-400 max-md:text-base"
        />
        {keys.length > 0 && (
          <button ref={toggle} type="button" aria-label="Keys in ~/.ssh" title="Keys in ~/.ssh" aria-expanded={shown} onClick={() => onOpen(!open)} className={icon}>
            <ChevronDown size={16} />
          </button>
        )}
        {onPick && (
          <button type="button" aria-label="Choose file" title="Choose file" disabled={picking} onClick={() => void pick()} className={icon}>
            <FolderOpen size={16} />
          </button>
        )}
      </div>
      {shown && (
        <div role="group" aria-label="Keys in ~/.ssh" className="flex max-h-60 flex-col overflow-y-auto rounded-lg border border-slate-300 p-1">
          {keys.map((k) => (
            <button
              key={k.path}
              type="button"
              aria-pressed={k.path === value}
              onClick={() => {
                onChange(k.path);
                onOpen(false);
                toggle.current?.focus();
              }}
              className={`flex min-h-9 shrink-0 items-center gap-2.5 rounded-md px-2.5 text-left hover:bg-slate-100 max-md:min-h-12 ${k.path === value ? 'bg-slate-100' : ''}`}
            >
              <span className="w-4 shrink-0 text-indigo-500">{k.path === value && <Check size={16} />}</span>
              <span className="min-w-0 flex-1 truncate font-mono text-[13px] text-slate-800 max-md:text-[15px]">{k.path.replace(/^~\/\.ssh\//, '')}</span>
              {k.kind && <span className="text-xs text-slate-500">{k.kind}</span>}
            </button>
          ))}
        </div>
      )}
    </>
  );
}
