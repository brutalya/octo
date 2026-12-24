import { useEffect, useRef } from 'react';
import { octoMoved } from './frames';

/**
 * What back (Android's back button goes back in the webview) undoes, oldest first: open overlays
 * and the screens left for another one. Every layer stands on a history entry of its own, so
 * back leaves the app only when nothing is left to undo.
 */
interface Layer {
  /** Undoes the layer; false when there was nothing to undo: the next one is tried. */
  undo: () => boolean;
  /** False once there is nothing to undo any more (its chat is gone, or shown already). */
  alive?: () => boolean;
}

let layers: Layer[] = [];
let enabled = false;
/** Entries of this app under the current one, as numbered in `history.state`. */
let depth = 0;
/** Set while a pop this module asked for is on its way. */
let popping: ReturnType<typeof setTimeout> | undefined;

/** Where that pop goes; landing deeper down means the user pressed back at the same time. */
let goal = 0;

/** A pop lands within milliseconds; one that does not in this time had no entry to go to. */
const POP_MS = 1000;

const position = () => (window.history.state as { octoBack?: number } | null)?.octoBack ?? 0;

/** Makes the history as deep as the layers; while a pop is on its way, `onPop` does it after. */
function sync(): void {
  if (!enabled || popping !== undefined) return;
  while (layers.at(-1)?.alive?.() === false) layers.pop();
  while (depth < layers.length) {
    depth += 1;
    window.history.pushState({ octoBack: depth }, '');
    octoMoved();
  }
  const extra = depth - layers.length;
  if (extra === 0) return;
  goal = layers.length;
  popping = setTimeout(() => {
    // The browser dropped the oldest entries: what is left is counted anew from here.
    popping = undefined;
    depth = layers.length;
    window.history.replaceState({ octoBack: depth }, '');
  }, POP_MS);
  if (extra === 1) window.history.back();
  else window.history.go(-extra);
}

function onPop(): void {
  octoMoved();
  depth = position();
  const until = popping === undefined ? layers.length : goal;
  clearTimeout(popping);
  popping = undefined;
  if (enabled && depth < until) {
    // One press undoes one thing: layers with nothing to undo are passed over.
    let undone = false;
    while (layers.length > 0 && (layers.length > depth || !undone)) {
      undone = (layers.pop() as Layer).undo() || undone;
    }
  }
  // Going forward again reaches entries that stand for nothing: this leaves them.
  sync();
}

/** Puts a layer over the screens left before, which come first, and under every open overlay. */
function insert(layer: Layer): void {
  const screens = layers.filter((l) => l.alive !== undefined).length;
  layers = [...layers.slice(0, screens), layer, ...layers.slice(screens)];
  sync();
}

/** Adds a layer that only back takes away (a screen that was left). Does nothing where back is not handled. */
export function pushLayer(undo: () => boolean, alive: () => boolean): void {
  if (!enabled) return;
  insert({ undo, alive });
}

let sweeping = false;
/** Drops the newest layers that have nothing to undo any more, once the change going on is over. */
export function sweepLayers(): void {
  if (sweeping) return;
  sweeping = true;
  queueMicrotask(() => {
    sweeping = false;
    sync();
  });
}

/**
 * While `active`, back calls `onBack` (which closes it) instead of leaving. `outer`: it holds the
 * other overlays, so it closes after them even when one inside it opened at the same time.
 */
export function useBack(active: boolean, onBack: () => void, outer = false): void {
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
    if (outer) insert(layer);
    else {
      layers.push(layer);
      sync();
    }
    return () => {
      if (!layers.includes(layer)) return;
      layers = layers.filter((l) => l !== layer);
      sync();
    };
  }, [active, outer]);
}

/** Handles back for the whole app while `on`; used once, by App. */
export function useBackHandling(on: boolean): void {
  useEffect(() => {
    window.addEventListener('popstate', onPop);
    return () => {
      window.removeEventListener('popstate', onPop);
      clearTimeout(popping);
      popping = undefined;
      layers = [];
    };
  }, []);
  useEffect(() => {
    if (!on) return;
    enabled = true;
    // Entries from before a reload stand for nothing now: sync leaves them.
    depth = position();
    sweepLayers();
    return () => {
      enabled = false;
    };
  }, [on]);
}
