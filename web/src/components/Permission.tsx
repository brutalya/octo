import type React from 'react';

/** A permission: title, one line of meaning, and a switch. The checkbox keeps its own label. */
export function Permission({
  icon, title, detail, label, checked, disabled = false, onChange, id,
}: {
  icon: React.ReactNode;
  title: string;
  detail: string;
  label: string;
  checked: boolean;
  disabled?: boolean;
  onChange: (on: boolean) => void;
  id?: string;
}) {
  return (
    <label className={`flex items-start gap-3 rounded-lg bg-slate-100/50 p-3 ${disabled ? 'opacity-40' : 'cursor-pointer'}`}>
      <span className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="flex items-center gap-1.5 text-sm font-medium text-slate-800">
          {icon}
          {title}
        </span>
        <span className="text-xs text-slate-500">{detail}</span>
      </span>
      <input
        type="checkbox"
        id={id}
        aria-label={label}
        checked={checked}
        disabled={disabled}
        onChange={(e) => onChange(e.target.checked)}
        className="peer sr-only"
      />
      <span
        aria-hidden="true"
        className="relative mt-0.5 h-5 w-9 shrink-0 rounded-full bg-slate-300 transition-colors after:absolute after:left-0.5 after:top-0.5 after:h-4 after:w-4 after:rounded-full after:bg-slate-700 after:transition-transform peer-checked:bg-indigo-500 peer-checked:after:translate-x-4 peer-checked:after:bg-slate-50 peer-focus-visible:ring-2 peer-focus-visible:ring-indigo-300"
      />
    </label>
  );
}
