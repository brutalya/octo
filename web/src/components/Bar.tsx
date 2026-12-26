export function Bar({ label, done, total, color = 'bg-violet-400' }: { label: string; done: number; total: number; color?: string }) {
  const part = total ? Math.min(100, (done / total) * 100) : 0;
  return (
    <div
      role="progressbar"
      aria-label={label}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={Math.round(part)}
      className="h-1.5 overflow-hidden rounded-full bg-slate-200"
    >
      <div className={`h-full ${color}`} style={{ width: `${part}%` }} />
    </div>
  );
}
