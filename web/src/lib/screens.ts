import { useEffect } from 'react';
import { useDevicesStore } from '../stores/devices';
import { useNodesStore } from '../stores/nodes';
import { useThreadsStore } from '../stores/threads';
import { sshOnly, useSshStore } from '../stores/ssh';
import { useTerminalsStore } from '../stores/terminals';
import { usePortsStore } from '../stores/ports';
import { portTab, terminalTab, useViewStore, type DeviceTab } from '../stores/view';
import { pushLayer, sweepLayers } from './back';

/** What the main area shows: a device page, or a chat of a device (`null`: this one). */
type Screen = { device: string; tab: DeviceTab; keeper?: boolean } | { node: string | null; chat: string };

/** A device of the network, or a server known by SSH only. */
function isDevice(id: string): boolean {
  const { nodes } = useNodesStore.getState();
  return nodes.some((n) => n.node_id === id) || sshOnly(nodes, useSshStore.getState().hosts).some((d) => d.key === id);
}

/** False for a terminal or port that was closed. */
const isTab = (tab: DeviceTab): boolean =>
  tab === 'overview' || tab === 'chats' || useTerminalsStore.getState().terms.some((t) => terminalTab(t.key) === tab) ||
  usePortsStore.getState().ports.some((p) => portTab(p.key) === tab);

/** The screen shown now; null when none is (nothing open yet, a list still loading). */
function here(): Screen | null {
  const { page } = useViewStore.getState();
  const { selectedId } = useNodesStore.getState();
  if (page && isDevice(page.device)) return { device: page.device, tab: page.tab, keeper: page.keeper };
  const chat = useThreadsStore.getState().activeId;
  return chat === null ? null : { node: selectedId, chat };
}

function same(a: Screen, b: Screen | null): boolean {
  if (b === null) return false;
  if ('device' in a) return 'device' in b && a.device === b.device && a.tab === b.tab;
  return 'chat' in b && a.node === b.node && a.chat === b.chat;
}

/** Whether the screen can still be shown: its device and chat are there and let this one in. */
function exists(s: Screen): boolean {
  const { nodes, selectedId } = useNodesStore.getState();
  if ('device' in s) return isDevice(s.device) && isTab(s.tab);
  const { access, lists } = useDevicesStore.getState();
  if (s.node !== null && (!nodes.some((n) => n.node_id === s.node) || access[s.node]?.agents === false)) return false;
  const { threads } = useThreadsStore.getState();
  const id = s.node ?? nodes.find((n) => n.is_self)?.node_id;
  // The open device's list is empty until it is in: its last known one is asked, as for the others.
  const list = s.node === selectedId && threads.length > 0 ? threads : id === undefined ? undefined : lists[id];
  return list === undefined || list.some((t) => t.id === s.chat);
}

/** Shows a screen left earlier; false when it is gone or already shown. */
function show(s: Screen): boolean {
  if (same(s, here()) || !exists(s)) return false;
  const view = useViewStore.getState();
  if ('device' in s) {
    view.showPage(s.device, s.tab, s.keeper);
    return true;
  }
  const loads = s.node !== useNodesStore.getState().selectedId;
  useNodesStore.getState().select(s.node);
  useThreadsStore.getState().select(s.chat);
  // Its list is not in: the load opens another chat if this one is gone.
  if (!loads && useThreadsStore.getState().threads.length === 0) void useThreadsStore.getState().load();
  view.closePage();
  return true;
}

/** Counts the moves between screens, back included. */
let moves = 0;
/** The screen shown after the last move. */
let shown: Screen | null = null;
/** The move that left its screen and still waits for the chat it makes. */
let waiting: number | null = null;

function moved(): void {
  moves += 1;
  shown = here();
}

/** Has back return to `s`. */
function leave(s: Screen): void {
  pushLayer(
    () => {
      const ok = show(s);
      if (ok) moved();
      return ok;
    },
    () => !same(s, here()) && exists(s),
  );
}

/**
 * Runs a move the user made to another screen, so that back returns to the one shown before.
 * A move that ends later (a chat being made) counts once it changed the screen; if the user went
 * elsewhere meanwhile, back returns there first.
 */
export function moveTo(go: () => void | Promise<void>): void {
  // While a chat is made on another device, that device shows one the user did not open: no step.
  const from = waiting === moves ? null : here();
  const done = go();
  const left = from !== null && !same(from, here());
  if (left) leave(from);
  moved();
  if (!done) return;
  const move = moves;
  if (left) waiting = move;
  void done.then(() => {
    if (waiting === move) waiting = null;
    const last = moves === move ? (left ? null : from) : shown;
    if (last !== null && !same(last, here())) leave(last);
    moved();
  });
}

/** Keeps back from standing on screens that are gone or shown already; used once, by App. */
export function useScreenSweep(): void {
  useEffect(() => {
    const stop = [useThreadsStore, useNodesStore, useViewStore, useDevicesStore, useSshStore, useTerminalsStore, usePortsStore].map((s) => s.subscribe(sweepLayers));
    return () => stop.forEach((f) => f());
  }, []);
}
