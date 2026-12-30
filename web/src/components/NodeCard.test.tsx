import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from '../App';
import { useDevicesStore } from '../stores/devices';
import { useNodeRunsStore } from '../stores/nodeRuns';
import { useNodesStore } from '../stores/nodes';
import { useSshStore } from '../stores/ssh';
import { useViewStore } from '../stores/view';
import { usePortsStore } from '../stores/ports';
import type { NodeAnswer, NodeInfo, NodeRun, NodeStep, RunEnd, ServerNode, SshHost } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const me: NodeInfo = { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null };
const vps: NodeInfo = { node_id: 'vps', name: 'Vps', is_self: false, online: true, trust: 'public', agents: true, private: 'stores' };
const NONE: ServerNode = { state: 'none', version: '0.2.29', linger: true };
const HERE: ServerNode = { state: 'running', version: '0.2.29', update: null, network: { kind: 'here', device_id: 'vps' } };

/** The server and what is done there, as the API of this device tells it. */
let node: ServerNode;
let nodes: NodeInfo[];
let host: SshHost;
let needs: string | null;
let down: boolean;
let run: NodeRun | null;
let log: string[];
let removed: string[];
let guest: boolean;
let page: NodeAnswer;
let f: ReturnType<typeof vi.fn>;

const STEPS: Record<string, NodeStep[]> = {
  install: ['check', 'download', 'service', 'network'], update: ['check', 'download', 'service'], restart: ['service'],
  add: ['network'], move: ['network'], uninstall: ['service', 'network'],
};
const failed = (secret: unknown) => {
  if (down) return { state: 'failed', check: { state: 'unreachable', error: 'connection refused' } };
  if (needs === null || secret === needs) return null;
  return { state: 'failed', check: secret ? { state: 'auth_failed' } : { state: 'needs_password' } };
};

function api(url: string, method: string, body: Record<string, unknown>): Response {
  if (url === '/api/nodes') return json(nodes);
  if (url === '/api/ssh/hosts') return json([host]);
  if (url === '/api/network') return json({ joined: true, name: 'n', relay_host: 'r', devices: nodes.length, removed_by: null, guest });
  if (url.startsWith('/api/nodes/') && method === 'DELETE') {
    removed.push(url);
    return new Response(null, { status: 204 });
  }
  const at = '/api/ssh/hosts/h1/node';
  if (url === '/api/ssh/hosts/h1/ports') return json({ state: 'ok', ports: [] });
  if (url === at) return json(failed(body.secret) ?? { state: 'ok', system: 'Ubuntu', node });
  if (url === `${at}/page`) return json(failed(body.secret) ?? page);
  if (url === '/api/windows/ports') return json(failed(body.secret) ?? { state: 'open', id: 'p1', local: 17878, embeds: true });
  if (url.startsWith('/api/windows/ports/p1/check')) return json({ state: 'open', id: 'p1', local: 17878, embeds: true });
  if (url.startsWith('/api/windows/ports/')) return new Response(null, { status: 204 });
  if (url === `${at}/log`) return json(failed(body.secret) ?? { state: 'log', lines: ['first line', 'last line'] });
  if (url === `${at}/run` && method === 'POST') {
    const no = failed(body.secret);
    if (no) return json(no);
    run = { relay: false, steps: STEPS[(body.action as { kind: string }).kind], at: 0, log: [], next: 0, cancellable: true, end: null };
    return json({ state: 'started', run });
  }
  if (url === `${at}/run/cancel`) {
    if (!run?.cancellable) return json({ error: 'too late to cancel' }, 409);
    run = { ...run, cancellable: false };
    return new Response(null, { status: 204 });
  }
  if (url.startsWith(`${at}/run?from=`)) {
    const from = Number(url.split('=')[1]);
    return run ? json({ ...run, log: log.slice(from), next: log.length }) : json({ error: 'not found' }, 404);
  }
  if (url === '/api/nodes/vps/access') return json({ agents: true, private_files: false });
  if (url === '/api/settings') return json({ ollama_url: '', openrouter_api_key: null, relay_url: 'ws://r/relay', node_name: 'Home', network_name: null, suggested_name: 'devbox' });
  if (url === '/api/settings/files') return json({ can_pick_key: false });
  if (url === '/api/pairing') return json({ stage: 'idle', invite: null, error: null });
  if (url === '/api/ssh/keys' || /\/(threads|providers|windows\/pins|files|terminals)$/.test(url)) return json([]);
  return json({}, 404);
}

const sent = (url: string) => f.mock.calls.filter((c) => c[0] === url && (c[1] as RequestInit | undefined)?.method === 'POST')
  .map((c) => JSON.parse(((c[1] as RequestInit).body as string | undefined) ?? '{}') as Record<string, unknown>);
const actions = () => sent('/api/ssh/hosts/h1/node/run').map((b) => b.action);
const card = () => screen.findByRole('region', { name: 'Octo node' });
const says = async (text: string | RegExp) => waitFor(async () => expect(within(await card()).getByRole('status')).toHaveTextContent(text));
const press = async (name: string | RegExp) => userEvent.click(await within(await card()).findByRole('button', { name }));
const pick = async (name: string) => {
  await press('Node actions');
  await userEvent.click(await screen.findByRole('menuitem', { name }));
};
const going = (): NodeRun => {
  if (!run) throw new Error('nothing was started');
  return run;
};
const end = (e: RunEnd, at = going().steps.length - 1) => {
  run = { ...going(), at, cancellable: false, end: e };
};

async function open(device = 'ssh:me:h1') {
  render(<App />);
  await waitFor(() => expect(useSshStore.getState().hosts.me).toHaveLength(1));
  act(() => useViewStore.getState().openDevice(device));
}

beforeEach(() => {
  localStorage.clear();
  node = NONE;
  nodes = [me];
  host = { id: 'h1', name: 'vps-2', user: 'me', host: '192.0.2.40', port: 22, host_key: `SHA256:${'A'.repeat(43)}`, device_id: null, auth: { kind: 'password', saved: true } };
  needs = null;
  down = false;
  run = null;
  log = [];
  removed = [];
  guest = false;
  page = { state: 'page', port: 7878, token: 'tok-1' };
  usePortsStore.getState().ports.forEach((p) => usePortsStore.getState().close(p.key));
  f = vi.fn(async (url: string, init?: RequestInit) => api(url, init?.method ?? 'GET', JSON.parse((init?.body as string | undefined) ?? '{}') as Record<string, unknown>));
  vi.stubGlobal('fetch', f);
  useNodeRunsStore.setState({ runs: {}, shown: null });
  useSshStore.setState({ hosts: {} });
  useDevicesStore.setState({ access: {} });
  useNodesStore.setState({ nodes: [me], selectedId: null });
  useViewStore.setState({ page: null, settings: false, adding: false });
});
afterEach(() => vi.unstubAllGlobals());

describe('the Octo node of a server', () => {
  it('is installed after its plan was shown, and the page becomes the one of the new device', async () => {
    await open();
    await says('Not installed');
    await press('Install');
    const plan = await screen.findByRole('dialog', { name: 'Install Octo node on vps-2' });
    expect(plan).toHaveTextContent('octo-server 0.2.29');
    expect(plan).toHaveTextContent('loginctl enable-linger');
    expect(plan).toHaveTextContent('let Home run agents on it');
    expect(within(plan).getByRole('radio', { name: 'Stores copies' })).toBeChecked();
    expect(actions()).toEqual([]);
    await userEvent.click(within(plan).getByRole('button', { name: 'Install' }));
    expect(actions()).toEqual([{ kind: 'install', name: 'vps-2', private: 'stores', linger: true }]);

    const work = await screen.findByRole('dialog', { name: 'Installing on vps-2' });
    log = ['$ systemctl --user restart octo-node.service'];
    run = { ...going(), at: 2 };
    await waitFor(() => expect(within(work).getByText('Starting the service')).toHaveAttribute('aria-current', 'step'), { timeout: 3000 });
    expect(within(work).getByText('Downloaded octo-server')).toBeVisible();
    expect(within(work).getByLabelText('Output')).toHaveTextContent('systemctl --user restart');

    node = HERE;
    nodes = [me, vps];
    host = { ...host, device_id: 'vps' };
    end({ state: 'done' });
    await within(work).findByText('Done', undefined, { timeout: 3000 });
    await waitFor(() => expect(useViewStore.getState().page?.device).toBe('vps'));
    // Output is asked for from where it was, so nothing is shown twice.
    expect(within(work).getByLabelText('Output').textContent).toBe(log[0]);
    await userEvent.click(within(work).getAllByRole('button', { name: 'Close' })[1]);
    await says('0.2.29 · in this network as Vps');
  });

  it('gives the level that was chosen, and says what Full means', async () => {
    await open();
    await press('Install');
    expect(screen.queryByText(/on all your devices/)).toBeNull();
    await userEvent.click(await screen.findByRole('radio', { name: 'Full' }));
    expect(screen.getByText(/see Private chats and files on all your devices/)).toBeVisible();
    expect(screen.getByText('give it the Private key')).toBeVisible();
    expect(screen.getByText('let it add, remove and trust devices')).toBeVisible();
    await userEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Install' }));
    expect(actions()).toMatchObject([{ private: 'full' }]);
  });

  it('nothing runs when the plan is cancelled', async () => {
    await open();
    await press('Install');
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(actions()).toEqual([]);
  });

  it('a run can be cancelled until it is too late', async () => {
    await open();
    await press('Install');
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Install' }));
    const work = await screen.findByRole('dialog', { name: 'Installing on vps-2' });
    await userEvent.click(await within(work).findByRole('button', { name: 'Cancel' }));
    await within(work).findByText('Cancelling');
    expect(sent('/api/ssh/hosts/h1/node/run/cancel')).toHaveLength(1);
    end({ state: 'cancelled', undone: true }, 1);
    await within(work).findByText('Cancelled. The changes were taken back.', undefined, { timeout: 3000 });
  });

  it('a run goes on when its window is closed, and a reload finds it again', async () => {
    node = HERE;
    run = { relay: false, steps: STEPS.update, at: 1, log: [], next: 0, cancellable: true, end: null };
    log = ['downloading'];
    await open();
    await says('Octo is at work on this server');
    expect(screen.queryByRole('dialog')).toBeNull();
    await press('Show');
    const work = await screen.findByRole('dialog', { name: 'Updating the node on vps-2' });
    expect(within(work).getByLabelText('Output')).toHaveTextContent('downloading');
    await userEvent.click(within(work).getByRole('button', { name: 'Close' }));
    end({ state: 'failed', why: 'The checksum is another one', undone: true }, 1);
    await waitFor(async () => expect(within(await card()).getByRole('status')).toHaveTextContent('0.2.29'), { timeout: 3000 });
    // One request finds the run, not one per render.
    expect(f.mock.calls.filter((c) => c[0] === '/api/ssh/hosts/h1/node/run?from=0')).toHaveLength(1);
  });

  it('a failure says why and what became of the changes', async () => {
    node = { ...HERE, version: '0.2.28', update: '0.2.29' } as ServerNode;
    await open();
    await press('Update to 0.2.29');
    expect(actions()).toEqual([{ kind: 'update' }]);
    end({ state: 'failed', why: 'The checksum is another one', undone: true }, 1);
    expect(await screen.findByRole('alert', undefined, { timeout: 3000 })).toHaveTextContent('The checksum is another one. The changes were taken back.');
  });

  it('a password that is not saved is asked for once and used for the next step too', async () => {
    needs = 'pw';
    await open();
    await says('Sign in to see the node');
    await press('Connect');
    await userEvent.type(await screen.findByLabelText('Password'), 'no{Enter}');
    await screen.findByText('The server did not accept this password');
    await userEvent.type(screen.getByLabelText('Password'), 'pw{Enter}');
    await says('Not installed');
    await press('Install');
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Install' }));
    expect(sent('/api/ssh/hosts/h1/node/run')).toMatchObject([{ secret: 'pw' }]);
  });

  it('what was typed for one way to sign in is not sent for another', async () => {
    host = { ...host, auth: { kind: 'key', path: '~/.ssh/id' } };
    needs = 'phrase';
    await open();
    await press('Connect');
    await userEvent.type(await screen.findByLabelText('Password'), 'phrase{Enter}');
    await says('Not installed');
    needs = null;
    const asked = () => sent('/api/ssh/hosts/h1/node');
    const before = asked().length;
    host = { ...host, auth: { kind: 'password', saved: true } };
    await act(() => useSshStore.getState().loadFrom(me));
    await waitFor(() => expect(asked().length).toBeGreaterThan(before));
    expect(asked().slice(before).every((b) => b.secret === undefined)).toBe(true);
  });

  it('a server that cannot be reached can be edited or tried again', async () => {
    down = true;
    await open();
    await says('Cannot connect: connection refused');
    await press('Edit SSH access');
    await userEvent.click(within(await screen.findByRole('dialog', { name: 'SSH access to vps-2' })).getByRole('button', { name: 'Close' }));
    down = false;
    await press('Retry');
    await says('Not installed');
  });

  it('a stopped node is started, one without a network is added, one in another network is moved', async () => {
    node = { state: 'stopped', version: '0.2.29', update: null };
    await open();
    await says('0.2.29 · stopped');
    await press('Start');
    node = { state: 'running', version: '0.2.29', update: null, network: { kind: 'none' } };
    end({ state: 'done' });
    await userEvent.click((await screen.findAllByRole('button', { name: 'Close' }, { timeout: 3000 }).then(async (x) => {
      await screen.findByText('Done', undefined, { timeout: 3000 });
      return x;
    }))[0]);
    await says('0.2.29 · not in a network');
    await press('Add to this network');
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Add' }));
    node = { state: 'running', version: '0.2.29', update: null, network: { kind: 'other', relay_host: 'relay.example.com' } };
    end({ state: 'failed', why: 'no', undone: false });
    await screen.findByText('no', undefined, { timeout: 3000 });
    await userEvent.click(screen.getAllByRole('button', { name: 'Close' })[0]);
    await says('in another network, relay.example.com');
    await press('Move to this network');
    const plan = await screen.findByRole('dialog', { name: 'Move vps-2 to this network' });
    expect(plan).toHaveTextContent('take it out of the network it is in (relay.example.com)');
    await userEvent.click(within(plan).getByRole('button', { name: 'Move' }));
    expect(actions()).toEqual([{ kind: 'restart' }, { kind: 'add', name: 'vps-2', private: 'stores' }, { kind: 'move', name: 'vps-2', private: 'stores' }]);
  });

  it('its menu shows the log, checks for updates and removes it after a question', async () => {
    node = HERE;
    nodes = [me, vps];
    host = { ...host, device_id: 'vps' };
    await open('vps');
    await says('0.2.29 · in this network as Vps');
    await pick('Show log');
    const shown = await screen.findByRole('dialog', { name: 'Log of the node on vps-2' });
    await waitFor(() => expect(within(shown).getByLabelText('Log')).toHaveTextContent('last line'));
    await userEvent.click(within(shown).getByRole('button', { name: 'Close' }));
    await pick('Check for updates');
    await says('up to date');
    await pick('Remove node...');
    const ask = await screen.findByRole('alertdialog', { name: 'Remove the node from vps-2?' });
    expect(ask).toHaveTextContent('Vps leaves this network');
    expect(actions()).toEqual([]);
    await userEvent.click(within(ask).getByRole('button', { name: 'Remove' }));
    expect(actions()).toEqual([{ kind: 'uninstall' }]);
    node = NONE;
    nodes = [me];
    host = { ...host, device_id: null };
    end({ state: 'done' });
    await screen.findByText('Done', undefined, { timeout: 3000 });
    await waitFor(() => expect(useViewStore.getState().page?.device).toBe('ssh:me:h1'));
    await says('Not installed');
  });

  it('a device whose node is gone from the server says so, and a second one is not offered', async () => {
    nodes = [me, { ...vps, online: false }];
    host = { ...host, device_id: 'vps' };
    await open('vps');
    await says('Not installed, but still in this network');
    expect(within(await card()).queryByRole('button')).toBeNull();
  });

  it('a device that runs the desktop app is not taken for one without Octo', async () => {
    nodes = [me, vps];
    host = { ...host, device_id: 'vps' };
    await open('vps');
    await says('Runs, but not as a service that Octo installed');
    expect(within(await card()).queryByRole('button')).toBeNull();
  });

  it('Escape gives the focus back to the menu button, from the menu and from what it opened', async () => {
    node = HERE;
    await open();
    await press('Node actions');
    const button = screen.getByRole('button', { name: 'Node actions' });
    act(() => screen.getByRole('menuitem', { name: 'Show log' }).focus());
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('menu')).toBeNull();
    expect(button).toHaveFocus();
    await pick('Show log');
    await screen.findByRole('dialog', { name: 'Log of the node on vps-2' });
    await userEvent.keyboard('{Escape}');
    expect(button).toHaveFocus();
    await pick('Remove node...');
    await screen.findByRole('alertdialog');
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(button).toHaveFocus();
  });

  it('Open page shows its own page in a tab, signed in', async () => {
    node = HERE;
    needs = 'pw';
    host = { ...host, auth: { kind: 'password', saved: false } };
    await open();
    await press('Connect');
    await userEvent.type(await screen.findByLabelText('Password'), 'pw{Enter}');
    await press('Open page');
    const frame = await screen.findByTitle('Port 7878 of vps-2');
    expect(frame).toHaveAttribute('src', 'http://localhost:17878/#token=tok-1');
    expect(screen.queryByLabelText('Password')).toBeNull();
    // Neither the address on screen nor anything stored has the token.
    expect(screen.getByLabelText('Path')).toHaveValue('/');
    expect(JSON.stringify({ ...localStorage })).not.toContain('tok-1');
    expect(window.location.href).not.toContain('tok-1');
  });

  it('a page that was open without its token is signed in, and a new token replaces the old one', async () => {
    node = HERE;
    await open();
    await says('0.2.29');
    act(() => void usePortsStore.getState().open({ key: 'ssh:me:h1', from: me, host }, 7878));
    await waitFor(() => expect(usePortsStore.getState().ports[0].state.kind).toBe('open'));
    for (const token of ['tok-1', 'tok-2']) {
      page = { state: 'page', port: 7878, token };
      act(() => useViewStore.getState().openDevice('ssh:me:h1'));
      await press('Open page');
      await waitFor(() => expect(screen.getByTitle('Port 7878 of vps-2')).toHaveAttribute('src', `http://localhost:17878/#token=${token}`));
    }
    expect(usePortsStore.getState().ports).toHaveLength(1);
  });

  it('says why its page cannot be opened, and a stopped one has none', async () => {
    node = HERE;
    page = { state: 'refused', why: 'The node is not running' };
    await open();
    await press('Open page');
    expect(await within(await card()).findByRole('alert')).toHaveTextContent('The node is not running');
    node = { state: 'stopped', version: '0.2.29', update: null };
    await pick('Check for updates');
    await says('stopped');
    expect(within(await card()).queryByRole('button', { name: 'Open page' })).toBeNull();
  });

  const frame = () => screen.getByTitle('Port 7878 of vps-2');
  const back = () => act(() => useViewStore.getState().openDevice('ssh:me:h1'));

  it('the token does not go to the browser, where it would stay in the history', async () => {
    node = HERE;
    await open();
    await press('Open page');
    await screen.findByTitle('Port 7878 of vps-2');
    expect(screen.queryByRole('link', { name: 'Open in browser' })).toBeNull();
  });

  it('a reload does not hand the token to another program that has the port by now', async () => {
    node = HERE;
    await open();
    await press('Open page');
    await screen.findByTitle('Port 7878 of vps-2');
    page = { state: 'refused', why: 'The node is not running' };
    await userEvent.click(screen.getByRole('button', { name: 'Reload' }));
    await screen.findByText('The node is not running');
    expect(screen.queryByTitle('Port 7878 of vps-2')).toBeNull();
    page = { state: 'page', port: 7878, token: 'tok-1' };
    back();
    await press('Open page');
    await waitFor(() => expect(frame()).toHaveAttribute('src', 'http://localhost:17878/#token=tok-1'));
  });

  it('Open page signs in a tab that is still connecting', async () => {
    node = HERE;
    await open();
    await says('0.2.29');
    let answer = () => {};
    const held = new Promise<void>((r) => {
      answer = r;
    });
    const real = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (u: string, i?: RequestInit) => {
      if (u === '/api/windows/ports') await held;
      return real(u, i);
    });
    act(() => void usePortsStore.getState().open({ key: 'ssh:me:h1', from: me, host }, 7878));
    await press('Open page');
    await waitFor(() => expect(sent('/api/ssh/hosts/h1/node/page')).toHaveLength(1));
    answer();
    await waitFor(() => expect(frame()).toHaveAttribute('src', 'http://localhost:17878/#token=tok-1'));
  });

  it('a guest is offered nothing that changes the network', async () => {
    guest = true;
    node = HERE;
    nodes = [me, vps];
    host = { ...host, device_id: 'vps' };
    await open('vps');
    await says('0.2.29 · in this network as Vps');
    await press('Node actions');
    await waitFor(() => expect(screen.getAllByRole('menuitem').map((x) => x.textContent)).toEqual(['Restart', 'Show log', 'Check for updates']));
  });

  it('after a run nothing old is offered while the server is asked again', async () => {
    node = { ...HERE, version: '0.2.28', update: '0.2.29' } as ServerNode;
    await open();
    await press('Update to 0.2.29');
    let answer = () => {};
    const held = new Promise<void>((r) => {
      answer = r;
    });
    const real = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (u: string, i?: RequestInit) => {
      if (u === '/api/ssh/hosts/h1/node') await held;
      return real(u, i);
    });
    node = HERE;
    end({ state: 'done' });
    await screen.findByText('Done', undefined, { timeout: 3000 });
    await says('Checking the device...');
    expect(within(await card()).queryByRole('button', { name: /^Update/ })).toBeNull();
    answer();
    await says('0.2.29');
  });

  it('a run started in another window is shown instead of an error, also after one from here', async () => {
    node = HERE;
    await open();
    await pick('Restart');
    end({ state: 'done' });
    await screen.findByText('Done', undefined, { timeout: 3000 });
    await userEvent.click(within(screen.getByRole('dialog')).getAllByRole('button', { name: 'Close' })[1]);
    await says('0.2.29');
    run = { relay: false, steps: STEPS.update, at: 1, log: [], next: 0, cancellable: true, end: null };
    const real = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (u: string, i?: RequestInit) =>
      u === '/api/ssh/hosts/h1/node/run' && i?.method === 'POST' ? json({ error: 'Octo is already at work on this server' }, 409) : real(u, i));
    await pick('Restart');
    expect(await screen.findByRole('dialog', { name: 'Updating the node on vps-2' })).toBeVisible();
  });

  it('the output stays where the user reads it', async () => {
    await open();
    await press('Install');
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Install' }));
    log = ['one'];
    const box = await screen.findByLabelText('Output', undefined, { timeout: 3000 });
    Object.defineProperties(box, { scrollHeight: { value: 900, configurable: true }, clientHeight: { value: 160, configurable: true } });
    box.scrollTop = 100;
    fireEvent.scroll(box);
    log = ['one', 'two'];
    await waitFor(() => expect(box).toHaveTextContent('two'), { timeout: 3000 });
    expect(box.scrollTop).toBe(100);
    box.scrollTop = 740;
    fireEvent.scroll(box);
    log = ['one', 'two', 'three'];
    await waitFor(() => expect(box).toHaveTextContent('three'), { timeout: 3000 });
    expect(box.scrollTop).toBe(900);
  });

  it('the server cannot be taken off the list while something is done there', async () => {
    await open();
    await press('Install');
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Install' }));
    await screen.findByRole('dialog', { name: 'Installing on vps-2' });
    expect(screen.getByRole('button', { name: 'Remove...' })).toBeDisabled();
    end({ state: 'failed', why: 'no', undone: true }, 0);
    await waitFor(() => expect(screen.getByRole('button', { name: 'Remove...' })).toBeEnabled(), { timeout: 3000 });
  });

  it('a list of devices that is late still brings the page of the new one', async () => {
    await open();
    await press('Install');
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Install' }));
    host = { ...host, device_id: 'vps' };
    end({ state: 'done' });
    await screen.findByText('Done', undefined, { timeout: 3000 });
    await act(() => new Promise((r) => setTimeout(r, 200)));
    expect(useViewStore.getState().page?.device).toBe('ssh:me:h1');
    nodes = [me, vps];
    await waitFor(() => expect(useViewStore.getState().page?.device).toBe('vps'), { timeout: 3000 });
  });

  it('a server that cannot have one says why', async () => {
    node = { state: 'impossible', why: 'This user has no systemd services on the server' };
    await open();
    await says('Cannot be installed: This user has no systemd services on the server');
    expect(within(await card()).queryByRole('button')).toBeNull();
  });
});

describe('removing a device from the network', () => {
  const ask = async (there: ServerNode = HERE) => {
    nodes = [me, vps];
    host = { ...host, device_id: 'vps' };
    node = there;
    await open('vps');
    act(() => useViewStore.getState().openSettings(true));
    await userEvent.click(await screen.findByRole('button', { name: /^Network/ }));
    await userEvent.click(await screen.findByRole('button', { name: /^Vps.*Online/ }));
    await userEvent.click(await screen.findByRole('button', { name: 'Remove from network...' }));
    return screen.findByRole('alertdialog');
  };

  it('leaves the server alone unless asked', async () => {
    const q = await ask();
    expect(await within(q).findByRole('checkbox', { name: 'Also uninstall Octo from the server' })).not.toBeChecked();
    await userEvent.click(within(q).getByRole('button', { name: 'Remove' }));
    await waitFor(() => expect(removed).toEqual(['/api/nodes/vps']));
    expect(actions()).toEqual([]);
  });

  it('can take the node off the server too', async () => {
    const q = await ask();
    await userEvent.click(await within(q).findByRole('checkbox'));
    await userEvent.click(within(q).getByRole('button', { name: 'Remove' }));
    expect(await screen.findByRole('dialog', { name: 'Removing the node from vps-2' })).toBeVisible();
    expect(actions()).toEqual([{ kind: 'uninstall' }]);
    nodes = [me];
    host = { ...host, device_id: null };
    end({ state: 'done' });
    await waitFor(() => expect(useViewStore.getState().page?.device).toBe('ssh:me:h1'), { timeout: 3000 });
    expect(removed).toEqual([]);
    // It happened behind the settings, which stay open.
    expect(useViewStore.getState().settings).toBe(true);
  });

  it('goes even if the node on the server was another device', async () => {
    const q = await ask();
    await userEvent.click(await within(q).findByRole('checkbox'));
    await userEvent.click(within(q).getByRole('button', { name: 'Remove' }));
    await screen.findByRole('dialog', { name: 'Removing the node from vps-2' });
    host = { ...host, device_id: null };
    end({ state: 'done' });
    await waitFor(() => expect(removed).toEqual(['/api/nodes/vps']), { timeout: 3000 });
  });

  it('does not offer to uninstall what Octo did not install', async () => {
    const q = await ask(NONE);
    await act(() => new Promise((r) => setTimeout(r, 100)));
    expect(within(q).queryByRole('checkbox')).toBeNull();
  });
});
