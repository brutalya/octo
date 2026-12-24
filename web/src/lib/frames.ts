import { useSyncExternalStore } from 'react';

/**
 * Which page in a frame `history.back()` would step back. The window has one history for Octo and
 * all its frames, and a frame of another origin tells only that it loaded. When in doubt there is
 * no way back: a step too many would move another frame, or Octo itself.
 */
let trail: string[] = [];
/** Steps back that a new page would replace. */
let ahead = 0;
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
  ahead = 0;
  asked = false;
  if (trail.length > 0) become([]);
}

/** The first page of a frame: that makes no entry. */
export function frameStarted(): void {
  length = Math.max(length, window.history.length);
}

/** The frame `id` shows another page. */
export function frameMoved(id: string): void {
  const grew = window.history.length > length;
  length = window.history.length;
  const top = trail.at(-1) === id;
  if (!asked && (grew || (!top && ahead > 0))) {
    ahead = 0;
    become([...trail, id]);
  } else if (top) {
    // A step back, or the page was replaced.
    ahead += 1;
    become(trail.slice(0, -1));
  }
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
