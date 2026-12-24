import { describe, it, expect } from 'vitest';
import { formatAddress, parseAddress, shortKey } from './sshAddress';

describe('parseAddress', () => {
  it('reads user, host and port', () => {
    expect(parseAddress(' root@srv.example.com ')).toEqual({ user: 'root', host: 'srv.example.com', port: 22 });
    expect(parseAddress('me@192.0.2.7:2222')).toEqual({ user: 'me', host: '192.0.2.7', port: 2222 });
    expect(parseAddress('DOM@me@srv')).toEqual({ user: 'DOM@me', host: 'srv', port: 22 });
  });
  it('reads IPv6 with and without a port', () => {
    expect(parseAddress('me@[2001:db8::1]:2222')).toEqual({ user: 'me', host: '2001:db8::1', port: 2222 });
    expect(parseAddress('me@[2001:db8::1]')).toEqual({ user: 'me', host: '2001:db8::1', port: 22 });
    expect(parseAddress('me@2001:db8::1')).toEqual({ user: 'me', host: '2001:db8::1', port: 22 });
  });
  it('refuses what is not an address', () => {
    for (const s of ['', 'srv', '@srv', 'me@', 'me@srv:0', 'me@srv:70000', 'me@srv:x', 'me@srv:', 'm e@srv', 'me@s rv', 'me@[::1]x']) {
      expect(parseAddress(s), s).toBeNull();
    }
  });
});

describe('formatAddress', () => {
  it('shows a port only when it is not 22, and reads back the same', () => {
    expect(formatAddress({ user: 'me', host: 'srv', port: 22 })).toBe('me@srv');
    for (const a of [{ user: 'me', host: 'srv', port: 2222 }, { user: 'me', host: '2001:db8::1', port: 22 }, { user: 'me', host: '2001:db8::1', port: 23 }]) {
      expect(parseAddress(formatAddress(a))).toEqual(a);
    }
  });
});

it('shortKey keeps both ends of a fingerprint', () => {
  expect(shortKey('SHA256:Xq3aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaf9Lk')).toBe('SHA256:Xq3a…f9Lk');
});
