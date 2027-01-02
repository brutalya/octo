import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, act, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from '../App';
import { useDevicesStore } from '../stores/devices';
import { useNodesStore } from '../stores/nodes';
import { useSshStore } from '../stores/ssh';
import { useThreadsStore } from '../stores/threads';
import { useViewStore } from '../stores/view';
import type { SshHost } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const KEY_A = `SHA256:${'A'.repeat(43)}`;
const KEY_B = `SHA256:${'B'.repeat(43)}`;
const nodes = [
  { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null },
  { node_id: 'pc', name: 'Pc', is_self: false, online: true, trust: 'full', agents: true, private: 'full' },
  { node_id: 'vps', name: 'Vps', is_self: false, online: true, trust: 'public', agents: false, private: 'none' },
];

/** A server as a real node sees it: a key, one password, and what runs there. */
interface Server { key: string; password: string; down?: boolean }
let server: Server;
/** The saved servers of each device, by API prefix; passwords apart, as the API never shows them. */
let kept: Record<string, (SshHost & { secret?: string })[]>;
let suggestions: unknown[];
/** The key files of each device, by API prefix. */
let keys: Record<string, unknown[]>;
let canPick: boolean;
let pickedKey: string | null;
let guest: boolean;
let pending: unknown;
let pairing: unknown;
let pcFull: boolean;
/** Answers held back, by method and path, until released. */
let held: Record<string, Promise<void>>;
let f: ReturnType<typeof vi.fn>;
interface Sent { password?: string; path?: string; kind: string }

const connect = (hostKey: string | null, auth: Sent, secret?: string) => {
  if (server.down) return { state: 'unreachable', error: 'connection refused' };
  if (hostKey === null) return { state: 'unknown_key', fingerprint: server.key };
  if (hostKey !== server.key) return { state: 'changed_key', trusted: hostKey, fingerprint: server.key };
  const given = secret ?? auth.password;
  if (auth.kind === 'key') {
    if (auth.path === '~/none') return { state: 'key_unreadable' };
    if (given !== 'phrase') return { state: 'needs_passphrase', wrong: given !== undefined };
  } else {
    if (!given) return { state: 'needs_password' };
    if (given !== server.password) return { state: 'auth_failed' };
  }
  return { state: 'ok', os: 'Linux', arch: 'x86_64', octo_installed: false, octo_running: null, octo_version: null };
};
const view = (h: SshHost & { secret?: string }): SshHost => ({ ...h, secret: undefined }) as SshHost;

function ssh(prefix: string, path: string, method: string, body: Record<string, unknown>): Response {
  const list = (kept[prefix] ??= []);
  if (path === '/suggestions') return json(prefix === '' ? suggestions : []);
  if (path === '/keys') return json(keys[prefix] ?? []);
  if (path === '/check') return json(connect((body.host_key as string | null) ?? null, body.auth as Sent, body.secret as string | undefined));
  if (path === '/hosts' && method === 'GET') return json(list.map(view));
  if (path === '/hosts') {
    const auth = body.auth as Sent;
    const h = {
      ...(body as unknown as SshHost), id: `h${list.length + 1}`, name: (body.name as string) || `${String(body.user)}@${String(body.host)}`, secret: auth.password,
      auth: auth.kind === 'key' ? { kind: 'key' as const, path: auth.path ?? '' } : { kind: 'password' as const, saved: auth.password !== undefined },
    };
    list.push(h);
    return json(view(h), 201);
  }
  const [, id, act] = /^\/hosts\/([^/]+)(?:\/(.+))?$/.exec(path) ?? [];
  const h = list.find((x) => x.id === id);
  if (!h) return json({ error: 'not found' }, 404);
  if (act === 'check') return json(connect(h.host_key, h.auth.kind === 'key' ? h.auth : { kind: 'password', password: h.secret }, body.secret as string | undefined));
  if (act === 'trust-key') {
    if (h.host_key && h.host_key !== body.fingerprint && h.host_key !== body.replaces) return json({ error: 'another host key is trusted' }, 409);
    h.host_key = body.fingerprint as string;
    return json(view(h));
  }
  if (act === 'ports') return json({ state: 'ok', ports: [] });
  if (act === 'node') return json({ state: 'ok', system: 'Ubuntu', node: { state: 'none', version: '0.2.29', linger: false } });
  if (act === 'relay') return json({ state: 'ok', relay: { state: 'impossible', why: 'not here' } });
  if (act?.startsWith('node/')) return json({ error: 'not found' }, 404);
  if (method === 'DELETE') {
    kept[prefix] = list.filter((x) => x !== h);
    return new Response(null, { status: 204 });
  }
  const { auth, ...rest } = body as unknown as SshHost & { auth?: Sent };
  if (rest.host !== h.host || rest.port !== h.port) h.host_key = null;
  Object.assign(h, rest);
  if (auth) {
    h.secret = auth.password;
    h.auth = auth.kind === 'key' ? { kind: 'key', path: auth.path ?? '' } : { kind: 'password', saved: auth.password !== undefined };
  }
  return json(view(h));
}

const sent = (method: string, url: string) =>
  f.mock.calls.filter((c) => c[0] === url && ((c[1] as RequestInit | undefined)?.method ?? 'GET') === method)
    .map((c) => JSON.parse(((c[1] as RequestInit).body as string | undefined) ?? '{}') as Record<string, unknown>);
const button = (name: string | RegExp) => screen.findByRole('button', { name });
const click = async (name: string | RegExp) => userEvent.click(await button(name));
const saved = (over: Partial<SshHost> & { secret?: string } = {}) => ({
  id: 'h1', name: 'gpu-box', user: 'me', host: '192.0.2.40', port: 22, host_key: KEY_A, device_id: null,
  auth: { kind: 'password' as const, saved: true }, secret: 'pw', ...over,
});

/** Opens the dialog on its SSH way. */
async function openSsh() {
  render(<App />);
  await click('Add device');
  await click('SSH');
}
async function fillIn(address: string, name = '') {
  if (name) await userEvent.type(screen.getByLabelText('Name'), name);
  await userEvent.type(screen.getByLabelText('Address'), address);
}

beforeEach(() => {
  localStorage.clear();
  useViewStore.setState({ page: null, settings: false, adding: false, relayCode: null });
  useNodesStore.setState({ nodes: [], selectedId: null });
  useThreadsStore.setState({ threads: [], activeId: null, menuOpen: false, error: null });
  useDevicesStore.setState({ lists: {}, access: {}, accessAt: {} });
  useSshStore.setState({ hosts: {} });
  server = { key: KEY_A, password: 'pw' };
  kept = {};
  suggestions = [];
  keys = {};
  canPick = false;
  pickedKey = null;
  guest = false;
  pending = null;
  pairing = { stage: 'idle', invite: null, error: null };
  pcFull = true;
  held = {};
  f = vi.fn(async (url: string, init?: RequestInit) => {
    const method = init?.method ?? 'GET';
    const m = /^\/api(\/nodes\/pc|\/nodes\/vps)?\/ssh(\/.+)$/.exec(url);
    if (m) {
      const answer = m[1] === '/nodes/vps' ? json({ error: 'forbidden' }, 403) : ssh(m[1] ?? '', m[2], method, JSON.parse((init?.body as string | undefined) ?? '{}') as Record<string, unknown>);
      await held[`${method} ${url}`];
      return answer;
    }
    if (url === '/api/nodes') return json(nodes);
    if (url === '/api/nodes/pc/access') return json({ agents: true, private_files: pcFull });
    if (url === '/api/nodes/vps/access') return json({ agents: false, private_files: false });
    if (url === '/api/network') return json({ joined: true, name: 'Home net', relay_host: 'r', devices: 3, removed_by: null, guest });
    if (url === '/api/settings') return json({ ollama_url: '', openrouter_api_key: null, relay_url: 'ws://r/relay', node_name: 'Home', network_name: null, suggested_name: 'devbox' });
    if (url === '/api/settings/files') return json({ can_pick_key: canPick });
    if (url === '/api/settings/files/pick-key') {
      await held[`${method} ${url}`];
      return json({ path: pickedKey });
    }
    if (url === '/api/pairing') return json(pairing);
    if (url === '/api/pairing/pending') return pending ? json(pending) : json({}, 404);
    if (url === '/api/pairing/invite') return json({ code: 'ws://r/relay#TOK', expires_at: Math.floor(Date.now() / 1000) + 300 });
    if (url.endsWith('/storage')) return json({ error: 'forbidden' }, 403);
    if (/\/(threads|providers|windows\/pins|files|storage\/.*)$/.test(url)) return json([]);
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('Add device by SSH', () => {
  it('first connect with a password: key, password, what is there, then a device of its own', async () => {
    await openSsh();
    console.log('[Step 1/4] the address; the key is confirmed before anything is sent');
    await fillIn('root@192.0.2.7', 'vps-2');
    await click('Check');
    expect(await screen.findByRole('dialog', { name: 'First connection to vps-2' })).toHaveTextContent(KEY_A);
    console.log('[Step 2/4] the server wants a password: a wrong one, then the right one');
    await click('Trust and connect');
    await screen.findByRole('dialog', { name: 'Password for root@vps-2' });
    await userEvent.type(screen.getByLabelText('Password'), 'nope{Enter}');
    expect(await screen.findByRole('alert')).toHaveTextContent('The server did not accept this sign-in');
    await userEvent.clear(screen.getByLabelText('Password'));
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    await click('Check');
    console.log('[Step 3/4] signed in');
    expect(await screen.findByRole('status')).toHaveTextContent('Linux · x86_64Octo is not installed');
    expect(kept['']).toEqual([]);
    await click('Add as SSH only');
    console.log('[Step 4/4] its page is open and the sidebar has it');
    expect(await button('vps-2, SSH only')).toHaveAttribute('aria-current', 'page');
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(screen.getByRole('region', { name: 'Connection' })).toHaveTextContent('root@192.0.2.7 · password saved · from Home');
    expect(sent('POST', '/api/ssh/hosts')).toEqual([
      { name: 'vps-2', user: 'root', host: '192.0.2.7', port: 22, auth: { kind: 'password', password: 'pw' }, host_key: KEY_A, device_id: null },
    ]);
  });

  const ED = { path: '~/.ssh/id_ed25519', kind: 'ed25519' };
  const WORK = { path: '~/.ssh/work', kind: null };
  const keyField = () => screen.findByLabelText('Key file');

  it('a key in ~/.ssh is chosen from the start, another one from the list', async () => {
    keys[''] = [ED, WORK];
    await openSsh();
    expect(await keyField()).toHaveValue('~/.ssh/id_ed25519');
    expect(screen.queryByRole('button', { name: 'Choose file' })).toBeNull();
    await fillIn('me@192.0.2.40');
    await click('Keys in ~/.ssh');
    expect(await button(/^id_ed25519/)).toHaveAttribute('aria-pressed', 'true');
    await click('work');
    expect(screen.queryByRole('group', { name: 'Keys in ~/.ssh' })).toBeNull();
    expect(await keyField()).toHaveValue('~/.ssh/work');
    await click('Check');
    await waitFor(() => expect(sent('POST', '/api/ssh/check')[0].auth).toEqual({ kind: 'key', path: '~/.ssh/work' }));
  });

  it('Escape closes the list of keys, not the form', async () => {
    keys[''] = [ED];
    await openSsh();
    await click('Keys in ~/.ssh');
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('group', { name: 'Keys in ~/.ssh' })).toBeNull();
    expect(await keyField()).toBeInTheDocument();
  });

  it('without keys the form starts on Password, and Key has an empty field', async () => {
    await openSsh();
    await click('Key');
    expect(await keyField()).toHaveValue('');
    expect(await keyField()).toHaveAttribute('placeholder', 'Path to the key');
    expect(screen.queryByRole('button', { name: 'Keys in ~/.ssh' })).toBeNull();
  });

  it('a key file is picked in the native dialog; a cancelled one changes nothing', async () => {
    canPick = true;
    keys[''] = [ED];
    await openSsh();
    await click('Choose file');
    await waitFor(() => expect(sent('POST', '/api/settings/files/pick-key')).toHaveLength(1));
    expect(await keyField()).toHaveValue('~/.ssh/id_ed25519');
    pickedKey = '/media/stick/key';
    await click('Choose file');
    await waitFor(() => expect(screen.getByLabelText('Key file')).toHaveValue('/media/stick/key'));
  });

  it('another device to connect from has keys of its own and no file dialog here', async () => {
    canPick = true;
    keys = { '': [ED], '/nodes/pc': [WORK] };
    await openSsh();
    await button('Choose file');
    await userEvent.type(await keyField(), 'x');
    await userEvent.selectOptions(await screen.findByLabelText('Connect from'), 'Pc');
    await waitFor(() => expect(screen.getByLabelText('Key file')).toHaveValue('~/.ssh/work'));
    expect(screen.queryByRole('button', { name: 'Choose file' })).toBeNull();
  });

  it('keys that arrive late do not replace what is being typed or checked', async () => {
    keys[''] = [ED];
    let release = () => {};
    held['GET /api/ssh/keys'] = new Promise<void>((r) => (release = r));
    await openSsh();
    await fillIn('me@192.0.2.40');
    await click('Check');
    await button('Trust and connect');
    await act(async () => release());
    await click('Trust and connect');
    expect(await screen.findByRole('dialog', { name: /^Password for/ })).toBeInTheDocument();
    expect(sent('POST', '/api/ssh/check').map((c) => (c.auth as Sent).kind)).toEqual(['password', 'password']);
  });

  it('keys that arrived after a password check are offered when Key is chosen', async () => {
    keys[''] = [ED];
    server.down = true;
    let release = () => {};
    held['GET /api/ssh/keys'] = new Promise<void>((r) => (release = r));
    await openSsh();
    await fillIn('me@192.0.2.40');
    await click('Check');
    await screen.findByText('connection refused');
    await act(async () => release());
    await click('Key');
    expect(await keyField()).toHaveValue('~/.ssh/id_ed25519');
  });

  it('a file picked after the check began does not drop its question', async () => {
    canPick = true;
    keys[''] = [ED];
    pickedKey = '/media/stick/key';
    let release = () => {};
    held['POST /api/settings/files/pick-key'] = new Promise<void>((r) => (release = r));
    await openSsh();
    await fillIn('me@192.0.2.40');
    await click('Choose file');
    await click('Check');
    await button('Trust and connect');
    await act(async () => release());
    await click('Trust and connect');
    await screen.findByRole('dialog', { name: 'Passphrase for the key' });
    expect(sent('POST', '/api/ssh/check').map((c) => (c.auth as Sent).path)).toEqual([ED.path, ED.path]);
  });

  it('another key does not get the passphrase of the one before', async () => {
    keys[''] = [ED, WORK];
    await openSsh();
    await fillIn('me@192.0.2.40');
    await click('Check');
    await click('Trust and connect');
    await userEvent.type(await screen.findByLabelText('Passphrase'), 'x{Enter}');
    await screen.findByText('This passphrase does not open the key');
    await click('Cancel');
    await click('Keys in ~/.ssh');
    await click('work');
    await click('Check');
    expect(await screen.findByLabelText('Passphrase')).toHaveValue('');
  });

  it('a suggestion with a key Octo cannot use does not get another one', async () => {
    keys[''] = [ED];
    suggestions = [{ name: 'odd', host: 'odd.example.com', user: 'me', port: 22, key: null, other_key: true }];
    await openSsh();
    await click('odd');
    expect(await keyField()).toHaveValue('');
  });

  it('back on a phone closes the list of keys, not the form', async () => {
    vi.spyOn(navigator, 'userAgent', 'get').mockReturnValue('Android');
    keys[''] = [ED];
    await openSsh();
    await click('Keys in ~/.ssh');
    act(() => window.history.back());
    await waitFor(() => expect(screen.queryByRole('group', { name: 'Keys in ~/.ssh' })).toBeNull());
    expect(await keyField()).toBeInTheDocument();
  });

  it('a suggestion without a key gets the default one, as ssh does', async () => {
    keys[''] = [ED];
    suggestions = [{ name: 'plain', host: 'plain.example.com', user: 'me', port: 22, key: null }];
    await openSsh();
    await click('Password');
    await click('plain');
    expect(await keyField()).toHaveValue('~/.ssh/id_ed25519');
  });

  it('a password not to be remembered is not sent to be saved', async () => {
    await openSsh();
    await fillIn('root@192.0.2.7');
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    await userEvent.click(screen.getByRole('checkbox', { name: 'Remember on this device' }));
    await click('Check');
    await click('Trust and connect');
    await click('Add as SSH only');
    await waitFor(() => expect(sent('POST', '/api/ssh/hosts')).toHaveLength(1));
    expect(sent('POST', '/api/ssh/hosts')[0].auth).toEqual({ kind: 'password' });
  });

  it('a suggestion fills the form; the passphrase of its key is asked for and not saved', async () => {
    suggestions = [{ name: 'git-box', host: 'git.example.com', user: 'git', port: 2222, key: '~/.ssh/id' }];
    await openSsh();
    await click('git-box');
    expect(screen.getByLabelText('Address')).toHaveValue('git@git.example.com:2222');
    expect(screen.getByLabelText('Key file')).toHaveValue('~/.ssh/id');
    await click('Check');
    await click('Trust and connect');
    await screen.findByRole('dialog', { name: 'Passphrase for the key' });
    await userEvent.type(screen.getByLabelText('Passphrase'), 'x{Enter}');
    expect(await screen.findByText('This passphrase does not open the key')).toBeInTheDocument();
    await userEvent.clear(screen.getByLabelText('Passphrase'));
    await userEvent.type(screen.getByLabelText('Passphrase'), 'phrase{Enter}');
    await click('Add as SSH only');
    await waitFor(() => expect(sent('POST', '/api/ssh/hosts')).toHaveLength(1));
    expect(sent('POST', '/api/ssh/hosts')[0]).toMatchObject({ port: 2222, auth: { kind: 'key', path: '~/.ssh/id' } });
    expect(JSON.stringify(sent('POST', '/api/ssh/hosts'))).not.toContain('phrase');
  });

  it('another address is another server: what was trusted and found is forgotten', async () => {
    await openSsh();
    await fillIn('root@192.0.2.7');
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    await click('Check');
    await click('Trust and connect');
    await button('Add as SSH only');
    await userEvent.type(screen.getByLabelText('Address'), '0');
    expect(screen.queryByRole('button', { name: 'Add as SSH only' })).toBeNull();
    await click('Check');
    await screen.findByRole('dialog', { name: /^First connection/ });
    expect(sent('POST', '/api/ssh/check').at(-1)).toMatchObject({ host: '192.0.2.70', host_key: null });
  });

  it('a server that does not answer says why; the form stays', async () => {
    server.down = true;
    await openSsh();
    await fillIn('root@192.0.2.7');
    await click('Check');
    expect(await screen.findByRole('alert')).toHaveTextContent('connection refused');
    expect(screen.getByLabelText('Address')).toHaveValue('root@192.0.2.7');
  });

  it('connects from another own device, and keeps the server there', async () => {
    await openSsh();
    const from = await screen.findByLabelText('Connect from');
    expect(within(from).getAllByRole('option').map((o) => o.textContent)).toEqual(['Home (this device)', 'Pc']);
    await userEvent.selectOptions(from, 'Pc');
    await fillIn('root@192.0.2.7');
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    expect(screen.getByRole('checkbox', { name: 'Remember on Pc' })).toBeChecked();
    await click('Check');
    await click('Trust and connect');
    await click('Add as SSH only');
    expect(await screen.findByText('root@192.0.2.7 · password saved · from Pc')).toBeInTheDocument();
    expect(sent('POST', '/api/ssh/check')).toHaveLength(0);
    expect(kept['/nodes/pc']).toHaveLength(1);
  });

  it('the picked device goes offline: nothing is sent elsewhere', async () => {
    await openSsh();
    await userEvent.selectOptions(await screen.findByLabelText('Connect from'), 'Pc');
    await fillIn('root@192.0.2.7');
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    act(() => useNodesStore.setState({ nodes: nodes.map((n) => (n.node_id === 'pc' ? { ...n, online: false } : n)) as never }));
    expect(screen.getByRole('button', { name: 'Check' })).toBeDisabled();
  });

  it('the picked device goes offline while its key is asked about: the password goes nowhere else', async () => {
    await openSsh();
    await userEvent.selectOptions(await screen.findByLabelText('Connect from'), 'Pc');
    await fillIn('root@192.0.2.7');
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    await click('Check');
    await button('Trust and connect');
    act(() => useNodesStore.setState({ nodes: nodes.map((n) => (n.node_id === 'pc' ? { ...n, online: false } : n)) as never }));
    expect(screen.queryByRole('button', { name: 'Trust and connect' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Check' })).toBeDisabled();
    expect(sent('POST', '/api/ssh/check')).toHaveLength(0);
  });

  it('a device that pairs meanwhile is announced, and its end does not close the form', async () => {
    await openSsh();
    await fillIn('root@192.0.2.7');
    pending = { sas: '123456', peer_name: 'Phone' };
    expect(await screen.findByText('Phone is waiting for your answer', {}, { timeout: 4000 })).toBeInTheDocument();
    pending = null;
    await waitFor(() => expect(screen.queryByText('Phone is waiting for your answer')).toBeNull(), { timeout: 4000 });
    expect(screen.getByLabelText('Address')).toHaveValue('root@192.0.2.7');
  });

  it('closed while the server is being added: the page does not jump there later', async () => {
    await openSsh();
    await fillIn('root@192.0.2.7');
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    await click('Check');
    await click('Trust and connect');
    let release = () => {};
    held['POST /api/ssh/hosts'] = new Promise((r) => { release = r; });
    await click('Add as SSH only');
    await click('Close');
    release();
    expect(await button('root@192.0.2.7, SSH only')).toBeInTheDocument();
    expect(useViewStore.getState().page).toBeNull();
  });

  it('a guest cannot invite but can add a server', async () => {
    guest = true;
    render(<App />);
    await click('Add device');
    expect(await screen.findByText('Only a device with full access to Private can add devices')).toBeInTheDocument();
    await click('SSH');
    expect(screen.getByLabelText('Address')).toBeInTheDocument();
  });
});

describe('SSH device page', () => {
  const openPage = async () => {
    render(<App />);
    await click('gpu-box, SSH only');
    await screen.findByRole('region', { name: 'Connection' });
  };

  it('a renamed server keeps its password and key without connecting', async () => {
    kept[''] = [saved()];
    await openPage();
    await click('Edit');
    await userEvent.clear(screen.getByLabelText('Name'));
    await userEvent.type(screen.getByLabelText('Name'), 'gpu');
    await click('Save');
    expect(await button('gpu, SSH only')).toBeInTheDocument();
    expect(kept[''][0]).toMatchObject({ name: 'gpu', host_key: KEY_A, secret: 'pw' });
    expect(f.mock.calls.filter((c) => String(c[0]).endsWith('/check'))).toHaveLength(0);
  });

  it('the server has another key: it is shown next to the saved one and trusted only by choice', async () => {
    kept[''] = [saved()];
    server.key = KEY_B;
    await openPage();
    await click('Edit');
    await click('Check');
    const d = await screen.findByRole('dialog', { name: 'gpu-box has a different key' });
    expect(d).toHaveTextContent(KEY_A);
    expect(d).toHaveTextContent(KEY_B);
    expect(kept[''][0].host_key).toBe(KEY_A);
    await click('Trust the new key');
    expect(await within(await screen.findByRole('dialog', { name: /SSH access/ })).findByRole('status')).toHaveTextContent('Linux');
    expect(sent('POST', '/api/ssh/hosts/h1/trust-key')).toEqual([{ fingerprint: KEY_B, replaces: KEY_A }]);
    await click('Save');
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(kept[''][0]).toMatchObject({ host_key: KEY_B, secret: 'pw' });
  });

  it('closed while the new key is being trusted: Save does not bring the old key back', async () => {
    kept[''] = [saved()];
    server.key = KEY_B;
    await openPage();
    await click('Edit');
    await click('Check');
    let release = () => {};
    held['POST /api/ssh/hosts/h1/trust-key'] = new Promise((r) => { release = r; });
    await click('Trust the new key');
    const d = screen.getByRole('dialog', { name: 'gpu-box has a different key' });
    await userEvent.click(within(d).getByText('Close', { selector: 'button' }));
    release();
    await act(async () => {});
    await click('Check');
    await click('Save');
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(kept[''][0].host_key).toBe(KEY_B);
  });

  it('an emptied name is not a change', async () => {
    kept[''] = [saved()];
    await openPage();
    await click('Edit');
    await userEvent.clear(screen.getByLabelText('Name'));
    expect(screen.queryByRole('button', { name: 'Save' })).toBeNull();
  });

  it('moved to another address: the new key and password are saved with it', async () => {
    kept[''] = [saved()];
    server = { key: KEY_B, password: 'new' };
    await openPage();
    await click('Edit');
    await userEvent.clear(screen.getByLabelText('Address'));
    await userEvent.type(screen.getByLabelText('Address'), 'me@192.0.2.41');
    await click('Check');
    await click('Trust and connect');
    await userEvent.type(await screen.findByLabelText('Password'), 'new{Enter}');
    await click('Save');
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(kept[''][0]).toMatchObject({ host: '192.0.2.41', host_key: KEY_B, secret: 'new' });
  });

  it('Remove asks first; then it is gone from the sidebar and its page closes', async () => {
    kept[''] = [saved()];
    await openPage();
    await click('Remove...');
    await click('Cancel');
    expect(kept['']).toHaveLength(1);
    await click('Remove...');
    await click('Remove');
    await waitFor(() => expect(screen.queryByRole('button', { name: 'gpu-box, SSH only' })).toBeNull());
    expect(screen.queryByRole('region', { name: 'Connection' })).toBeNull();
    expect(kept['']).toEqual([]);
  });
});

describe('SSH devices of another device', () => {
  it('go when it takes its full access back', async () => {
    kept['/nodes/pc'] = [saved()];
    render(<App />);
    await button('gpu-box, SSH only');
    pcFull = false;
    await act(() => useDevicesStore.getState().refresh('pc'));
    await waitFor(() => expect(screen.queryByRole('button', { name: 'gpu-box, SSH only' })).toBeNull());
  });

  it('an older answer does not replace a newer list', async () => {
    render(<App />);
    await button('Pc, online');
    await waitFor(() => expect(useSshStore.getState().hosts.me).toEqual([]));
    const me = useNodesStore.getState().nodes[0];
    let release = () => {};
    held['GET /api/ssh/hosts'] = new Promise((r) => { release = r; });
    const old = useSshStore.getState().loadFrom(me);
    delete held['GET /api/ssh/hosts'];
    kept[''] = [saved()];
    await act(() => useSshStore.getState().loadFrom(me));
    release();
    await act(() => old);
    expect(await button('gpu-box, SSH only')).toBeInTheDocument();
  });
});

describe('SSH access to a network device', () => {
  it('is added on its page, and does not make a second device', async () => {
    render(<App />);
    await click('Vps, online');
    await click('Add SSH access');
    const d = await screen.findByRole('dialog', { name: 'SSH access to Vps' });
    expect(within(d).getByLabelText('Name')).toHaveValue('Vps');
    expect(within(d).queryByRole('button', { name: 'Relay' })).toBeNull();
    await fillIn('root@192.0.2.7');
    await userEvent.type(screen.getByLabelText('Password'), 'pw');
    await click('Check');
    await click('Trust and connect');
    await userEvent.click(within(await screen.findByRole('dialog', { name: 'SSH access to Vps' })).getByRole('button', { name: 'Add SSH access' }));
    expect(await screen.findByText('root@192.0.2.7 · password saved · from Home')).toBeInTheDocument();
    expect(kept[''][0].device_id).toBe('vps');
    expect(screen.queryByRole('button', { name: /SSH only/ })).toBeNull();
  });

  it('left the network: its SSH access is a device of its own', async () => {
    kept[''] = [saved({ name: 'old', device_id: 'gone' })];
    render(<App />);
    expect(await button('old, SSH only')).toBeInTheDocument();
  });
});
