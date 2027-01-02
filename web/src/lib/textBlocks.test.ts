import { describe, expect, it } from 'vitest';
import { textBlocks } from './textBlocks';

describe('textBlocks', () => {
  it('keeps the whole text, cut only after line ends', () => {
    const text = Array.from({ length: 5000 }, (_, i) => (i % 7 ? `line ${i}` : '')).join('\n');
    const blocks = textBlocks(text);
    expect(blocks.length).toBeGreaterThan(1);
    expect(blocks.map((b) => b.text).join('')).toBe(text);
    expect(blocks.slice(0, -1).every((b) => b.text.endsWith('\n'))).toBe(true);
    expect(blocks.reduce((n, b) => n + b.lines, 0)).toBe(5000);
  });

  it('a line longer than a block stays in one piece', () => {
    const text = `a\n${'x'.repeat(50_000)}\nb`;
    expect(textBlocks(text).some((b) => b.text.includes('x'.repeat(50_000)))).toBe(true);
    expect(textBlocks(text).map((b) => b.text).join('')).toBe(text);
  });

  it('short and empty texts are one block', () => {
    expect(textBlocks('hello')).toEqual([{ text: 'hello', lines: 1 }]);
    expect(textBlocks('')).toEqual([{ text: '', lines: 1 }]);
  });
});
