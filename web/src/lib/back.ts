import { useEffect, useRef } from 'react';

/**
 * What back (Android's back button goes back in the webview) undoes, oldest first: open overlays
 * and the screens left for another one. Every layer stands on a history entry of its own, so
 * back leaves the app only when nothing is left to undo.
 */
interface Layer {
  /** Undoes the layer; false when there was nothing to undo (its chat is gone): the next one is tried. */
  undo: () => boolean;
}

let layers: Layer[] = [];
let enabled = false;
/** Position of the entry the app started on (a reload keeps the entries before it). */
let base = 0;
/** Entries pushed on top of `base`. */
let depth = 0;
/** A pop this module asked for is on its way. */
let popping = false;

const position = () => (window.history.state as { octoBack?: number } | null)?.octoBack ?? 0;

/** Makes the history as deep as the layers; while a pop is on its way, `onPop` does it after. */
function sync(): void {
  if (!enabled || popping) return;
  while (depth < layers.length) {
    depth += 1;
    window.history.pushState({ octoBack: base + depth }, '');
  }
  const extra = depth - layers.length;
  if (extra === 0) return;
  popping = true;
  if (extra === 1) window.history.back();
  else window.history.go(-extra);
}

function onPop(): void {
  const at = position();
  if (at < base) base = at;
  depth = at - base;
  if (popping) popping = false;
  else if (depth < layers.length) {
    // One press undoes one thing: layers with nothing to undo are passed over.
    let undone = false;
    while (layers.length > 0 && (layers.length > depth || !undone)) {
      undone = (layers.pop() as Layer).undo() || undone;
    }
  }
  // Going forward again reaches entries that stand for nothing: this leaves them.
  sync();
}

function remove(layer: Layer): void {
  if (!layers.includes(layer)) return;
  layers = layers.filter((l) => l !== layer);
  sync();
}

/** Adds a layer that only back takes away (a screen that was left). Does nothing where back is not handled. */
export function pushLayer(undo: () => boolean): void {
  if (!enabled) return;
  layers.push({ undo });
  sync();
}

/** While `active`, back calls `onBack` (which closes it) instead of leaving. */
export function useBack(active: boolean, onBack: () => void): void {
  const latest = useRef(onBack);
  useEffect(() => {
    latest.current = onBack;
  });
  useEffect(() => {
    if (!active) return;
    const layer: Layer = {
      undo: () => {
        latest.current();
        return true;
      },
    };
    layers.push(layer);
    sync();
    return () => remove(layer);
  }, [active]);
}

/** Handles back for the whole app while `on`; used once, by App. */
export function useBackHandling(on: boolean): void {
  useEffect(() => {
    if (!on) return;
    enabled = true;
    base = position();
    depth = 0;
    popping = false;
    window.addEventListener('popstate', onPop);
    sync();
    return () => {
      enabled = false;
      layers = [];
      window.removeEventListener('popstate', onPop);
    };
  }, [on]);
}
