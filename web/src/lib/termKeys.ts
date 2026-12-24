/** Modifiers held by the key row of a phone: they apply to the next key. */
export interface Mods {
  ctrl: boolean;
  alt: boolean;
}

export const NO_MODS: Mods = { ctrl: false, alt: false };

/** What a terminal gets for text typed while `m` is held. */
export function typed(text: string, m: Mods): string {
  let out = text;
  if (m.ctrl && text.length === 1) {
    const c = text.toUpperCase().charCodeAt(0);
    if (c >= 0x40 && c <= 0x5f) out = String.fromCharCode(c & 0x1f);
    else if (text === ' ') out = '\0';
    else if (text === '?') out = '\x7f';
    else if (text === '/') out = '\x1f';
  }
  return m.alt ? `\x1b${out}` : out;
}

export type Arrow = 'up' | 'down' | 'left' | 'right';
const FINAL: Record<Arrow, string> = { up: 'A', down: 'B', right: 'C', left: 'D' };

/** `application`: the program asked for the other form of the keys (vim, less). */
export function arrow(a: Arrow, m: Mods, application: boolean): string {
  const mod = 1 + (m.alt ? 2 : 0) + (m.ctrl ? 4 : 0);
  if (mod > 1) return `\x1b[1;${mod}${FINAL[a]}`;
  return `\x1b${application ? 'O' : '['}${FINAL[a]}`;
}
