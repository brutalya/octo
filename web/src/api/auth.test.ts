import { describe, it, expect, vi, afterEach } from 'vitest';
import { api } from './client';
import { takeToken } from './token';

afterEach(() => {
  delete (window as unknown as { __OCTO_TOKEN__?: string }).__OCTO_TOKEN__;
  window.location.hash = '';
  vi.restoreAllMocks();
});

function mockFetch() {
  const fn = vi.fn(async () => new Response('[]', { status: 200 }));
  vi.stubGlobal('fetch', fn);
  return fn;
}

const authHeader = (fn: ReturnType<typeof mockFetch>) => {
  const init = (fn.mock.calls[0] as unknown as [string, RequestInit])[1];
  return new Headers(init?.headers).get('authorization');
};

describe('api token', () => {
  it('sends bearer token when window.__OCTO_TOKEN__ is set', async () => {
    (window as unknown as { __OCTO_TOKEN__?: string }).__OCTO_TOKEN__ = 'abc';
    const fn = mockFetch();
    await api.providers();
    expect(authHeader(fn)).toBe('Bearer abc');
  });

  it('keeps other headers when adding the token', async () => {
    (window as unknown as { __OCTO_TOKEN__?: string }).__OCTO_TOKEN__ = 'abc';
    const fn = mockFetch();
    await api.setApproval('t1', 'auto');
    const init = (fn.mock.calls[0] as unknown as [string, RequestInit])[1];
    expect(new Headers(init.headers).get('content-type')).toBe('application/json');
    expect(authHeader(fn)).toBe('Bearer abc');
  });

  it('takes the token of the address, which no server sees', async () => {
    window.location.hash = '#token=aB3_-.~+/=';
    takeToken();
    const fn = mockFetch();
    await api.providers();
    expect(authHeader(fn)).toBe('Bearer aB3_-.~+/=');
  });

  it('keeps the token of the app over one in the address', async () => {
    (window as unknown as { __OCTO_TOKEN__?: string }).__OCTO_TOKEN__ = 'abc';
    window.location.hash = '#token=other';
    takeToken();
    const fn = mockFetch();
    await api.providers();
    expect(authHeader(fn)).toBe('Bearer abc');
  });

  it('ignores anything that is not a token', () => {
    for (const h of ['#token=', '#token=a%20b', '#x', '#token=a&b']) {
      window.location.hash = h;
      takeToken();
      expect((window as unknown as { __OCTO_TOKEN__?: string }).__OCTO_TOKEN__).toBeUndefined();
    }
  });

  it('sends no authorization without a token', async () => {
    const fn = mockFetch();
    await api.providers();
    expect(authHeader(fn)).toBeNull();
  });
});
