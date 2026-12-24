import { useEffect, useRef, useState } from 'react';
import { useBack } from '../lib/back';

/** Enter (or leaving the box) saves, Escape cancels (`null`). */
export function RenameBox({ label, initial, maxLength = 200, className = 'w-full', onDone }: {
  label: string; initial: string; maxLength?: number; className?: string; onDone: (name: string | null) => void;
}) {
  const [value, setValue] = useState(initial);
  const done = useRef(false);
  const box = useRef<HTMLInputElement>(null);
  useEffect(() => {
    box.current?.focus();
    box.current?.select();
  }, []);
  const finish = (name: string | null) => {
    if (done.current) return;
    done.current = true;
    onDone(name);
  };
  useBack(true, () => finish(null));
  return (
    <input
      ref={box}
      aria-label={label}
      value={value}
      maxLength={maxLength}
      onChange={(e) => setValue(e.target.value)}
      onKeyDown={(e) => {
        if (e.key === 'Enter') finish(value);
        if (e.key === 'Escape') finish(null);
      }}
      onBlur={() => finish(value)}
      className={`h-9 rounded-lg border border-indigo-500 bg-white px-2 text-sm text-slate-800 outline-none max-md:h-11 ${className}`}
    />
  );
}
