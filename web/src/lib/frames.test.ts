import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { renderHook } from '@testing-library/react';
import { frameBack, frameMoved, frameStarted, octoMoved, useCanGoBack } from './frames';

let length: number;
beforeEach(() => {
  length = 1;
  vi.spyOn(History.prototype, 'length', 'get').mockImplementation(() => length);
  vi.spyOn(window.history, 'back').mockImplementation(() => {});
  octoMoved();
  frameStarted();
});
afterEach(() => vi.restoreAllMocks());

const can = (id: string) => renderHook(() => useCanGoBack(id)).result.current;
/** A page after which the window has `n` entries. */
const load = (id: string, n: number) => {
  length = n;
  frameMoved(id);
};
const back = (id: string) => {
  frameBack();
  frameMoved(id);
};

describe('steps back in a frame', () => {
  it('as many as pages were followed, also after two steps back', () => {
    load('a', 2);
    load('a', 3);
    back('a');
    expect(can('a')).toBe(true);
    back('a');
    expect(can('a')).toBe(false);
    load('a', 2);
    expect(can('a')).toBe(true);
  });

  it('a page that loads itself anew gives none, also after a step back and in a new frame', () => {
    load('a', 1);
    expect(can('a')).toBe(false);
    load('a', 2);
    back('a');
    load('a', 2);
    expect(can('a')).toBe(false);
    frameStarted();
    load('b', 2);
    expect(can('b')).toBe(false);
  });

  it('none past another frame or a screen of Octo', () => {
    load('a', 2);
    load('b', 3);
    expect([can('a'), can('b')]).toEqual([false, true]);
    octoMoved();
    expect(can('b')).toBe(false);
  });
});
