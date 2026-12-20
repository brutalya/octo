import { useEffect, useRef } from 'react';

const HOLD_MS = 500;

/**
 * Touch handlers that call `onLong` after a press held still for half a second; the tap that
 * ends such a press is swallowed (`wasLong` says so to the click handler).
 */
export function useLongPress(onLong: () => void) {
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  const fired = useRef(false);
  useEffect(() => () => clearTimeout(timer.current), []);
  const cancel = () => clearTimeout(timer.current);
  return {
    handlers: {
      onTouchStart: () => {
        fired.current = false;
        cancel();
        timer.current = setTimeout(() => {
          fired.current = true;
          onLong();
        }, HOLD_MS);
      },
      onTouchMove: cancel,
      onTouchEnd: cancel,
      onTouchCancel: cancel,
    },
    /** True once after a long press: the click that follows it is not a tap. */
    wasLong: () => {
      const f = fired.current;
      fired.current = false;
      return f;
    },
  };
}
