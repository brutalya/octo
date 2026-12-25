import { describe, it, expect } from 'vitest';
import { isBinary } from './binary';

const text = (s: string) => new TextEncoder().encode(s);

describe('isBinary', () => {
  it('takes text of any language for text, also when cut inside a character', () => {
    expect(isBinary('a.md', text('# Hello'))).toBe(false);
    expect(isBinary('noext', text('Привет, 世界'))).toBe(false);
    expect(isBinary('a.txt', text('Привет').subarray(0, 5))).toBe(false);
    expect(isBinary('empty.log', new Uint8Array())).toBe(false);
  });

  it('knows packed and media files by their bytes, whatever the name', () => {
    expect(isBinary('app.apk', Uint8Array.of(0x50, 0x4b, 3, 4, 0, 0))).toBe(true);
    expect(isBinary('renamed.txt', Uint8Array.of(0xff, 0xd8, 0xff, 0xe0))).toBe(true);
  });

  it('knows a document that begins like text by its name', () => {
    expect(isBinary('Scan.PDF', text('%PDF-1.7'))).toBe(true);
  });
});
