/** One of a few choices, side by side. */
export function Segmented<T extends string>({ label, value, options, onChange, tight = false }: {
  label: string;
  value: T;
  options: { value: T; label: string }[];
  onChange: (v: T) => void;
  /** Narrower on a phone, to fit next to a row's label. */
  tight?: boolean;
}) {
  return (
    <div role="group" aria-label={label} className="flex w-fit shrink-0 overflow-hidden rounded-lg border border-slate-200">
      {options.map((o) => (
        <button
          key={o.value}
          type="button"
          aria-pressed={o.value === value}
          onClick={() => o.value !== value && onChange(o.value)}
          className={`h-9 px-3.5 text-sm max-md:h-11 ${tight ? 'max-md:px-2.5 max-[380px]:px-2' : ''} ${o.value === value ? 'bg-slate-100 text-slate-800' : 'text-slate-500 hover:text-slate-800'}`}
        >
          {o.label}
        </button>
      ))}
    </div>
  );
}
