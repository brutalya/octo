import { useSyncExternalStore } from 'react';

/**
 * Which page in a frame `history.back()` would step back. The window has one history for Octo and
 * all its frames, and a frame of another origin tells only that it loaded. When in doubt there is
 * no way back: a step too many would move another frame, or Octo itself.
 */
let trail: string[] = [];
let length = 0;
let asked = false;
const listeners = new Set<() => void>();

function become(next: string[]): void {
  trail = next;
  listeners.forEach((l) => l());
}

/** Octo went to another entry of its own. */
export function octoMoved(): void {
  length = window.history.length;
  asked = false;
  if (trail.length > 0) become([]);
}

/** The first page of a frame: that makes no entry. */
export function frameStarted(): void {
  length = window.history.length;
}

/** The frame `id` shows another page. */
export function frameMoved(id: string): void {
  // A new entry is added, or takes the place of several. One that takes the place of a single
  // one looks like a page that loads itself anew, and like a step back.
  const added = window.history.length !== length;
  length = window.history.length;
  if (added && !asked) become([...trail, id]);
  else if (trail.at(-1) === id) become(trail.slice(0, -1));
  asked = false;
}

export function frameBack(): void {
  asked = true;
  window.history.back();
}

export function useCanGoBack(id: string): boolean {
  return useSyncExternalStore(
    (l) => {
      listeners.add(l);
      return () => listeners.delete(l);
    },
    () => trail.at(-1) === id,
  );
}
