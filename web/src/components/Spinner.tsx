import { Loader2 } from 'lucide-react';

/** Something is under way; the text beside it says what. */
export function Spinner() {
  return <Loader2 size={13} aria-hidden="true" className="shrink-0 animate-spin text-slate-400 motion-reduce:animate-none" />;
}
