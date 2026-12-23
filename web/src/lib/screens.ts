import { useDevicesStore } from '../stores/devices';
import { useNodesStore } from '../stores/nodes';
import { useThreadsStore } from '../stores/threads';
import { useViewStore, type DeviceTab } from '../stores/view';
import { pushLayer } from './back';

/** What the main area shows: a device page, or a chat of a device (`null`: this one). */
type Screen = { device: string; tab: DeviceTab } | { node: string | null; chat: string };

/** The screen shown now; null when none is (nothing open yet, a list still loading). */
function here(): Screen | null {
  const { page } = useViewStore.getState();
  const { nodes, selectedId } = useNodesStore.getState();
  if (page && nodes.some((n) => n.node_id === page.device)) return { device: page.device, tab: page.tab };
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
  if ('device' in s) return nodes.some((n) => n.node_id === s.device);
  if (s.node === selectedId) return useThreadsStore.getState().threads.some((t) => t.id === s.chat);
  const { access, lists } = useDevicesStore.getState();
  const id = s.node ?? nodes.find((n) => n.is_self)?.node_id;
  if (s.node !== null && (!nodes.some((n) => n.node_id === s.node) || access[s.node]?.agents === false)) return false;
  const list = id === undefined ? undefined : lists[id];
  return list === undefined || list.some((t) => t.id === s.chat);
}

/** Shows a screen left earlier; false when it is gone or already shown. */
function show(s: Screen): boolean {
  if (same(s, here()) || !exists(s)) return false;
  const view = useViewStore.getState();
  if ('device' in s) {
    view.showPage(s.device, s.tab);
    return true;
  }
  useNodesStore.getState().select(s.node);
  useThreadsStore.getState().select(s.chat);
  view.closePage();
  return true;
}

/**
 * Runs a move the user made to another screen, so that back returns to the one shown before.
 * A move that ends later (a chat being created) counts once it changed the screen.
 */
export function moveTo(go: () => void | Promise<void>): void {
  const from = here();
  const done = go();
  if (from === null) return;
  const left = () => {
    if (same(from, here())) return false;
    pushLayer(() => show(from));
    return true;
  };
  if (!left() && done) void done.then(left);
}
