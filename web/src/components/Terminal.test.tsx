import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from '../App';
import { useDevicesStore } from '../stores/devices';
import { useNodesStore } from '../stores/nodes';
import { usePinsStore } from '../stores/pins';
import { useSshStore } from '../stores/ssh';
import { KEEP_MS, useTerminalsStore } from '../stores/terminals';
import { useThreadsStore } from '../stores/threads';
import { useViewStore } from '../stores/view';
import type { SshCheck, SshHost, TerminalEnd, Window as Pin } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const none = () => new Response(null, { status: 204 });
const nodes = [
  { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null },
  { node_id: 'pc', name: 'Pc', is_self: false, online: true, trust: 'full', agents: true, private: 'full' },
];
const host = (over: Partial<SshHost> = {}): SshHost => ({
  id: 'h1', name: 'gpu-box', user: 'me', host: '192.0.2.40', port: 22, host_key: 'SHA256:x', device_id: null,
  auth: { kind: 'password', saved: true }, ...over,
});

/** A shell as a real node holds it: it keeps what was written and has one reader. */
interface Shell {
  id: string; host_id: string; name: string; out: string; ended: TerminalEnd | null;
  input: string[]; sizes: { cols: number; rows: number }[];
  reader: ReadableStreamDefaultController<Uint8Array> | null; from: number[];
  /** How far any reader got, and the last one's name. */
  seen: number; by: string; kept: number;
}
/** By API prefix: '' is this device. */
let shells: Record<string, Shell[]>;
let hosts: Record<string, SshHost[]>;
let refuse: ((secret: string | undefined) => SshCheck | null) | null;
let pins: Pin[];
/** Requests that fail as an unreachable device does. */
let down: boolean;
let made: number;

const send = (s: Shell, event: string, data: unknown) =>
  s.reader?.enqueue(new TextEncoder().encode(`event: ${event}\ndata: ${JSON.stringify(data)}\n\n`));
const print = (s: Shell, text: string) => {
  const at = s.out.length;
  s.out += text;
  if (s.reader) s.seen = s.out.length;
  send(s, 'output', { at, data: btoa(text) });
};
const finish = (s: Shell, end: TerminalEnd) => {
  s.ended = end;
  send(s, 'ended', end);
  s.reader?.close();
  s.reader = null;
};
const cut = (s: Shell) => {
  s.reader?.error(new Error('cut'));
  s.reader = null;
};

function node(prefix: string, path: string, method: string, body: Record<string, unknown>, signal?: AbortSignal | null): Response {
  const list = (shells[prefix] ??= []);
  if (path === '/hosts') return json(hosts[prefix] ?? []);
  if (path === '/terminals') return json(list.map(({ id, host_id, name, ended }) => ({ id, host_id, name, ended })));
  const open = /^\/hosts\/([^/]+)\/terminals$/.exec(path);
  if (open) {
    const check = refuse?.(body.secret as string | undefined);
    if (check) return json({ state: 'failed', check });
    const s: Shell = {
      id: `s${++made}`, host_id: open[1], name: body.name as string, out: '', ended: null, input: [],
      sizes: [{ cols: body.cols as number, rows: body.rows as number }], reader: null, from: [], seen: 0, by: '', kept: 0,
    };
    list.push(s);
    print(s, '$ ');
    return json({ state: 'open', id: s.id, host_id: s.host_id, name: s.name, ended: null });
  }
  const [, id, what] = /^\/terminals\/([^/?]+)(?:\/(\w+))?/.exec(path) ?? [];
  const s = list.find((x) => x.id === id);
  if (!s) return json({ error: 'not found' }, 404);
  if (what === 'output') {
    const from = Number(/from=(\d+)/.exec(path)?.[1]);
    const by = /reader=(\w+)/.exec(path)?.[1] ?? '';
    if (path.includes('resume=true') && by !== s.by) return new Response('event: taken\ndata: {}\n\n');
    s.by = by;
    s.from.push(from);
    send(s, 'taken', {});
    s.reader?.close();
    const stream = new ReadableStream<Uint8Array>({
      start: (c) => {
        s.reader = c;
        send(s, 'start', { seen: s.seen });
        s.seen = s.out.length;
        if (s.out.length > from) send(s, 'output', { at: from, data: btoa(s.out.slice(from)) });
        if (s.ended) finish(s, s.ended);
      },
      cancel: () => {
        s.reader = null;
      },
    });
    signal?.addEventListener('abort', () => {
      s.reader = null;
    });
    return new Response(stream);
  }
  if (what === 'input') s.input.push(body.data as string);
  else if (what === 'keep') s.kept += 1;
  else if (what === 'size') s.sizes.push(body as unknown as { cols: number; rows: number });
  else if (method === 'PATCH') s.name = body.name as string;
  else if (method === 'DELETE') shells[prefix] = list.filter((x) => x !== s);
  return none();
}

let phone: boolean;
const click = async (role: 'button' | 'tab' | 'menuitem', name: string | RegExp) => userEvent.click(await screen.findByRole(role, { name }));
/** The tabs of the page; the Files panel has its own. */
const tabs = () => within(screen.getByRole('tablist', { name: /^(gpu-box|Home)$/ })).getAllByRole('tab').map((t) => t.textContent);
/** The text on the screen of the emulator. */
const shown = () => document.querySelector('.xterm-rows')?.textContent ?? '';
const status = () => screen.findByRole('status');
/** The Files panel has buttons of the same names. */
const panel = () => screen.getByRole('tabpanel', { name: /^(Terminal \d|build|logs)$/ });
const reconnect = async () => userEvent.click(within(panel()).getByRole('button', { name: 'Reconnect' }));
const openServer = async () => {
  render(<App />);
  await click('button', 'gpu-box, SSH only');
};
const shell = (i = 0, prefix = '') => shells[prefix][i];
const running = async (i = 0, prefix = '') => {
  await waitFor(() => expect(shells[prefix]?.[i]?.reader).toBeTruthy());
  await waitFor(async () => expect(await status()).toHaveTextContent('Connected from'));
  return shell(i, prefix);
};
const typeIn = async (text: string) => {
  await userEvent.click(document.querySelector('.xterm-helper-textarea') as HTMLElement);
  await userEvent.keyboard(text);
};

beforeEach(() => {
  localStorage.clear();
  useViewStore.setState({ page: null, settings: false, adding: false, relayCode: null });
  useNodesStore.setState({ nodes: [], selectedId: null });
  useThreadsStore.setState({ threads: [], activeId: null, menuOpen: false, error: null });
  useDevicesStore.setState({ lists: {}, access: {}, accessAt: {} });
  useSshStore.setState({ hosts: {} });
  usePinsStore.getState().reset();
  shells = {};
  hosts = { '': [host()] };
  refuse = null;
  pins = [];
  down = false;
  made = 0;
  phone = false;
  vi.stubGlobal('matchMedia', (q: string) => ({ matches: phone && q.includes('max-width'), media: q, addEventListener: () => {}, removeEventListener: () => {}, addListener: () => {}, removeListener: () => {} }));
  vi.stubGlobal('ResizeObserver', class {
    constructor(private f: () => void) {}
    observe() { this.f(); }
    disconnect() {}
    unobserve() {}
  });
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const m = /^\/api(\/nodes\/pc)?\/ssh(\/.+)$/.exec(url);
    if (m) {
      if (down) throw new TypeError('Failed to fetch');
      return node(m[1] ?? '', m[2], init?.method ?? 'GET', JSON.parse((init?.body as string | undefined) ?? '{}') as Record<string, unknown>, init?.signal);
    }
    if (url === '/api/nodes') return json(nodes);
    if (url === '/api/nodes/pc/access') return json({ agents: true, private_files: true });
    if (url === '/api/network') return json({ joined: true, name: 'Home net', relay_host: 'r', devices: 2, removed_by: null, guest: false });
    if (url === '/api/settings') return json({ ollama_url: '', openrouter_api_key: null, relay_url: 'ws://r/relay', node_name: 'Home', network_name: null, suggested_name: 'devbox' });
    if (url === '/api/windows/pins') {
      if (init?.method === 'PUT') pins = JSON.parse(init.body as string) as Pin[];
      return json(pins);
    }
    if (/\/(threads|providers|files|storage\/.*)$/.test(url)) return json([]);
    return json({}, 404);
  }));
});
afterEach(() => {
  for (const t of useTerminalsStore.getState().terms) act(() => useTerminalsStore.getState().close(t.key));
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('Terminal tabs', () => {
  it('opens a shell, shows its output, sends what is typed and ends with Reconnect', async () => {
    await openServer();
    expect(tabs()).toEqual(['Overview']);
    console.log('[Step 1/4] + opens a terminal in a tab of its own');
    await click('button', 'New terminal');
    const s = await running();
    expect(tabs()).toEqual(['Overview', 'Terminal 1']);
    expect(await status()).toHaveTextContent('Connected from Home');
    await waitFor(() => expect(shown()).toContain('$'));
    console.log('[Step 2/4] typed text arrives in order, output is drawn');
    await typeIn('ls -la{Enter}');
    await waitFor(() => expect(s.input.join('')).toBe('ls -la\r'));
    print(s, 'total 0\r\n');
    await waitFor(() => expect(shown()).toContain('total 0'));
    console.log('[Step 3/4] the shell exits; nothing more is sent');
    finish(s, { reason: 'exited', code: 3 });
    await waitFor(async () => expect(await status()).toHaveTextContent('Exited with code 3'));
    await typeIn('x');
    expect(s.input.join('')).toBe('ls -la\r');
    console.log('[Step 4/4] Reconnect: a new shell of the same name; the ended one is let go');
    await reconnect();
    const again = await running();
    expect(again.id).not.toBe(s.id);
    expect(again.name).toBe('Terminal 1');
    expect(shells['']).toHaveLength(1);
    await waitFor(() => expect(shown()).not.toContain('total 0'));
  });

  it('a tab that is left keeps its screen and goes on from where it was; two of them are apart', async () => {
    await openServer();
    await click('button', 'New terminal');
    const one = await running();
    print(one, 'first\r\n');
    await waitFor(() => expect(shown()).toContain('first'));
    await click('button', 'New terminal');
    await running(1);
    expect(tabs()).toEqual(['Overview', 'Terminal 1', 'Terminal 2']);
    expect(shown()).not.toContain('first');
    expect(one.reader).toBeNull();
    const at = one.out.length;
    print(one, 'meanwhile\r\n');
    await click('tab', 'Terminal 1');
    await waitFor(() => expect(shown()).toContain('meanwhile'));
    expect(shown()).toContain('first');
    expect(one.from).toEqual([0, at]);
  });

  it('asks for a password that is not saved, again when it is wrong; closing the question leaves Reconnect', async () => {
    refuse = (secret) => (secret === 'pw' ? null : secret === undefined ? { state: 'needs_password' } : { state: 'auth_failed' });
    await openServer();
    await click('button', 'New terminal');
    const dialog = await screen.findByRole('dialog', { name: 'Password for me@gpu-box' });
    await userEvent.type(within(dialog).getByLabelText('Password'), 'nope{Enter}');
    expect(await screen.findByRole('alert')).toHaveTextContent('The server did not accept this password');
    await click('button', 'Cancel');
    expect(await status()).toHaveTextContent('Not signed in');
    await reconnect();
    await userEvent.type(await screen.findByLabelText('Password'), 'pw{Enter}');
    await running();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('a server with another key is not connected to; its access is edited from there', async () => {
    refuse = () => ({ state: 'changed_key', trusted: 'SHA256:x', fingerprint: 'SHA256:y' });
    await openServer();
    await click('button', 'New terminal');
    await waitFor(async () => expect(await status()).toHaveTextContent('The server has a different key than the one saved'));
    await click('button', 'Edit SSH access');
    expect(await screen.findByRole('dialog', { name: 'SSH access to gpu-box' })).toBeInTheDocument();
  });

  it('a lost link is tried again and nothing is shown twice; a terminal gone meanwhile has ended', async () => {
    await openServer();
    await click('button', 'New terminal');
    const s = await running();
    print(s, 'one\r\n');
    await waitFor(() => expect(shown()).toContain('one'));
    down = true;
    cut(s);
    await waitFor(async () => expect(await status()).toHaveTextContent('Connecting to gpu-box'));
    down = false;
    s.out += 'two\r\n';
    await waitFor(() => expect(shown()).toContain('two'), { timeout: 4000 });
    expect(shown().match(/one/g)).toHaveLength(1);
    shells[''] = [];
    cut(s);
    await waitFor(async () => expect(await status()).toHaveTextContent('Connection lost'), { timeout: 4000 });
    expect(within(panel()).getByRole('button', { name: 'Reconnect' })).toBeInTheDocument();
  });

  it('one opened elsewhere has a tab here; its old questions are not answered again', async () => {
    shells = { '': [{ id: 's9', host_id: 'h1', name: 'build', out: 'was here \x1b[c', ended: null, input: [], sizes: [], reader: null, from: [], seen: 12, by: 'other', kept: 0 }] };
    await openServer();
    await click('tab', 'build');
    const s = await running();
    await waitFor(() => expect(shown()).toContain('was here'));
    expect(s.input).toEqual([]);
    console.log('a new question is answered');
    print(s, '\x1b[c');
    await waitFor(() => expect(s.input.join('')).toContain('\x1b[?'));
    console.log('another window takes it over; it is taken back only when asked');
    send(s, 'taken', {});
    s.reader?.close();
    s.reader = null;
    await waitFor(async () => expect(await status()).toHaveTextContent('Open in another window'));
    await click('button', 'Use here');
    await running();
  });

  it('is renamed and closed from its menu; back in the row there is no such tab', async () => {
    await openServer();
    await click('button', 'New terminal');
    const s = await running();
    await click('button', 'Terminal actions');
    await click('menuitem', 'Rename');
    await userEvent.clear(screen.getByLabelText('Terminal name'));
    await userEvent.type(screen.getByLabelText('Terminal name'), 'claude{Enter}');
    await waitFor(() => expect(s.name).toBe('claude'));
    expect(tabs()).toEqual(['Overview', 'claude']);
    await click('button', 'Terminal actions');
    await click('menuitem', 'Close');
    expect(tabs()).toEqual(['Overview']);
    expect(screen.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true');
    await waitFor(() => expect(shells['']).toEqual([]));
  });

  it('a hidden terminal is kept: its device is told it is still wanted', async () => {
    await openServer();
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await click('button', 'New terminal');
    const s = await running();
    await click('tab', 'Overview');
    const before = s.sizes.length;
    await act(() => vi.advanceTimersByTimeAsync(KEEP_MS + 100));
    expect(s.kept).toBe(1);
    // Another window may use it at its own size.
    expect(s.sizes.length).toBe(before);
  });

  it('a lost link does not take it back from another window, and what that one saw is not answered again', async () => {
    await openServer();
    await click('button', 'New terminal');
    const s = await running();
    s.by = 'other';
    s.out += 'theirs \x1b[c';
    s.seen = s.out.length;
    cut(s);
    await waitFor(async () => expect(await status()).toHaveTextContent('Open in another window'), { timeout: 4000 });
    await click('button', 'Use here');
    await running();
    await waitFor(() => expect(shown()).toContain('theirs'));
    expect(s.input).toEqual([]);
  });

  it('a size that did not arrive is sent when the link is back', async () => {
    await openServer();
    await click('button', 'New terminal');
    const s = await running();
    down = true;
    act(() => useTerminalsStore.getState().resize(useTerminalsStore.getState().terms[0].key, { cols: 100, rows: 40 }));
    cut(s);
    await waitFor(async () => expect(await status()).toHaveTextContent('Connecting to gpu-box'));
    down = false;
    await waitFor(() => expect(s.sizes.at(-1)).toEqual({ cols: 100, rows: 40 }), { timeout: 4000 });
  });

  it('a size that did not arrive is sent again also when the output goes on', async () => {
    await openServer();
    await click('button', 'New terminal');
    const s = await running();
    down = true;
    await act(async () => useTerminalsStore.getState().resize(useTerminalsStore.getState().terms[0].key, { cols: 100, rows: 40 }));
    down = false;
    expect(s.sizes.at(-1)).not.toEqual({ cols: 100, rows: 40 });
    await waitFor(() => expect(s.sizes.at(-1)).toEqual({ cols: 100, rows: 40 }), { timeout: 4000 });
    expect(s.from).toHaveLength(1);
  });

  it('a key the server refuses is not taken for a wrong password', async () => {
    hosts[''] = [host({ auth: { kind: 'key', path: '~/k' } })];
    refuse = (secret) => (secret === undefined ? { state: 'needs_passphrase', wrong: false } : { state: 'auth_failed' });
    await openServer();
    await click('button', 'New terminal');
    await userEvent.type(await screen.findByLabelText('Passphrase'), 'phrase{Enter}');
    await waitFor(async () => expect(await status()).toHaveTextContent('The server did not accept this sign-in'));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.getByRole('button', { name: 'Edit SSH access' })).toBeInTheDocument();
  });

  it('a name in use gets a number; a pin follows a name given elsewhere', async () => {
    await openServer();
    await click('button', 'New terminal');
    const one = await running();
    await click('button', 'Terminal actions');
    await click('menuitem', 'Pin to gpu-box');
    await click('button', 'New terminal');
    const two = await running(1);
    act(() => useTerminalsStore.getState().rename(useTerminalsStore.getState().terms[1].key, 'Terminal 1'));
    await waitFor(() => expect(two.name).toBe('Terminal 1 2'));
    one.name = 'build';
    await act(() => useTerminalsStore.getState().load([{ key: 'ssh:me:h1', from: useNodesStore.getState().nodes[0], host: hosts[''][0] }]));
    await waitFor(() => expect(pins).toMatchObject([{ ref: 'h1/build', title: 'build' }]));
    expect(tabs()).toEqual(['Overview', 'build', 'Terminal 1 2']);
  });
});

describe('Terminals of network devices and pins', () => {
  it('a device with SSH access has them beside Chats, held by the device that connects', async () => {
    hosts = { '/nodes/pc': [host({ id: 'h7', name: 'Home', device_id: 'me' })] };
    render(<App />);
    await click('button', /^Home,/);
    await click('button', 'New terminal');
    await running(0, '/nodes/pc');
    expect(tabs()).toEqual(['Overview', 'Chats', 'Terminal 1']);
    expect(await status()).toHaveTextContent('Connected from Pc');
  });

  it('a pinned terminal opens from the sidebar: the open one, or a new shell of that name', async () => {
    await openServer();
    await click('button', 'New terminal');
    await running();
    await click('button', 'Terminal actions');
    await click('menuitem', 'Pin to gpu-box');
    const group = await screen.findByRole('list', { name: 'Pinned on gpu-box' });
    await waitFor(() => expect(pins).toMatchObject([{ device_id: 'me', kind: 'terminal', ref: 'h1/Terminal 1', place: 'device' }]));
    expect(within(group).getByRole('button', { name: 'Terminal 1' })).toHaveAttribute('aria-current', 'true');
    console.log('the open one');
    await click('tab', 'Overview');
    await userEvent.click(within(group).getByRole('button', { name: 'Terminal 1' }));
    await waitFor(() => expect(screen.getByRole('tab', { name: 'Terminal 1' })).toHaveAttribute('aria-selected', 'true'));
    expect(shells['']).toHaveLength(1);
    console.log('renamed: the pin follows');
    await click('button', 'Terminal actions');
    await click('menuitem', 'Rename');
    await userEvent.clear(screen.getByLabelText('Terminal name'));
    await userEvent.type(screen.getByLabelText('Terminal name'), 'logs{Enter}');
    await waitFor(() => expect(pins).toMatchObject([{ ref: 'h1/logs', title: 'logs' }]));
    console.log('closed: a new shell with its name');
    await click('button', 'Terminal actions');
    await click('menuitem', 'Close');
    await waitFor(() => expect(shells['']).toEqual([]));
    await userEvent.click(within(screen.getByRole('list', { name: 'Pinned on gpu-box' })).getByRole('button', { name: 'logs' }));
    expect((await running()).name).toBe('logs');
  });
});

describe('Terminal on a phone', () => {
  it('has the keys a phone lacks; Ctrl holds for the next key only', async () => {
    phone = true;
    render(<App />);
    await click('button', 'Menu');
    await click('button', 'gpu-box, SSH only');
    await click('button', 'New terminal');
    const s = await running();
    await click('button', 'Esc');
    await click('button', 'Up');
    await click('button', '|');
    await click('button', 'Ctrl');
    expect(screen.getByRole('button', { name: 'Ctrl' })).toHaveAttribute('aria-pressed', 'true');
    await typeIn('cc');
    await waitFor(() => expect(s.input.join('')).toBe('\x1b\x1b[A|\x03c'));
    expect(screen.getByRole('button', { name: 'Ctrl' })).toHaveAttribute('aria-pressed', 'false');
  });
});
