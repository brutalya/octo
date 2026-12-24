import { describe, expect, it } from 'vitest';
import { arrow, NO_MODS, typed } from './termKeys';

describe('keys of the phone row', () => {
  it('Ctrl and Alt change the next character as a keyboard would', () => {
    const ctrl = { ctrl: true, alt: false };
    expect(typed('c', ctrl)).toBe('\x03');
    expect(typed('C', ctrl)).toBe('\x03');
    expect(typed('[', ctrl)).toBe('\x1b');
    expect(typed(' ', ctrl)).toBe('\0');
    expect(typed('1', ctrl)).toBe('1');
    expect(typed('pasted text', ctrl)).toBe('pasted text');
    expect(typed('b', { ctrl: false, alt: true })).toBe('\x1bb');
    expect(typed('c', { ctrl: true, alt: true })).toBe('\x1b\x03');
    expect(typed('c', NO_MODS)).toBe('c');
  });

  it('arrows follow the mode of the program and the modifiers', () => {
    expect(arrow('up', NO_MODS, false)).toBe('\x1b[A');
    expect(arrow('left', NO_MODS, true)).toBe('\x1bOD');
    expect(arrow('left', { ctrl: true, alt: false }, true)).toBe('\x1b[1;5D');
    expect(arrow('right', { ctrl: false, alt: true }, false)).toBe('\x1b[1;3C');
  });
});
