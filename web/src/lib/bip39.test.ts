import { describe, it, expect } from 'vitest';
import { WORDS } from './bip39';

describe('bip39 word list', () => {
  it('has all 2048 words, including those at the ends of the source lines', () => {
    expect(WORDS.size).toBe(2048);
    for (const w of ['abandon', 'account', 'accuse', 'address', 'also', 'animal', 'zoo']) expect(WORDS.has(w)).toBe(true);
    expect(WORDS.has('accountaccuse')).toBe(false);
  });
});
