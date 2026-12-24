import { FitAddon } from '@xterm/addon-fit';
import { Terminal } from '@xterm/xterm';
import '@xterm/xterm/css/xterm.css';
import { useTerminalsStore, type Screen } from '../stores/terminals';
import type { TerminalSize } from '../api/client';

/** The emulator of one terminal. It stays while its tab does, so a tab shown again looks as it was left. */
export interface TermScreen extends Screen {
  /** Puts it on the page. */
  mount: (box: HTMLElement) => void;
  unmount: () => void;
  /** Takes the room there is. */
  fit: () => TerminalSize;
  focus: () => void;
  /** Whether arrow keys are sent in their application form. */
  application: () => boolean;
  /** Gets what the user types and what the emulator answers. */
  onData: (data: string) => void;
}

const FONT = 'ui-monospace, SFMono-Regular, Menlo, Consolas, "DejaVu Sans Mono", monospace';

function theme() {
  const css = getComputedStyle(document.documentElement);
  const color = (name: string, fallback: string) => {
    const v = css.getPropertyValue(`--color-${name}`).trim();
    return v ? `rgb(${v})` : `rgb(${fallback})`;
  };
  const background = color('slate-50', '19, 19, 21');
  const text = color('slate-800', '246, 243, 238');
  return { background, foreground: text, cursor: text, cursorAccent: background, selectionBackground: color('slate-300', '68, 68, 78') };
}

/** One finger scrolls: the emulator knows the wheel only. */
function scrollByTouch(el: HTMLElement, term: Terminal): void {
  let y: number | null = null;
  /** Of a line, in pixels: moved but not scrolled yet. */
  let rest = 0;
  el.addEventListener('touchstart', (e) => {
    y = e.touches.length === 1 ? e.touches[0].clientY : null;
    rest = 0;
  }, { passive: true });
  el.addEventListener('touchmove', (e) => {
    if (y === null || e.touches.length !== 1) return;
    const { clientX, clientY } = e.touches[0];
    e.preventDefault();
    const moved = y - clientY;
    y = clientY;
    if (term.buffer.active.type === 'alternate' || term.modes.mouseTrackingMode !== 'none') {
      // The program scrolls.
      e.target?.dispatchEvent(new WheelEvent('wheel', { deltaY: moved, clientX, clientY, bubbles: true, cancelable: true }));
      return;
    }
    // Not by a made-up wheel event: the browser gives it a `wheelDeltaY` of the wrong sign.
    const line = (el.querySelector('.xterm-screen')?.clientHeight ?? 0) / term.rows || 16;
    rest += moved;
    const lines = Math.trunc(rest / line);
    rest -= lines * line;
    if (lines !== 0) term.scrollLines(lines);
  }, { passive: false });
}

function copy(text: string): void {
  // Without a secure context there is no clipboard API; the emulator answers the copy event.
  if (navigator.clipboard) void navigator.clipboard.writeText(text).catch(() => document.execCommand('copy'));
  else document.execCommand('copy');
}

function make(): TermScreen & { dispose: () => void } {
  const term = new Terminal({ fontFamily: FONT, fontSize: 13, lineHeight: 1.2, scrollback: 5000, cursorBlink: true, theme: theme() });
  const fitter = new FitAddon();
  term.loadAddon(fitter);
  const el = document.createElement('div');
  el.style.height = '100%';
  scrollByTouch(el, term);
  let opened = false;
  /** Writes under way that hold old questions: the answers are not sent again. */
  let replaying = 0;
  const screen: TermScreen & { dispose: () => void } = {
    mount: (box) => {
      box.append(el);
      if (!opened) term.open(el);
      opened = true;
    },
    unmount: () => el.remove(),
    fit: () => {
      fitter.fit();
      return { cols: term.cols, rows: term.rows };
    },
    focus: () => term.focus(),
    application: () => term.modes.applicationCursorKeysMode,
    onData: () => {},
    write: (data, replay) =>
      new Promise((done) => {
        if (replay) replaying += 1;
        term.write(data, () => {
          if (replay) replaying -= 1;
          done();
        });
      }),
    // In line behind what is still being written.
    reset: () => term.write('', () => term.reset()),
    dispose: () => {
      el.remove();
      term.dispose();
    },
  };
  term.onData((data) => {
    if (replaying === 0) screen.onData(data);
  });
  term.attachCustomKeyEventHandler((e) => {
    // Ctrl+C is for the program; paste works as everywhere.
    if (e.ctrlKey && e.shiftKey && e.code === 'KeyC') {
      if (e.type === 'keydown') {
        e.preventDefault();
        if (term.hasSelection()) copy(term.getSelection());
      }
      return false;
    }
    return !(e.ctrlKey && e.shiftKey && e.code === 'KeyV');
  });
  return screen;
}

const screens = new Map<string, ReturnType<typeof make>>();

/** The screen of the terminal `key`; it goes with its tab. */
export function screenOf(key: string): TermScreen {
  let s = screens.get(key);
  if (!s) {
    s = make();
    screens.set(key, s);
  }
  return s;
}

useTerminalsStore.subscribe(({ terms }) => {
  for (const [key, s] of screens) {
    if (terms.some((t) => t.key === key)) continue;
    screens.delete(key);
    s.dispose();
  }
});
