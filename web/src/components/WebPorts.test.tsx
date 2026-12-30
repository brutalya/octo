import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from '../App';
import { Linkified } from './ExternalLink';
import { useDevicesStore } from '../stores/devices';
import { useNodesStore } from '../stores/nodes';
import { usePinsStore } from '../stores/pins';
import { isHere, PORT_KEEP_MS, usePortsStore } from '../stores/ports';
import { useSshStore } from '../stores/ssh';
import { useTerminalsStore } from '../stores/terminals';
import { useThreadsStore } from '../stores/threads';
import { useViewStore } from '../stores/view';
import type { PortOpen, SshHost, Window as Pin } from '../api/types';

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

/** By API prefix: '' is this device. */
let hosts: Record<string, SshHost[]>;
/** Open on this device, by id. */
let open: Map<string, { device_id: string | null; host_id: string; port: number; local: number }>;
/** The sign-in a server wants; null: none. */
let password: string | null;
type No = Exclude<PortOpen, { state: 'open' }>;
let answer: No | null;
let embeds: boolean;
let pins: Pin[];
let made: number;

const sign = (secret: unknown): No | null => {
  if (password === null) return null;
  if (secret === undefined) return { state: 'failed', check: { state: 'needs_password' } };
  if (secret !== password) return { state: 'failed', check: { state: 'auth_failed' } };
  password = null;
  return null;
};

function windows(path: string, method: string, body: Record<string, unknown>): Response {
  if (path === '/ports') {
    const c = sign(body.secret) ?? answer;
    if (c) return json(c);
    const id = `p${++made}`;
    const local = (body.local as number | undefined) ?? 40000 + made;
    open.set(id, { device_id: (body.device_id as string | null) ?? null, host_id: body.host_id as string, port: body.port as number, local });
    return json({ state: 'open', id, local, embeds });
  }
  const [, id, what] = /^\/ports\/(\w+)(?:\/(\w+))?$/.exec(path) ?? [];
  if (!open.has(id)) return json({ error: 'not found' }, 404);
  if (method === 'DELETE') open.delete(id);
  return what === 'check' ? json(sign(body.secret) ?? answer ?? { state: 'open', id, local: open.get(id)?.local, embeds }) : none();
}

beforeEach(() => {
  localStorage.clear();
  hosts = { '': [host()] };
  open = new Map();
  password = null;
  answer = null;
  embeds = true;
  pins = [];
  made = 0;
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    const method = init?.method ?? 'GET';
    const body = init?.body ? (JSON.parse(init.body as string) as Record<string, unknown>) : {};
    if (url === '/api/windows/pins') {
      if (method === 'PUT') pins = body as unknown as Pin[];
      return json(pins);
    }
    if (url.startsWith('/api/windows')) return windows(url.slice('/api/windows'.length), method, body);
    const ssh = /^\/api(\/nodes\/\w+)?\/ssh(.*)$/.exec(url);
    if (ssh) {
      if (ssh[2] === '/hosts') return json(hosts[ssh[1] ?? ''] ?? []);
      if (ssh[2] === '/terminals') return json([]);
      if (/\/(node|relay)(\/|$)/.test(ssh[2])) return json({ error: 'not found' }, 404);
      const c = sign(body.secret);
      return json(c ?? { state: 'ok', ports: [{ port: 3000, process: 'node' }, { port: 8080, process: null }] });
    }
    if (url === '/api/nodes') return json(nodes);
    if (url.endsWith('/access')) return json({ agents: true, private_files: true });
    if (url === '/api/network') return json({ joined: true, name: 'Home net', relay_host: 'r', devices: 2, removed_by: null, guest: false });
    if (/\/(threads|providers|files|storage\/.*)$/.test(url)) return json([]);
    return json({}, 404);
  }));
  useNodesStore.setState({ nodes: [], selectedId: null, trying: [] });
  useDevicesStore.setState({ access: {}, lists: {} });
  useSshStore.setState({ hosts: {} });
  usePinsStore.getState().reset();
  useThreadsStore.setState({ threads: [], activeId: null });
  useViewStore.setState({ page: null, settings: false, adding: false });
});
afterEach(() => {
  for (const p of usePortsStore.getState().ports) usePortsStore.getState().close(p.key);
  useTerminalsStore.setState({ terms: [] });
  delete (window as { __OCTO_APP__?: boolean }).__OCTO_APP__;
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const page = async () => {
  render(<App />);
  await userEvent.click(await screen.findByRole('button', { name: 'gpu-box, SSH only' }));
  return within(await screen.findByRole('region', { name: 'Web ports' }));
};
const frame = (port = 3000) => screen.findByTitle<HTMLIFrameElement>(`Port ${port} of gpu-box`);
const openTab = async () => {
  const card = await page();
  await userEvent.click(await card.findByRole('button', { name: 'Open 3000 in tab' }));
  return frame();
};

describe('web ports', () => {
  it('lists the ports of a server and opens one in a tab', async () => {
    const card = await page();
    expect(await card.findByText('node')).toBeInTheDocument();
    expect(card.getByText('8080')).toBeInTheDocument();
    await userEvent.click(card.getByRole('button', { name: 'Open 3000 in tab' }));
    const f = await frame();
    expect(f.src).toBe('http://localhost:40001/');
    expect(f.getAttribute('sandbox')).not.toContain('top-navigation');
    expect(screen.getByRole('tab', { name: ':3000' })).toHaveAttribute('aria-selected', 'true');
    expect(screen.getByRole('link', { name: 'Open in browser' })).toHaveAttribute('href', 'http://localhost:40001/');
    expect([...open.values()]).toEqual([{ device_id: null, host_id: 'h1', port: 3000, local: 40001 }]);
  });

  it('opens a port that is not in the list, once', async () => {
    const card = await page();
    const other = card.getByRole('textbox', { name: 'Other port' });
    const button = card.getByRole('button', { name: 'Open in tab' });
    await userEvent.type(other, '70000');
    expect(button).toBeDisabled();
    await userEvent.clear(other);
    await userEvent.type(other, '9000{Enter}');
    await frame(9000);
    await userEvent.click(screen.getByRole('tab', { name: 'Overview' }));
    await userEvent.type(await screen.findByRole('textbox', { name: 'Other port' }), '9000{Enter}');
    await frame(9000);
    expect(open.size).toBe(1);
  });

  it('a page stays loaded while another tab is shown, and goes with its tab', async () => {
    const f = await openTab();
    await userEvent.click(screen.getByRole('tab', { name: 'Overview' }));
    expect(await screen.findByRole('region', { name: 'Web ports' })).toBeInTheDocument();
    expect(f).toBeInTheDocument();
    await userEvent.click(screen.getByRole('tab', { name: ':3000' }));
    expect(await frame()).toBe(f);
    await userEvent.click(screen.getByRole('button', { name: 'Port actions' }));
    expect(screen.queryByRole('menuitem', { name: 'Rename' })).toBeNull();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Close' }));
    expect(f).not.toBeInTheDocument();
    expect(screen.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true');
    await waitFor(() => expect(open.size).toBe(0));
  });

  it('goes to a path, reloads it, and steps back only where the page went by itself', async () => {
    const f = await openTab();
    fireEvent.load(f);
    const path = screen.getByRole('textbox', { name: 'Path' });
    expect(screen.getByRole('button', { name: 'Back' })).toBeDisabled();
    await userEvent.clear(path);
    await userEvent.type(path, 'dashboard{Enter}');
    const g = await frame();
    expect(g.src).toBe('http://localhost:40001/dashboard');
    fireEvent.load(g);
    expect(path).toHaveValue('/dashboard');

    // Links in the page: Octo does not know where they led.
    const follow = () => {
      window.history.pushState(null, '');
      fireEvent.load(g);
    };
    follow();
    expect(path).toHaveValue('');
    await userEvent.type(path, '/x');
    follow();
    expect(path).toHaveValue('');
    const back = vi.spyOn(window.history, 'back').mockImplementation(() => {});
    for (const left of [1, 0]) {
      await userEvent.click(screen.getByRole('button', { name: 'Back' }));
      fireEvent.load(g);
      expect(screen.getByRole<HTMLButtonElement>('button', { name: 'Back' }).disabled).toBe(left === 0);
    }
    expect(back).toHaveBeenCalledTimes(2);
    // The page loads itself anew: no step to go back.
    fireEvent.load(g);
    fireEvent.load(g);
    back.mockRestore();

    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    await waitFor(async () => expect(await frame()).not.toBe(g));
    expect((await frame()).src).toBe('http://localhost:40001/dashboard');
    expect(open.size).toBe(1);
  });

  it('Back is off when another port or Octo went somewhere since', async () => {
    const f = await openTab();
    fireEvent.load(f);
    window.history.pushState(null, '');
    fireEvent.load(f);
    expect(screen.getByRole('button', { name: 'Back' })).toBeEnabled();
    await userEvent.click(screen.getByRole('tab', { name: 'Overview' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Open 8080 in tab' }));
    const g = await frame(8080);
    fireEvent.load(g);
    window.history.pushState(null, '');
    fireEvent.load(g);
    await userEvent.click(screen.getByRole('tab', { name: ':3000' }));
    expect(screen.getAllByRole('button', { name: 'Back' }).at(-1)).toBeDisabled();
  });

  it('closes when its server goes away, however that comes', async () => {
    await openTab();
    act(() => useSshStore.setState({ hosts: { me: [] } }));
    await waitFor(() => expect(open.size).toBe(0));
    expect(usePortsStore.getState().ports).toEqual([]);
  });

  it('asks for a password, for the list and for a tab, and says when it is wrong', async () => {
    password = 'pw';
    const card = await page();
    await userEvent.click(await card.findByRole('button', { name: 'Connect' }));
    await userEvent.type(screen.getByLabelText('Password'), 'no{Enter}');
    expect(await screen.findByRole('alert')).toHaveTextContent('did not accept');
    await userEvent.type(screen.getByLabelText('Password'), 'pw{Enter}');
    await userEvent.click(await card.findByRole('button', { name: 'Open 3000 in tab' }));
    const f = await frame();
    expect(screen.queryByRole('dialog')).toBeNull();

    // The connection was lost: Reload asks again.
    password = 'pw';
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    await userEvent.type(await screen.findByLabelText('Password'), 'pw{Enter}');
    await waitFor(async () => expect(await frame()).not.toBe(f));
  });

  it('says why there is no page', async () => {
    answer = { state: 'refused' };
    const card = await page();
    await userEvent.click(await card.findByRole('button', { name: 'Open 3000 in tab' }));
    expect(await screen.findByText('Nothing answers on port 3000')).toBeInTheDocument();
    answer = { state: 'forbidden' };
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText('This server does not allow port forwarding')).toBeInTheDocument();
    answer = null;
    embeds = false;
    await userEvent.click(screen.getByRole('button', { name: 'Try again' }));
    expect(await screen.findByText(/does not allow being shown/)).toBeInTheDocument();
    expect(screen.getByRole('link', { name: 'Open in browser' })).toBeInTheDocument();
    expect(screen.queryByTitle(/^Port 3000/)).toBeNull();
    embeds = true;
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    await frame();
  });

  it('in the Android app a page opens no windows', async () => {
    const f = await openTab();
    expect(f.getAttribute('sandbox')).toContain('allow-popups');
    (window as { __OCTO_APP__?: boolean }).__OCTO_APP__ = true;
    const agent = vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Mozilla/5.0 (Linux; Android 16) Chrome/140 Mobile');
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    await waitFor(async () => expect((await frame()).getAttribute('sandbox')).not.toContain('allow-popups'));
    agent.mockRestore();
  });

  it('in the app, a link is marked for its guard while it is followed', async () => {
    (window as { __OCTO_APP__?: boolean }).__OCTO_APP__ = true;
    let went = '';
    const see = (e: Event) => {
      went = (e.target as HTMLElement).closest('a')?.href ?? '';
      e.preventDefault();
    };
    window.addEventListener('click', see);
    await openTab();
    const link = screen.getByRole('link', { name: 'Open in browser' });
    expect(link).not.toHaveAttribute('target');
    await userEvent.click(link);
    expect(went).toBe('http://localhost:40001/#octo-outside');
    await waitFor(() => expect(link).toHaveAttribute('href', 'http://localhost:40001/'));
    render(<Linkified text="http://127.0.0.1:3000/#/users" />);
    await userEvent.click(screen.getByRole('link', { name: /users/ }));
    expect(went).toBe('http://127.0.0.1:3000/#/users#octo-outside');
    window.removeEventListener('click', see);
  });

  it('a pin opens the port on the page of its server', async () => {
    hosts = { '': [], '/nodes/pc': [host({ id: 'h2' })] };
    pins = [{ device_id: 'pc', kind: 'port', ref: 'h2/3000', title: ':3000', place: 'pinned' }];
    render(<App />);
    const group = within(await screen.findByRole('list', { name: 'Pinned' }));
    expect(await group.findByText('gpu-box')).toBeInTheDocument();
    await userEvent.click(group.getByRole('button', { name: ':3000' }));
    await frame();
    expect([...open.values()][0]).toMatchObject({ device_id: 'pc', host_id: 'h2', port: 3000 });
    expect(group.getByRole('button', { name: ':3000' })).toHaveAttribute('aria-current', 'true');
    await userEvent.click(screen.getByRole('button', { name: 'Port actions' }));
    expect(screen.getByRole('menuitem', { name: 'Unpin' })).toBeInTheDocument();
  });

  it('is kept while its tab is open, and opens again on the same number after a sleep', async () => {
    const f = await openTab();
    open.clear();
    vi.useFakeTimers();
    await act(() => vi.advanceTimersByTimeAsync(0));
    act(() => void document.dispatchEvent(new Event('visibilitychange')));
    await act(() => vi.advanceTimersByTimeAsync(10));
    expect([...open.values()].map((o) => o.local)).toEqual([40001]);
    expect(f).toBeInTheDocument();
    expect(PORT_KEEP_MS).toBeLessThan(5 * 60_000);
  });

  it('knows a browser on another device', () => {
    expect(isHere('127.0.0.1') && isHere('localhost')).toBe(true);
    expect(isHere('octo.example.com')).toBe(false);
  });
});
