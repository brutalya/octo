import { useEffect, useId, useRef, type ReactNode } from 'react';
import { X } from 'lucide-react';
import { useBack } from '../lib/back';

/** The open dialogs, the one on top last: Escape is for that one only. */
const open: string[] = [];

/** A window over the page: a card on a desktop, the whole screen on a phone. */
export function Dialog({ title, danger = false, onClose, onEscape = onClose, children }: {
  title: string;
  danger?: boolean;
  onClose: () => void;
  /** Escape while something is open inside the dialog. */
  onEscape?: () => void;
  children: ReactNode;
}) {
  useBack(true, onClose);
  const id = useId();
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const before = document.activeElement;
    // A field with autoFocus has it already.
    if (!box.current?.contains(before)) box.current?.focus();
    return () => {
      if (before instanceof HTMLElement) before.focus();
    };
  }, []);

  // Another step of the same dialog: the control that had the focus may be gone.
  useEffect(() => {
    if (!box.current?.contains(document.activeElement)) box.current?.focus();
  }, [title]);

  useEffect(() => {
    open.push(id);
    return () => {
      open.splice(open.indexOf(id), 1);
    };
  }, [id]);

  // On window in the capture phase: Escape closes this dialog only, not Settings under it.
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || open[open.length - 1] !== id) return;
      e.stopPropagation();
      onEscape();
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  }, [id, onEscape]);

  return (
    <div className="fixed inset-0 z-40 flex items-center justify-center p-4 max-md:p-0">
      <div className="absolute inset-0 bg-slate-900/30" onClick={onClose} />
      <div
        ref={box}
        tabIndex={-1}
        role="dialog"
        aria-modal="true"
        aria-labelledby={id}
        className={`relative flex max-h-[85vh] w-full max-w-md flex-col gap-4 overflow-y-auto rounded-xl border bg-white p-5 shadow-xl outline-none max-md:h-full max-md:max-h-none max-md:max-w-none max-md:rounded-none max-md:border-0 max-md:p-4 ${danger ? 'border-red-400' : 'border-slate-200'}`}
      >
        <div className="flex items-center justify-between gap-2">
          <h2 id={id} className={`min-w-0 break-words text-base font-semibold ${danger ? 'text-red-500' : 'text-slate-800'}`}>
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
        {children}
      </div>
    </div>
  );
}
