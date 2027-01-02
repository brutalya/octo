import { useCallback, useEffect, useRef, useState } from 'react';
import { Lock, MoreHorizontal, Pin } from 'lucide-react';
import { api } from '../api/client';
import { useThreadsStore } from '../stores/threads';
import { useChatStore } from '../stores/chat';
import { useDevicesStore } from '../stores/devices';
import { useViewStore } from '../stores/view';
import { useDeviceChats } from '../lib/deviceChats';
import { chatWindow, usePinsStore } from '../stores/pins';
import { useLongPress } from '../lib/useLongPress';
import { answers } from '../lib/provider';
import { relativeTime } from '../lib/format';
import { useClickOutside } from '../lib/useClickOutside';
import { friendlyError } from '../lib/deviceError';
import type { NodeInfo, PinPlace, Thread } from '../api/types';
import { moveTo } from '../lib/screens';

function shortModel(id: string): string {
  return (id.split('/').pop() ?? id).replace(/:latest$/, '');
}

function subtitle(t: Thread, running: boolean, now: number): string {
  if (running) return `${answers(t)} · running`;
  // an API's chat is named by its model already
  const model = t.model && t.provider !== 'api' ? ` · ${shortModel(t.model)}` : '';
  return `${answers(t)}${model} · ${relativeTime(t.updated_at, now)}`;
}

/** Pin menu items for a window of `device`: where it is pinned now decides what is offered. */
export function pinChoices(pinned: PinPlace | null, device: string): { label: string; place: PinPlace | null }[] {
  if (pinned === 'pinned') return [{ label: 'Unpin', place: null }, { label: `Pin to ${device} instead`, place: 'device' }];
  if (pinned === 'device') return [{ label: 'Unpin', place: null }, { label: 'Pin to Pinned instead', place: 'pinned' }];
  return [{ label: 'Pin to Pinned', place: 'pinned' }, { label: `Pin to ${device}`, place: 'device' }];
}

export function ThreadRow({
  t, detail, active, running, pinned, device, onSelect, onPin, onDelete,
}: {
  t: Thread;
  detail: string;
  active: boolean;
  running: boolean;
  /** Where the chat is pinned, if it is. */
  pinned: PinPlace | null;
  /** Name of the chat's device, for "Pin to <device>". */
  device: string;
  onSelect: () => void;
  onPin: (place: PinPlace | null) => void;
  onDelete: () => void;
}) {
  const [menu, setMenu] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const ref = useRef<HTMLLIElement>(null);
  const timer = useRef<ReturnType<typeof setTimeout>>(undefined);
  useEffect(() => () => clearTimeout(timer.current), []);
  const close = useCallback(() => {
    setMenu(false);
    setConfirming(false);
  }, []);
  useClickOutside(ref, menu, close);
  const press = useLongPress(() => setMenu(true));

  // Deleting needs a second tap within 3 s.
  const del = () => {
    clearTimeout(timer.current);
    if (confirming) {
      close();
      onDelete();
      return;
    }
    setConfirming(true);
    timer.current = setTimeout(() => setConfirming(false), 3000);
  };

  return (
    <li ref={ref} className="group relative">
      <button
        aria-label={t.title || 'Untitled'}
        aria-current={active}
        onClick={() => {
          if (!press.wasLong()) onSelect();
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu(true);
        }}
        {...press.handlers}
        className={`flex w-full items-start gap-2.5 rounded-lg px-2 py-2 text-left max-md:min-h-14 max-md:items-center ${
          active ? 'bg-slate-100' : 'hover:bg-slate-100/60'
        }`}
      >
        <span className="mt-1.5 flex w-3 shrink-0 justify-center max-md:mt-0">
          {running ? (
            <span className="h-2 w-2 rounded-full bg-indigo-500" />
          ) : t.space === 'private' ? (
            <Lock size={12} strokeWidth={2.4} role="img" aria-label="Private" className="text-violet-300" />
          ) : pinned !== null ? (
            <Pin size={12} strokeWidth={2.4} aria-hidden="true" className="text-indigo-500" />
          ) : null}
        </span>
        <span className="flex min-w-0 flex-1 flex-col gap-0.5 pr-6 max-md:pr-10">
          <span className={`truncate text-sm ${t.title ? 'text-slate-800' : 'italic text-slate-400'}`}>
            {t.title || 'Untitled'}
          </span>
          <span className="truncate text-xs text-slate-400">{detail}</span>
        </span>
      </button>
      <button
        aria-label="Chat actions"
        aria-haspopup="menu"
        aria-expanded={menu}
        onClick={() => setMenu((v) => !v)}
        className="absolute right-1 top-1.5 rounded-md p-1 text-slate-400 opacity-0 hover:text-slate-800 focus:opacity-100 group-hover:opacity-100 max-md:top-1/2 max-md:flex max-md:h-10 max-md:w-10 max-md:-translate-y-1/2 max-md:items-center max-md:justify-center max-md:p-0 max-md:opacity-100"
      >
        <MoreHorizontal size={15} />
      </button>
      {menu && (
        <div
          role="menu"
          aria-label="Chat actions"
          className="absolute right-1 top-full z-20 -mt-1 flex w-56 flex-col rounded-xl border border-slate-200 bg-white p-1 shadow-lg"
        >
          {pinChoices(pinned, device).map((c) => (
            <button
              key={c.label}
              role="menuitem"
              onClick={() => {
                close();
                onPin(c.place);
              }}
              className="flex h-10 items-center rounded-lg px-3 text-left text-sm text-slate-800 hover:bg-slate-100"
            >
              <span className="truncate">{c.label}</span>
            </button>
          ))}
          <button
            role="menuitem"
            onClick={del}
            className="flex h-10 items-center rounded-lg px-3 text-left text-sm text-red-400 hover:bg-red-50"
          >
            {confirming ? 'Confirm delete' : 'Delete'}
          </button>
        </div>
      )}
    </li>
  );
}


/** The clock for chat ages: it ticks, so ages move on their own. */
function useNow(): number {
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    const tick = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(tick);
  }, []);
  return now;
}

/**
 * Renders a chat of a device as a row that opens it (switching to its device first), pins it
 * and deletes it on its device.
 */
export function useChatRow(onNavigate?: () => void) {
  const activeId = useThreadsStore((s) => s.activeId);
  const streaming = useChatStore((s) => s.streaming);
  const pins = usePinsStore((s) => s.pins);
  const { self, selfId, openId, goTo } = useDeviceChats();
  const placeOf = (nodeId: string, id: string) =>
    pins.find((p) => p.device_id === nodeId && p.kind === 'chat' && p.ref === id)?.place ?? null;
  const now = useNow();

  const open = (n: NodeInfo | undefined, id: string) => {
    moveTo(() => {
      goTo(n);
      useThreadsStore.getState().select(id);
      useViewStore.getState().closePage();
    });
    onNavigate?.();
  };

  const remove = async (n: NodeInfo | undefined, id: string) => {
    const nodeId = n?.node_id ?? selfId;
    if (placeOf(nodeId, id) !== null) void usePinsStore.getState().unpin(nodeId, 'chat', id);
    if (nodeId === openId) {
      await useThreadsStore.getState().remove(id);
      return;
    }
    try {
      await api.deleteThreadOn(n?.is_self ? null : nodeId, id);
      useDevicesStore.setState((s) => ({ lists: { ...s.lists, [nodeId]: (s.lists[nodeId] ?? []).filter((x) => x.id !== id) } }));
    } catch (e) {
      useThreadsStore.setState({ error: friendlyError(e) });
    }
  };

  return (n: NodeInfo | undefined, t: Thread, detail?: string) => {
    const nodeId = n?.node_id ?? selfId;
    const here = nodeId === openId;
    const running = here && streaming[t.id] !== undefined;
    return (
      <ThreadRow
        key={`${nodeId}/${t.id}`}
        t={t}
        detail={detail ?? subtitle(t, running, now)}
        active={here && t.id === activeId}
        running={running}
        pinned={placeOf(nodeId, t.id)}
        device={(n ?? self)?.name ?? 'this device'}
        onSelect={() => open(n, t.id)}
        onPin={(place) =>
          void (place === null
            ? usePinsStore.getState().unpin(nodeId, 'chat', t.id)
            : usePinsStore.getState().pin(chatWindow(nodeId, t.id, t.title), place))
        }
        onDelete={() => void remove(n, t.id)}
      />
    );
  };
}
