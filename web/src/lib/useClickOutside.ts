import { useEffect, type RefObject } from 'react';
import { useBack } from './back';

/** While `active`, calls `onClose` on a pointerdown outside `ref`, on Escape or on back. */
export function useClickOutside(ref: RefObject<HTMLElement | null>, active: boolean, onClose: () => void): void {
  useBack(active, onClose);
  useEffect(() => {
    if (!active) return;
    const onDown = (e: PointerEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') onClose();
    };
    document.addEventListener('pointerdown', onDown);
    document.addEventListener('keydown', onKey);
    return () => {
      document.removeEventListener('pointerdown', onDown);
      document.removeEventListener('keydown', onKey);
    };
  }, [ref, active, onClose]);
}
