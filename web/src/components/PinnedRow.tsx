import { useCallback, useEffect, useRef, useState } from 'react';
import { Globe, MessageSquare, MoreHorizontal, SquareTerminal } from 'lucide-react';
import { usePinsStore } from '../stores/pins';
import { useClickOutside } from '../lib/useClickOutside';
import { useBack } from '../lib/back';
import { useLongPress } from '../lib/useLongPress';
import { pinChoices } from './ThreadRow';
import type { Window as Pin } from '../api/types';

const icons = { chat: MessageSquare, terminal: SquareTerminal, port: Globe };

/** A pinned window in the sidebar: opens it; its menu unpins, moves or renames the pin. */
export function PinnedRow({
  pin, title, device, showDevice, offline, active, onOpen,
}: {
  pin: Pin;
  /** What the row shows: the user's name for the pin, else the window's title. */
  title: string;
  /** Name of the window's device. */
  device: string;
  /** In the Pinned group the row names its device. */
  showDevice: boolean;
  offline: boolean;
  active: boolean;
  onOpen: () => void;
}) {
  const [menu, setMenu] = useState(false);
  const [renaming, setRenaming] = useState(false);
  const ref = useRef<HTMLLIElement>(null);
  const close = useCallback(() => setMenu(false), []);
  useClickOutside(ref, menu, close);
  const press = useLongPress(() => setMenu(true));
  const Icon = icons[pin.kind];
  const store = usePinsStore.getState;

  if (renaming) {
    return (
      <li ref={ref}>
        <RenameBox
          initial={pin.label ?? title}
          onDone={(name) => {
            setRenaming(false);
            if (name !== null) void store().rename(pin.device_id, pin.kind, pin.ref, name);
          }}
        />
      </li>
    );
  }

  return (
    <li ref={ref} className="group relative">
      <button
        aria-label={title}
        aria-current={active}
        onClick={() => {
          if (!press.wasLong()) onOpen();
        }}
        onContextMenu={(e) => {
          e.preventDefault();
          setMenu(true);
        }}
        {...press.handlers}
        className={`flex h-9 w-full items-center gap-2 rounded-lg px-2 text-left max-md:h-11 ${
          active ? 'bg-slate-100' : 'hover:bg-slate-100/60'
        }`}
      >
        <Icon size={14} aria-hidden="true" className="shrink-0 text-slate-400" />
        <span className={`min-w-0 flex-1 truncate text-sm ${offline ? 'text-slate-400' : 'text-slate-800'}`}>{title}</span>
        {showDevice && <span className="max-w-[40%] shrink-0 truncate pr-5 text-xs text-slate-400 max-md:pr-0">{device}</span>}
      </button>
      <button
        aria-label="Pin actions"
        aria-haspopup="menu"
        aria-expanded={menu}
        onClick={() => setMenu((v) => !v)}
        className="absolute right-1 top-1/2 -translate-y-1/2 rounded-md p-1 text-slate-400 opacity-0 hover:text-slate-800 focus:opacity-100 group-hover:opacity-100 max-md:hidden"
      >
        <MoreHorizontal size={15} />
      </button>
      {menu && (
        <div
          role="menu"
          aria-label="Pin actions"
          className="absolute right-1 top-full z-20 -mt-1 flex w-56 flex-col rounded-xl border border-slate-200 bg-white p-1 shadow-lg"
        >
          {pinChoices(pin.place, device).map((c) => (
            <button
              key={c.label}
              role="menuitem"
              onClick={() => {
                close();
                void (c.place === null
                  ? store().unpin(pin.device_id, pin.kind, pin.ref)
                  : store().pin(pin, c.place));
              }}
              className="flex h-10 items-center rounded-lg px-3 text-left text-sm text-slate-800 hover:bg-slate-100"
            >
              <span className="truncate">{c.label}</span>
            </button>
          ))}
          <button
            role="menuitem"
            onClick={() => {
              close();
              setRenaming(true);
            }}
            className="flex h-10 items-center rounded-lg px-3 text-left text-sm text-slate-800 hover:bg-slate-100"
          >
            Rename
          </button>
        </div>
      )}
    </li>
  );
}

/** Enter (or leaving the box) saves, Escape cancels (`null`). */
function RenameBox({ initial, onDone }: { initial: string; onDone: (name: string | null) => void }) {
  const [value, setValue] = useState(initial);
  const done = useRef(false);
  const box = useRef<HTMLInputElement>(null);
  useEffect(() => {
    box.current?.focus();
    box.current?.select();
  }, []);
  const finish = (name: string | null) => {
    if (done.current) return;
    done.current = true;
    onDone(name);
  };
  useBack(true, () => finish(null));
  return (
    <input
      ref={box}
      aria-label="Pin name"
      value={value}
      maxLength={200}
      onChange={(e) => setValue(e.target.value)}
      onKeyDown={(e) => {
        if (e.key === 'Enter') finish(value);
        if (e.key === 'Escape') finish(null);
      }}
      onBlur={() => finish(value)}
      className="h-9 w-full rounded-lg border border-indigo-500 bg-white px-2 text-sm text-slate-800 outline-none max-md:h-11"
    />
  );
}
