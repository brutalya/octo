import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from '../App';
import { useDevicesStore } from '../stores/devices';
import { useNodeRunsStore } from '../stores/nodeRuns';
import { useNodesStore } from '../stores/nodes';
import { useSshStore } from '../stores/ssh';
import { useViewStore } from '../stores/view';
import type { NodeInfo, NodeRun, RunEnd, ServerRelay, SshHost } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const me: NodeInfo = { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null };
const host: SshHost = { id: 'h1', name: 'vps-2', user: 'me', host: '192.0.2.40', port: 22, host_key: `SHA256:${'A'.repeat(43)}`, device_id: null, auth: { kind: 'password', saved: true } };
const npm = { name: 'Nginx Proxy Manager', network: 'npm_default' };
const none = (o: Partial<Extract<ServerRelay, { state: 'none' }>> = {}): ServerRelay =>
  ({ state: 'none', version: '0.2.31', docker: true, https: true, proxy: null, service: false, ...o });
const ours = (o: Partial<Extract<ServerRelay, { state: 'ours' }>> = {}): ServerRelay =>
  ({ state: 'ours', version: '0.2.31', update: null, domain: 'relay.example.com', running: true, used: false, proxy: null, network: null, docker: true, https: false, ...o });
const CODE = 'wss://relay.example.com/relay?key=k3y';

let relay: ServerRelay;
let answers: boolean;
let joined: boolean;
let needs: string | null;
let run: NodeRun | null;
let f: ReturnType<typeof vi.fn>;

function api(url: string, method: string, body: Record<string, unknown>): Response {
  if (url === '/api/nodes') return json([me, { ...me, node_id: 'pc', name: 'PC', is_self: false }]);
  if (url === '/api/ssh/hosts') return json([host]);
  if (url === '/api/network') return json({ joined, name: joined ? 'n' : null, relay_host: null, devices: 1, removed_by: null, guest: false });
  const at = '/api/ssh/hosts/h1';
  const no = needs !== null && body.secret !== needs ? { state: 'failed', check: { state: 'needs_password' } } : null;
  if (url === `${at}/node`) return json(no ?? { state: 'ok', system: 'Ubuntu', node: { state: 'none', version: '0.2.31', linger: false } });
  if (url === `${at}/relay`) return json(no ?? { state: 'ok', relay });
  if (url === `${at}/relay/check`) return json(no ?? { state: 'checked', answers, error: answers ? null : 'no answer' });
  if (url === `${at}/relay/code`) return json(no ?? { state: 'code', code: CODE });
  if (url === `${at}/relay/log`) return json(no ?? { state: 'log', lines: ['relay line'] });
  if (url === `${at}/node/run` && method === 'POST') {
    const kind = (body.action as { kind: string }).kind;
    run = { relay: kind.replace('relay_', '') as NodeRun['relay'], steps: kind === 'relay_install' || kind === 'relay_update' ? ['check', 'download', 'service'] : ['service'], at: 0, log: [], next: 0, cancellable: true, end: null };
    return json({ state: 'started', run });
  }
  if (url.startsWith(`${at}/node/run?from=`)) return run ? json(run) : json({ error: 'not found' }, 404);
  if (url === `${at}/ports`) return json({ state: 'ok', ports: [] });
  if (url === '/api/settings') return json({ ollama_url: '', openrouter_api_key: null, relay_url: null, node_name: 'Home', network_name: null, suggested_name: 'devbox' });
  if (url === '/api/settings/files') return json({ can_pick_key: false });
  if (url === '/api/pairing') return json({ stage: 'idle', invite: null, error: null });
  if (url === '/api/ssh/keys' || /\/(threads|providers|windows\/pins|files|terminals)$/.test(url)) return json([]);
  return json({}, 404);
}

const asked = (url: string) => f.mock.calls.filter((c) => c[0] === url).length;
const actions = () => f.mock.calls.filter((c) => c[0] === '/api/ssh/hosts/h1/node/run' && (c[1] as RequestInit | undefined)?.method === 'POST')
  .map((c) => (JSON.parse((c[1] as RequestInit).body as string) as { action: unknown }).action);
const card = () => screen.findByRole('region', { name: 'Relay' });
const says = async (text: string | RegExp) => waitFor(async () => expect(within(await card()).getByRole('status')).toHaveTextContent(text));
const press = async (name: string) => userEvent.click(await within(await card()).findByRole('button', { name }));
const pick = async (name: string) => {
  await press('Relay actions');
  await userEvent.click(await screen.findByRole('menuitem', { name }));
};
const end = (e: RunEnd) => {
  if (!run) throw new Error('nothing was started');
  run = { ...run, at: run.steps.length - 1, cancellable: false, end: e };
};

async function open() {
  render(<App />);
  await waitFor(() => expect(useSshStore.getState().hosts.me).toHaveLength(1));
  act(() => useViewStore.getState().openDevice('ssh:me:h1'));
}

const stores = [useDevicesStore, useNodeRunsStore, useNodesStore, useSshStore, useViewStore].map((s) => [s, s.getState()] as const);

beforeEach(() => {
  localStorage.clear();
  relay = none();
  answers = false;
  joined = false;
  needs = null;
  run = null;
  f = vi.fn((url: string, init?: RequestInit) =>
    Promise.resolve(api(url, init?.method ?? 'GET', JSON.parse((init?.body as string | undefined) ?? '{}') as Record<string, unknown>)));
  vi.stubGlobal('fetch', f);
});

afterEach(() => {
  stores.forEach(([s, was]) => (s as { setState: (v: unknown, r: true) => void }).setState(was, true));
  vi.unstubAllGlobals();
});

describe('installing a relay', () => {
  it('joins the network of the proxy that is there, says what to set in it, and gives the code when it answers', async () => {
    relay = none({ https: false, proxy: npm });
    await open();
    await says('Not installed');
    await press('Install');
    const plan = await screen.findByRole('dialog', { name: 'Install a relay on vps-2' });
    expect(plan).toHaveTextContent('npm_default');
    expect(within(plan).queryByRole('radio', { name: 'Set up by Octo' })).toBeNull();
    const go = within(plan).getByRole('button', { name: 'Install' });
    expect(go).toBeDisabled();
    await userEvent.type(within(plan).getByLabelText('Address'), 'relay.example.com');
    await userEvent.click(go);
    expect(actions()).toEqual([{ kind: 'relay_install', domain: 'relay.example.com', docker: true, https: false, linger: false }]);

    const dialog = await screen.findByRole('dialog', { name: 'Installing a relay on vps-2' });
    relay = ours({ proxy: npm, network: 'npm_default' });
    end({ state: 'done' });
    await within(dialog).findByText('Nothing answers at relay.example.com yet', undefined, { timeout: 4000 });
    expect(dialog).toHaveTextContent('http://octo-relay:7443');
    expect(within(dialog).queryByText(/key=/)).toBeNull();
    answers = true;
    await userEvent.click(within(dialog).getByRole('button', { name: 'Check again' }));
    await within(dialog).findByText('relay.example.com answers');
    expect(dialog).not.toHaveTextContent('k3y');
    await userEvent.click(await within(dialog).findByRole('button', { name: 'Create a network' }));
    expect(await screen.findByLabelText('Relay code')).toHaveValue(CODE);
  });

  it('sets up HTTPS itself where nothing does, and warns what that needs', async () => {
    await open();
    await press('Install');
    const plan = await screen.findByRole('dialog', { name: 'Install a relay on vps-2' });
    expect(within(plan).getByRole('radio', { name: 'Set up by Octo' })).toBeChecked();
    expect(plan).toHaveTextContent('ports 80 and 443 must be open');
    await userEvent.click(within(plan).getByRole('radio', { name: 'Service' }));
    expect(plan).toHaveTextContent('127.0.0.1:7443');
    expect(within(plan).queryByRole('radio', { name: 'Set up by Octo' })).toBeNull();
    await userEvent.click(within(plan).getByRole('radio', { name: 'Docker' }));
    await userEvent.type(within(plan).getByLabelText('Address'), 'relay.example.com');
    await userEvent.click(within(plan).getByRole('button', { name: 'Install' }));
    expect(actions()).toEqual([{ kind: 'relay_install', domain: 'relay.example.com', docker: true, https: true, linger: false }]);
  });

  it('without Docker there is nothing to choose, and services after a reboot are named', async () => {
    relay = none({ docker: false, https: false, service: true });
    await open();
    await press('Install');
    const plan = await screen.findByRole('dialog', { name: 'Install a relay on vps-2' });
    expect(within(plan).queryAllByRole('radio')).toHaveLength(0);
    expect(plan).toHaveTextContent('loginctl enable-linger');
    await userEvent.type(within(plan).getByLabelText('Address'), 'relay.example.com{Enter}');
    expect(actions()).toEqual([{ kind: 'relay_install', domain: 'relay.example.com', docker: false, https: false, linger: true }]);
  });
});

describe('a relay that is there', () => {
  it('is updated with one press and removed after a warning', async () => {
    relay = ours({ version: '0.2.30', update: '0.2.31', used: true });
    answers = true;
    await open();
    await says('0.2.30 · relay.example.com · used by this network');
    await press('Update to 0.2.31');
    expect(actions()).toEqual([{ kind: 'relay_update' }]);
    await screen.findByRole('dialog', { name: 'Updating the relay on vps-2' });
    relay = ours({ used: true });
    end({ state: 'done' });
    await waitFor(() => expect(screen.getByRole('dialog')).toHaveTextContent('Done'), { timeout: 4000 });
    await userEvent.keyboard('{Escape}');
    await says('0.2.31 · relay.example.com · used by this network');
    await pick('Remove relay...');
    const ask = await screen.findByRole('alertdialog', { name: 'Remove the relay from vps-2?' });
    expect(ask).toHaveTextContent('Your 2 devices lose their connection');
    await userEvent.click(within(ask).getByRole('button', { name: 'Remove' }));
    expect(actions().at(-1)).toEqual({ kind: 'relay_remove' });
  });

  it('says when its address does not answer, and how to connect it', async () => {
    relay = ours({ docker: false });
    await open();
    await says('0.2.31 · relay.example.com does not answer');
    await press('How to connect it');
    const d = await screen.findByRole('dialog', { name: 'Connect the relay on vps-2' });
    expect(d).toHaveTextContent('http://127.0.0.1:7443');
  });

  it('does not send a proxy in Docker to an address it cannot reach', async () => {
    relay = ours({ proxy: npm });
    await open();
    await press('How to connect it');
    const d = await screen.findByRole('dialog', { name: 'Connect the relay on vps-2' });
    await waitFor(() => expect(d).toHaveTextContent('Nginx Proxy Manager runs in Docker and cannot reach the relay'));
    expect(d).not.toHaveTextContent('Forward to');
  });

  it('after a reload in the middle it is still an installation, with its last page', async () => {
    run = { relay: 'install', steps: ['check', 'download', 'service'], at: 1, log: [], next: 0, cancellable: true, end: null };
    await open();
    await press('Show');
    const d = await screen.findByRole('dialog', { name: 'Installing a relay on vps-2' });
    relay = ours();
    end({ state: 'done' });
    await within(d).findByText('Nothing answers at relay.example.com yet', undefined, { timeout: 4000 });
  });

  it('knows that the address answers once the window of the installation is closed', async () => {
    await open();
    await press('Install');
    await userEvent.type(await screen.findByLabelText('Address'), 'relay.example.com{Enter}');
    relay = ours();
    end({ state: 'done' });
    await screen.findByText('Nothing answers at relay.example.com yet', undefined, { timeout: 4000 });
    answers = true;
    await userEvent.click(screen.getByRole('button', { name: 'Check again' }));
    await screen.findByText('relay.example.com answers');
    await userEvent.keyboard('{Escape}');
    await says('0.2.31 · relay.example.com · not used by this network');
  });

  it('copies the code without showing the key, and shows the log', async () => {
    relay = ours();
    answers = true;
    const user = userEvent.setup();
    const write = vi.spyOn(navigator.clipboard, 'writeText');
    await open();
    await says('not used by this network');
    expect(asked('/api/ssh/hosts/h1/relay/code')).toBe(0);
    await user.click(await within(await card()).findByRole('button', { name: 'Relay actions' }));
    await user.click(await screen.findByRole('menuitem', { name: 'Copy relay code' }));
    await waitFor(() => expect(write).toHaveBeenCalledWith(CODE));
    expect(document.body).not.toHaveTextContent('k3y');
    await pick('Show log');
    await screen.findByText('relay line');
  });

  it('is started when it is stopped', async () => {
    relay = ours({ running: false });
    await open();
    await says('0.2.31 · stopped');
    await press('Start');
    expect(actions()).toEqual([{ kind: 'relay_restart' }]);
  });

  it('set up by hand is only shown', async () => {
    relay = { state: 'by_hand', version: '0.2.28', update: '0.2.31' };
    await open();
    await says('0.2.28 · set up by hand · 0.2.31 is out');
    expect(within(await card()).queryAllByRole('button')).toHaveLength(0);
  });
});

it('a server that asks for a password is signed in to from the card', async () => {
  needs = 'pw';
  relay = none();
  await open();
  await says('Sign in to see the relay');
  await press('Connect');
  const d = await screen.findByRole('dialog');
  await userEvent.type(within(d).getByLabelText(/password/i), 'pw{Enter}');
  await says('Not installed');
});
