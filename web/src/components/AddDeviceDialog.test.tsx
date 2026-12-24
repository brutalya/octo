import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, act, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { AddDeviceDialog } from './AddDeviceDialog';
import { SettingsModal } from './SettingsModal';
import { useNodesStore } from '../stores/nodes';
import { useViewStore } from '../stores/view';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const nodes = [
  { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null },
  { node_id: 'pc', name: 'Pc', is_self: false, online: true, trust: 'full', agents: true, private: 'full' },
];
const DEVICE_CODE = 'ws://r/relay#AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';
const soon = () => Math.floor(Date.now() / 1000) + 300;
let f: ReturnType<typeof vi.fn>;
let network: Record<string, unknown>;
let pairing: Record<string, unknown>;
let pending: unknown;
let expires: number;
let named: string | null;
/** Paths that fail once each with 500. */
let failing: string[];
const calls = (m: string, u: string) =>
  f.mock.calls.filter((c) => c[0] === u && ((c[1] as RequestInit | undefined)?.method ?? 'GET') === m);
const body = (c: unknown[]) => JSON.parse((c[1] as RequestInit).body as string) as unknown;
const dialog = () => screen.findByRole('dialog', { name: 'Add device' });
const open = () => act(() => useViewStore.getState().openAdd(true));

beforeEach(() => {
  useViewStore.setState({ page: null, settings: false, adding: false, relayCode: null });
  useNodesStore.setState({ nodes: nodes as never });
  network = { joined: true, name: 'Home net', relay_host: 'r', devices: 2, removed_by: null, guest: false };
  pairing = { stage: 'idle', invite: null, error: null };
  pending = null;
  expires = soon();
  named = 'Home';
  failing = [];
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (failing.includes(url)) {
      failing = failing.filter((x) => x !== url);
      return json({ error: 'the node did not answer' }, 500);
    }
    if (url === '/api/network') return json(network);
    if (url === '/api/settings' && init?.method === 'PATCH') named = (JSON.parse(init.body as string) as { node_name: string }).node_name;
    if (url === '/api/settings') return json({ ollama_url: '', openrouter_api_key: null, relay_url: 'ws://r/relay', node_name: named, network_name: null, suggested_name: 'devbox' });
    if (url === '/api/nodes') return json(nodes);
    if (url === '/api/pairing') return json(pairing);
    if (url === '/api/pairing/invite') return json({ code: 'ws://r/relay#TOK', expires_at: expires });
    if (url === '/api/pairing/pending') return pending ? json(pending) : json({}, 404);
    if (url === '/api/pairing/join' && init?.method === 'POST') return json({}, 202);
    if (url === '/api/relay') return json({ configured: true, active: true, online: true, error: null });
    if (url === '/api/recovery') return json({ key: null, recovery: null, listens: false });
    if (url.startsWith('/api/pairing/')) return new Response(null, { status: 204 });
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

describe('AddDeviceDialog', () => {
  it('is closed until asked for and asks for no code before that', async () => {
    render(<AddDeviceDialog />);
    await act(async () => {});
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(0);
  });

  it('pairs a device: code, numbers, confirm; it closes when the device is in', async () => {
    render(<AddDeviceDialog />);
    console.log('[Step 1/3] the code is there at once');
    open();
    const d = await dialog();
    expect(await within(d).findByText('ws://r/relay#TOK')).toBeInTheDocument();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(1);
    console.log('[Step 2/3] the other device came: compare the numbers and confirm');
    pending = { sas: '123456', peer_name: 'Phone' };
    expect(await within(d).findByText('123456', {}, { timeout: 4000 })).toBeInTheDocument();
    await userEvent.click(within(d).getByRole('checkbox', { name: 'Trust private' }));
    pending = null;
    pairing = { stage: 'finishing', invite: null, error: null };
    await userEvent.click(within(d).getByRole('button', { name: 'Confirm' }));
    expect(body(calls('POST', '/api/pairing/confirm')[0])).toEqual({ trust_private: true, allow_agents: false });
    console.log('[Step 3/3] done: the dialog goes');
    pairing = { stage: 'idle', invite: null, error: null };
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull(), { timeout: 4000 });
  });

  it('a failed pairing stays with its reason and offers a new code', async () => {
    render(<AddDeviceDialog />);
    open();
    await screen.findByText('ws://r/relay#TOK');
    pairing = { stage: 'idle', invite: null, error: 'Rejected on the other device' };
    expect(await screen.findByText('Rejected on the other device', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByText('ws://r/relay#TOK')).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'New code' }));
    expect(await screen.findByText('ws://r/relay#TOK')).toBeInTheDocument();
    expect(screen.queryByText('Rejected on the other device')).toBeNull();
  });

  it('an expired code gives way to New code', async () => {
    expires = Math.floor(Date.now() / 1000) + 1;
    render(<AddDeviceDialog />);
    open();
    expect(await screen.findByRole('button', { name: 'New code' }, { timeout: 4000 })).toBeInTheDocument();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(1);
  });

  it('closing keeps the code valid; opened again it shows the same one', async () => {
    render(<AddDeviceDialog />);
    open();
    await screen.findByText('ws://r/relay#TOK');
    await userEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.queryByRole('dialog')).toBeNull();
    expect(calls('POST', '/api/pairing/cancel')).toHaveLength(0);
    pairing = { stage: 'inviting', invite: { code: 'ws://r/relay#OLD', expires_at: soon() }, error: null };
    open();
    expect(await screen.findByText('ws://r/relay#OLD')).toBeInTheDocument();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(1);
  });

  it('Cancel ends the invite and closes', async () => {
    render(<AddDeviceDialog />);
    open();
    await screen.findByText('ws://r/relay#TOK');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(calls('POST', '/api/pairing/cancel')).toHaveLength(1);
    await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  });

  it('a guest is told why it cannot add devices', async () => {
    network = { ...network, guest: true };
    render(<AddDeviceDialog />);
    open();
    expect(await screen.findByText('Only a device with full access to Private can add devices')).toBeInTheDocument();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(0);
  });

  it('outside a network it takes the code of another device', async () => {
    network = { joined: false, name: null, relay_host: null, devices: 1, removed_by: null, guest: false };
    render(<AddDeviceDialog />);
    open();
    await userEvent.type(await screen.findByLabelText('Code from the other device'), DEVICE_CODE);
    await userEvent.click(screen.getByRole('button', { name: 'Join' }));
    expect(body(calls('POST', '/api/pairing/join')[0])).toMatchObject({ code: DEVICE_CODE, name: 'Home' });
    expect(await screen.findByText('Connecting to the other device')).toBeInTheDocument();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(0);
  });

  it('outside a network it leads to Settings to create one', async () => {
    network = { joined: false, name: null, relay_host: null, devices: 1, removed_by: null, guest: false };
    render(<AddDeviceDialog />);
    open();
    await userEvent.click(await screen.findByRole('button', { name: 'Create a network' }));
    expect(useViewStore.getState()).toMatchObject({ adding: false, settings: true });
  });
});

describe('AddDeviceDialog: when something goes wrong', () => {
  it('opened while the code is still being made, it waits for that code', async () => {
    pairing = { stage: 'inviting', invite: null, error: null };
    render(<AddDeviceDialog />);
    open();
    expect(await screen.findByText('Getting a code')).toBeInTheDocument();
    await act(async () => {});
    expect(screen.queryByText('Connecting to the other device')).toBeNull();
    pairing = { stage: 'inviting', invite: { code: 'ws://r/relay#OLD', expires_at: soon() }, error: null };
    expect(await screen.findByText('ws://r/relay#OLD', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(0);
  });

  it('what was allowed for a device that failed is not allowed for the next one', async () => {
    render(<AddDeviceDialog />);
    open();
    pending = { sas: '111111', peer_name: 'Phone' };
    await screen.findByText('111111', {}, { timeout: 4000 });
    await userEvent.click(screen.getByRole('checkbox', { name: 'Trust private' }));
    await userEvent.click(screen.getByRole('checkbox', { name: 'Allow agents' }));
    pending = null;
    pairing = { stage: 'idle', invite: null, error: 'Rejected on the other device' };
    await userEvent.click(await screen.findByRole('button', { name: 'New code' }, { timeout: 4000 }));
    pending = { sas: '222222', peer_name: 'Tablet' };
    await screen.findByText('222222', {}, { timeout: 4000 });
    expect(screen.getByRole('checkbox', { name: 'Trust private' })).not.toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'Allow agents' })).not.toBeChecked();
  });

  it('a Cancel that fails keeps the code on screen and says so', async () => {
    failing = ['/api/pairing/cancel'];
    render(<AddDeviceDialog />);
    open();
    await screen.findByText('ws://r/relay#TOK');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('the node did not answer');
    expect(screen.getByText('ws://r/relay#TOK')).toBeInTheDocument();
  });

  it('a Confirm that fails keeps the numbers, to answer again', async () => {
    failing = ['/api/pairing/confirm'];
    pending = { sas: '123456', peer_name: 'Phone' };
    render(<AddDeviceDialog />);
    open();
    await screen.findByText('123456', {}, { timeout: 4000 });
    await userEvent.click(screen.getByRole('checkbox', { name: 'Trust private' }));
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('the node did not answer');
    expect(screen.getByText('123456')).toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Trust private' })).toBeChecked();
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    expect(await screen.findByText('Waiting for the other device')).toBeInTheDocument();
  });

  it('a device without a chosen name is named first', async () => {
    named = null;
    render(<AddDeviceDialog />);
    open();
    expect(await screen.findByLabelText('Node name')).toHaveValue('devbox');
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(0);
    await userEvent.click(screen.getByRole('button', { name: 'Save name' }));
    expect(await screen.findByText('ws://r/relay#TOK')).toBeInTheDocument();
  });

  it('a relay code goes on to Create a network in Settings', async () => {
    network = { joined: false, name: null, relay_host: null, devices: 1, removed_by: null, guest: false };
    const { unmount } = render(<AddDeviceDialog />);
    open();
    await userEvent.type(await screen.findByLabelText('Code from the other device'), 'relay.example.com?key=abc');
    await userEvent.click(screen.getByRole('button', { name: 'Create a network with it' }));
    expect(useViewStore.getState()).toMatchObject({ adding: false, settings: true });
    unmount();
    render(<SettingsModal onClose={() => {}} />);
    expect(await screen.findByLabelText('Relay code')).toHaveValue('relay.example.com?key=abc');
    expect(useViewStore.getState().relayCode).toBeNull();
  });
});

describe('Add device in Settings', () => {
  it('opens the same dialog; Escape closes it and not Settings', async () => {
    const onClose = vi.fn();
    render(<SettingsModal onClose={onClose} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Add device' }));
    const d = await dialog();
    expect(await within(d).findByText('ws://r/relay#TOK')).toBeInTheDocument();
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('dialog', { name: 'Add device' })).toBeNull();
    expect(onClose).not.toHaveBeenCalled();
  });

  it('closed while the code is out, the pairing goes on in Settings', async () => {
    render(<SettingsModal onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Add device' }));
    await screen.findByText('ws://r/relay#TOK');
    await userEvent.click(within(await dialog()).getByRole('button', { name: 'Close' }));
    pending = { sas: '123456', peer_name: 'Phone' };
    expect(screen.getByText('ws://r/relay#TOK')).toBeInTheDocument();
    expect(await screen.findByText('123456', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByRole('dialog', { name: 'Add device' })).toBeNull();
  });
});
