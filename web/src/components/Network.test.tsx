import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, act, waitFor, fireEvent } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Network } from './Network';
import { useNodesStore } from '../stores/nodes';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const nodes = [
  { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null },
  { node_id: 'vps', name: 'Vps', is_self: false, online: true, trust: 'public', agents: false, private: 'none' },
  { node_id: 'pc', name: 'Pc', is_self: false, online: true, trust: 'full', agents: true, private: 'full' },
  { node_id: 'box', name: 'Box', is_self: false, online: true, trust: 'public', agents: false, private: 'stores' },
];
const MIN = 60_000;
let vault: Response | null;
let f: ReturnType<typeof vi.fn>;
let pending: Response | null;
let relayStatus: unknown;
let relayCheck: unknown;
let pairing: unknown;
let network: unknown;
let unnamed = false;
let via = 'box';
let viaVault: unknown;
let vaultFails: number[];
const joined = { joined: true, name: 'Home net', relay_host: 'r', devices: 3 };
const alone = { joined: false, name: null, relay_host: null, devices: 1, removed_by: null };
const settings = { ollama_url: '', openrouter_api_key: null, history_char_budget: 1, relay_url: 'ws://r/relay', node_name: 'Home' as string | null, network_name: null, suggested_name: 'devbox' };
const openRelay = async () => {
  await userEvent.click(await screen.findByRole('button', { name: 'Network menu' }));
  await userEvent.click(screen.getByRole('menuitem', { name: 'Relay' }));
};
const calls = (m: string, u: string) =>
  f.mock.calls.filter((c) => c[0] === u && ((c[1] as RequestInit | undefined)?.method ?? 'GET') === m);

beforeEach(() => {
  pending = null;
  unnamed = false;
  relayStatus = { configured: true, active: true, online: true, error: null };
  relayCheck = { ok: true, error: null };
  pairing = { stage: 'idle', invite: null };
  network = joined;
  vault = null;
  via = 'box';
  viaVault = { owners: [] };
  vaultFails = [];
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/api/network') return json(network);
    if (url === '/api/network/create') return json((network = joined));
    if (url === '/api/network/leave') { network = alone; return new Response(null, { status: 204 }); }
    if (url === '/api/recovery/join') { network = joined; return json({ via }); }
    if (url === '/api/vault/vps') { const st = vaultFails.shift(); return st ? json({ error: 'no' }, st) : json(viaVault); }
    if (url === '/api/network/dismiss') return new Response(null, { status: 204 });
    if (url === '/api/settings' && init?.method === 'PATCH') return json({ ...settings, ...JSON.parse(init.body as string) });
    if (url === '/api/settings') return json(unnamed ? { ...settings, node_name: null } : settings);
    if (url === '/api/pairing') return json(pairing);
    if (url === '/api/nodes') return json(nodes);
    if (url === '/api/pairing/invite') return json({ code: 'ws://r/relay#TOK', expires_at: Math.floor(Date.now() / 1000) + 300 });
    if (url === '/api/pairing/pending') return pending ?? json({}, 404);
    if (url === '/api/pairing/join' && init?.method === 'POST') return json({}, 202);
    if (url === '/api/relay') return json(relayStatus);
    if (url === '/api/recovery') return json({ key: null, recovery: null, listens: false });
    if (url === '/api/vault/box') return vault ?? json({ owners: [] });
    if (url === '/api/vault/restore') return json(null);
    if (url === '/api/relay/check') return json(relayCheck);
    if (url.startsWith('/api/pairing/') || url.startsWith('/api/nodes/')) return json({}, 204);
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('Network: in a network', () => {
  it('shows the network, this device and the members; no joining here', async () => {
    render(<Network />);
    expect(await screen.findByRole('heading', { name: 'Home net' })).toBeInTheDocument();
    expect(screen.getByText('r · 3 devices')).toBeInTheDocument();
    expect(await screen.findByLabelText('Node name')).toHaveValue('Home');
    expect(await screen.findByText('Vps')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Add device' })).toHaveTextContent('Add device');
    expect(screen.queryByLabelText('Code from the other device')).toBeNull();
    expect(screen.queryByLabelText('Relay address')).toBeNull();
  });

  it('escape closes the menu without closing Settings', async () => {
    const onDocKey = vi.fn();
    document.addEventListener('keydown', onDocKey);
    try {
      render(<Network />);
      await userEvent.click(await screen.findByRole('button', { name: 'Network menu' }));
      expect(screen.getByRole('menu')).toBeInTheDocument();
      await userEvent.keyboard('{Escape}');
      expect(screen.queryByRole('menu')).toBeNull();
      expect(onDocKey).not.toHaveBeenCalledWith(expect.objectContaining({ key: 'Escape' }));
    } finally {
      document.removeEventListener('keydown', onDocKey);
    }
  });

  it('the menu renames the network', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Network menu' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Rename network' }));
    const field = screen.getByLabelText('Network name');
    expect(field).toHaveValue('Home net');
    await userEvent.clear(field);
    await userEvent.type(field, 'Work{Enter}');
    const bodies = calls('PATCH', '/api/settings').map((c) => JSON.parse((c[1] as RequestInit).body as string));
    expect(bodies).toContainEqual({ network_name: 'Work' });
  });

  it('leave asks first, then shows the choice again', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Network menu' }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Leave network' }));
    expect(calls('POST', '/api/network/leave')).toHaveLength(0);
    await userEvent.click(screen.getByRole('button', { name: 'Leave' }));
    expect(calls('POST', '/api/network/leave')).toHaveLength(1);
    expect(await screen.findByRole('button', { name: 'Join a network' })).toBeInTheDocument();
  });

  it('renames with Enter or Save name; the button appears only when the name changed', async () => {
    render(<Network />);
    const name = await screen.findByLabelText('Node name');
    expect(screen.queryByRole('button', { name: 'Save name' })).toBeNull();
    await userEvent.clear(name);
    await userEvent.type(name, 'Box{Enter}');
    expect(JSON.parse((calls('PATCH', '/api/settings')[0][1] as RequestInit).body as string)).toEqual({ node_name: 'Box' });
  });

  it('refuses an empty name inline instead of resetting it', async () => {
    render(<Network />);
    const name = await screen.findByLabelText('Node name');
    await userEvent.clear(name);
    await userEvent.type(name, '{Enter}');
    expect(screen.getByRole('alert')).toHaveTextContent('Enter a name');
    expect(calls('PATCH', '/api/settings')).toHaveLength(0);
  });

  it('Add device is disabled while the device has no chosen name', async () => {
    unnamed = true;
    render(<Network />);
    await screen.findByLabelText('Node name');
    expect(screen.getByRole('button', { name: 'Add device' })).toBeDisabled();
  });

  it('a guest device cannot add devices and says why', async () => {
    network = { ...joined, removed_by: null, guest: true };
    render(<Network />);
    await screen.findByLabelText('Node name');
    expect(screen.getByRole('button', { name: 'Add device' })).toBeDisabled();
    expect(screen.getByText('Only a device with full access to Private can add devices')).toBeInTheDocument();
    expect(screen.queryByText('Recovery phrase')).not.toBeInTheDocument();
  });

  it('a member device shows the recovery phrase card', async () => {
    render(<Network />);
    expect(await screen.findByText('Recovery phrase')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Create...' })).toBeInTheDocument();
  });

  it('add device shows code with countdown, then SAS and confirm', async () => {
    render(<Network />);
    await screen.findByLabelText('Node name');
    vi.useFakeTimers({ shouldAdvanceTime: true });
    await act(async () => {
      screen.getByRole('button', { name: 'Add device' }).click();
    });
    expect(await screen.findByText('ws://r/relay#TOK')).toBeInTheDocument();
    expect(screen.getByText('5:00')).toBeInTheDocument();
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(screen.getByText(/^4:5\d$/)).toBeInTheDocument();
    expect(calls('GET', '/api/pairing/pending').length).toBeGreaterThan(0);
    pending = json({ sas: '123456', peer_name: 'Phone' });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(2000);
    });
    expect(screen.getByText('123456')).toBeInTheDocument();
    await act(async () => {
      screen.getByRole('button', { name: 'Confirm' }).click();
    });
    expect(calls('POST', '/api/pairing/confirm')).toHaveLength(1);
  });

  it('reject posts reject and clears the SAS', async () => {
    pending = json({ sas: '654321', peer_name: 'Phone' });
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    expect(await screen.findByText('654321', {}, { timeout: 4000 })).toBeInTheDocument();
    pending = null;
    await userEvent.click(screen.getByRole('button', { name: 'Reject' }));
    expect(calls('POST', '/api/pairing/reject')).toHaveLength(1);
    await waitFor(() => expect(screen.queryByText('654321')).toBeNull());
  });


  it('confirm carries the trust private toggle (default off)', async () => {
    pending = json({ sas: '123456', peer_name: 'Phone' });
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    await screen.findByText('123456', {}, { timeout: 4000 });
    const toggle = screen.getByRole('checkbox', { name: 'Trust private' });
    expect(toggle).not.toBeChecked();
    await userEvent.click(toggle);
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    const c = calls('POST', '/api/pairing/confirm')[0];
    expect(JSON.parse((c[1] as RequestInit).body as string)).toEqual({ trust_private: true, allow_agents: false });
  });

  it('confirm without toggling sends trust_private false', async () => {
    pending = json({ sas: '123456', peer_name: 'Phone' });
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    await screen.findByText('123456', {}, { timeout: 4000 });
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    const c = calls('POST', '/api/pairing/confirm')[0];
    expect(JSON.parse((c[1] as RequestInit).body as string)).toEqual({ trust_private: false, allow_agents: false });
  });


  it('members are one row each; icons show the permissions; a tap opens them', async () => {
    render(<Network />);
    const vps = await screen.findByRole('button', { name: /^Vps/ });
    const pc = screen.getByRole('button', { name: /^Pc/ });
    expect(vps).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getAllByRole('img', { name: 'Private access' })).toHaveLength(1);
    expect(screen.getAllByRole('img', { name: 'Keeps encrypted copies' })).toHaveLength(1);
    expect(screen.getAllByRole('img', { name: 'No Private access' })).toHaveLength(1);
    expect(screen.getAllByRole('img', { name: 'Can run agents here' })).toHaveLength(1);
    expect(screen.getAllByRole('img', { name: 'Cannot run agents here' })).toHaveLength(2);
    expect(screen.queryByRole('radiogroup', { name: 'Private for Vps' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Remove from network...' })).not.toBeInTheDocument();
    await userEvent.click(vps);
    expect(vps).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByRole('radio', { name: 'No access' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'Run agents for Vps' })).not.toBeChecked();
    expect(screen.getByText('Run agents on Home')).toBeInTheDocument();
    // One open row at a time.
    await userEvent.click(pc);
    expect(vps).toHaveAttribute('aria-expanded', 'false');
    expect(screen.getByRole('radio', { name: 'Full access' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'Run agents for Pc' })).toBeChecked();
  });

  it('full access asks first; Cancel has focus and changes nothing', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
    await userEvent.click(screen.getByRole('radio', { name: 'Full access' }));
    expect(calls('PATCH', '/api/nodes/vps/private')).toHaveLength(0);
    const ask = screen.getByRole('alertdialog', { name: 'Give Vps access to Private?' });
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    // Enter on the focused button cancels.
    await userEvent.keyboard('{Enter}');
    expect(ask).not.toBeInTheDocument();
    expect(calls('PATCH', '/api/nodes/vps/private')).toHaveLength(0);
    expect(screen.getByRole('radio', { name: 'No access' })).toBeChecked();
    await userEvent.click(screen.getByRole('radio', { name: 'Full access' }));
    await userEvent.click(screen.getByRole('button', { name: 'Give access' }));
    const up = calls('PATCH', '/api/nodes/vps/private')[0];
    expect(JSON.parse((up[1] as RequestInit).body as string)).toEqual({ private: 'full' });
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('escape cancels a confirm without closing Settings', async () => {
    const onDocKey = vi.fn();
    document.addEventListener('keydown', onDocKey);
    try {
      render(<Network />);
      await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
      await userEvent.click(screen.getByRole('radio', { name: 'Full access' }));
      expect(screen.getByRole('alertdialog')).toBeInTheDocument();
      await userEvent.keyboard('{Escape}');
      expect(screen.queryByRole('alertdialog')).toBeNull();
      expect(calls('PATCH', '/api/nodes/vps/private')).toHaveLength(0);
      expect(onDocKey).not.toHaveBeenCalledWith(expect.objectContaining({ key: 'Escape' }));
    } finally {
      document.removeEventListener('keydown', onDocKey);
    }
  });

  it('a row says online in words, not only by colour', async () => {
    render(<Network />);
    expect(await screen.findByRole('button', { name: /^Vps Online/ })).toBeInTheDocument();
  });

  it('closing a confirm gives the focus back to the control that opened it', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
    await userEvent.click(screen.getByRole('radio', { name: 'Full access' }));
    await userEvent.keyboard('{Enter}');
    expect(screen.getByRole('radio', { name: 'Full access' })).toHaveFocus();
    await userEvent.click(screen.getByRole('button', { name: 'Remove from network...' }));
    await userEvent.keyboard('{Escape}');
    expect(screen.getByRole('button', { name: 'Remove from network...' })).toHaveFocus();
  });

  it('escape still cancels after a click on the confirm text', async () => {
    const onDocKey = vi.fn();
    document.addEventListener('keydown', onDocKey);
    try {
      render(<Network />);
      await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
      await userEvent.click(screen.getByRole('button', { name: 'Remove from network...' }));
      await userEvent.click(screen.getByText(/It disappears on every device/));
      await userEvent.keyboard('{Escape}');
      expect(screen.queryByRole('alertdialog')).toBeNull();
      expect(onDocKey).not.toHaveBeenCalledWith(expect.objectContaining({ key: 'Escape' }));
    } finally {
      document.removeEventListener('keydown', onDocKey);
    }
  });

  it('a lower level is one tap', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Pc/ }));
    await userEvent.click(screen.getByRole('radio', { name: 'No access' }));
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    const down = calls('PATCH', '/api/nodes/pc/private')[0];
    expect(JSON.parse((down[1] as RequestInit).body as string)).toEqual({ private: 'none' });
  });

  it('arrow keys move nothing: a level applies only when chosen', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Pc/ }));
    screen.getByRole('radio', { name: 'Full access' }).focus();
    await userEvent.keyboard('{ArrowLeft}{ArrowRight}{ArrowUp}{ArrowDown}');
    expect(calls('PATCH', '/api/nodes/pc/private')).toHaveLength(0);
    expect(screen.getByRole('radio', { name: 'Full access' })).toBeChecked();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('keeping encrypted copies is one tap: the device cannot open them', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
    expect(screen.getByRole('radiogroup', { name: 'Private for Vps' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('radio', { name: 'Keeps encrypted copies' }));
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    const set = calls('PATCH', '/api/nodes/vps/private')[0];
    expect(JSON.parse((set[1] as RequestInit).body as string)).toEqual({ private: 'stores' });
  });

  it('a store lists the copies it keeps', async () => {
    const now = Date.now();
    vault = json({
      owners: [
        { owner: 'me', name: 'Home', ts: now - 4 * MIN, files: 10, bytes: 1024 ** 3 },
        { owner: 'pc', name: 'Pc', ts: now - 90 * MIN, files: 5, bytes: 512 * 1024 ** 2 },
      ],
    });
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Box/ }));
    expect(screen.getByRole('radio', { name: 'Keeps encrypted copies' })).toBeChecked();
    expect(screen.getByText(/^Box keeps sealed copies of the Private files of your devices/)).toBeInTheDocument();
    expect(await screen.findByText('Copies on Box')).toBeInTheDocument();
    expect(screen.getByText('1.0 GB · 4 min ago')).toBeInTheDocument();
    expect(screen.getByText('This device')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore Pc here' })).toBeInTheDocument();
  });

  it('a store that holds nothing yet says so; one out of reach says nothing', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Box/ }));
    expect(await screen.findByText('Holds nothing yet')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: /^Box/ }));
    vault = json({ error: 'node unreachable' }, 502);
    await userEvent.click(screen.getByRole('button', { name: /^Box/ }));
    // The line of the first opening is gone at once, not when the second fetch fails.
    expect(screen.queryByText(/^Holds|^Copies on/)).not.toBeInTheDocument();
    await waitFor(() => expect(calls('GET', '/api/vault/box')).toHaveLength(2));
    await act(async () => {});
    expect(screen.queryByText(/^Holds|^Copies on/)).not.toBeInTheDocument();
  });

  it('a guest sees no Private levels and cannot remove devices', async () => {
    network = { ...joined, removed_by: null, guest: true };
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
    expect(screen.queryByRole('radiogroup')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Remove from network...' })).not.toBeInTheDocument();
    // Agents here stay this device's own choice.
    expect(screen.getByRole('checkbox', { name: 'Run agents for Vps' })).toBeInTheDocument();
    expect(
      screen.getByText('Only a device with full access to Private can change access or remove devices'),
    ).toBeInTheDocument();
    expect(calls('GET', '/api/vault/box')).toHaveLength(0);
  });

  it('turning agents on asks first; off is one tap', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
    await userEvent.click(screen.getByRole('checkbox', { name: 'Run agents for Vps' }));
    expect(calls('PATCH', '/api/nodes/vps/agents')).toHaveLength(0);
    screen.getByRole('alertdialog', { name: 'Let Vps run agents on Home?' });
    expect(screen.getByText('Public chats only: Vps has no Private access')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    await userEvent.click(screen.getByRole('button', { name: 'Allow agents' }));
    expect(JSON.parse((calls('PATCH', '/api/nodes/vps/agents')[0][1] as RequestInit).body as string)).toEqual({ agents: true });
    await userEvent.click(screen.getByRole('button', { name: /^Pc/ }));
    await userEvent.click(screen.getByRole('checkbox', { name: 'Run agents for Pc' }));
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(JSON.parse((calls('PATCH', '/api/nodes/pc/agents')[0][1] as RequestInit).body as string)).toEqual({ agents: false });
  });

  it('remove sits in the open row and asks first', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Vps/ }));
    await userEvent.click(screen.getByRole('button', { name: 'Remove from network...' }));
    expect(calls('DELETE', '/api/nodes/vps')).toHaveLength(0);
    screen.getByRole('alertdialog', { name: 'Remove Vps from the network?' });
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(calls('DELETE', '/api/nodes/vps')).toHaveLength(0);
    await userEvent.click(screen.getByRole('button', { name: 'Remove from network...' }));
    await userEvent.click(screen.getByRole('button', { name: 'Remove' }));
    expect(calls('DELETE', '/api/nodes/vps')).toHaveLength(1);
    // The row closes, so a removed device does not come back already open.
    expect(screen.getByRole('button', { name: /^Vps/ })).toHaveAttribute('aria-expanded', 'false');
  });

  it('SAS dialog carries allow_agents for host and joiner', async () => {
    pending = json({ sas: '123456', peer_name: 'Phone' });
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    await screen.findByText('123456', {}, { timeout: 4000 });
    await userEvent.click(screen.getByRole('checkbox', { name: 'Allow agents' }));
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    const c = calls('POST', '/api/pairing/confirm')[0];
    expect(JSON.parse((c[1] as RequestInit).body as string)).toEqual({ trust_private: false, allow_agents: true });
  });

  it('relay address and key are separate fields, saved as one url', async () => {
    settings.relay_url = 'wss://relay.example.com/relay?key=old';
    try {
      render(<Network />);
      await openRelay();
      const address = await screen.findByLabelText('Relay address');
      const key = screen.getByLabelText('Relay key');
      expect(address).toHaveValue('wss://relay.example.com/relay');
      expect(key).toHaveValue('old');
      expect(key).toHaveAttribute('type', 'password');
      await userEvent.click(screen.getByRole('button', { name: 'Show key' }));
      expect(key).toHaveAttribute('type', 'text');
      await userEvent.clear(address);
      await userEvent.type(address, 'other.example.com');
      await userEvent.clear(key);
      await userEvent.type(key, 'new');
      await userEvent.tab();
      await waitFor(() => {
        const bodies = calls('PATCH', '/api/settings').map((c) => JSON.parse((c[1] as RequestInit).body as string));
        expect(bodies.at(-1)).toEqual({ relay_url: 'wss://other.example.com/relay?key=new' });
      });
    } finally {
      settings.relay_url = 'ws://r/relay';
    }
  });

  it('shows the live relay status', async () => {
    relayStatus = { configured: true, active: true, online: false, error: 'relay key missing or wrong' };
    render(<Network />);
    await openRelay();
    expect(await screen.findByRole('status')).toHaveTextContent('relay key missing or wrong');
  });

  it('check tests the relay as typed and shows the result', async () => {
    relayCheck = { ok: false, error: 'relay key missing or wrong' };
    render(<Network />);
    await openRelay();
    const key = await screen.findByLabelText('Relay key');
    await userEvent.type(key, 'typo');
    await userEvent.click(screen.getByRole('button', { name: 'Check relay' }));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('relay key missing or wrong'));
    const body = JSON.parse((calls('POST', '/api/relay/check')[0][1] as RequestInit).body as string);
    expect(body).toEqual({ relay_url: 'ws://r/relay?key=typo' });
    relayCheck = { ok: true, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Check relay' }));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Relay OK'));
  });

  it('invite code can be copied', async () => {
    const writeText = vi.fn(async () => undefined);
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Add device' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Copy code' }));
    expect(writeText).toHaveBeenCalledWith('ws://r/relay#TOK');
  });

  it('each device names its permissions in words', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: /^Pc/ }));
    expect(screen.getByText('Private')).toBeInTheDocument();
    // Private is network-wide, agents are this device only: the words say so.
    expect(screen.getByText(/^Pc sees Private chats and files on all your devices.*Applies on every device\.$/)).toBeInTheDocument();
    expect(screen.getByText(/^Pc can start Claude and Antigravity on this device\..*Only this device\.$/)).toBeInTheDocument();
  });

  it('when adding a device the host shows whom the new device will meet and how', async () => {
    pending = json({ sas: '123456', peer_name: 'Phone' });
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    await screen.findByText('123456', {}, { timeout: 4000 });
    const meet = screen.getByRole('list', { name: 'Phone will also meet' });
    // Without private trust the new device marks every member public.
    expect(meet).toHaveTextContent('Vpspublic files only');
    expect(meet).toHaveTextContent('Pcpublic files only');
    await userEvent.click(screen.getByRole('checkbox', { name: 'Trust private' }));
    // With it, the new device takes this device's view: Pc is trusted, Vps is not.
    expect(meet).toHaveTextContent('Pcprivate files');
    expect(meet).toHaveTextContent('Vpspublic files only');
  });

  it('reopening Settings during an invite shows the same code again', async () => {
    console.log('[Step 1/2] the node is inviting with a code from before');
    pairing = { stage: 'inviting', invite: { code: 'ws://r/relay#OLD', expires_at: Math.floor(Date.now() / 1000) + 200 } };
    render(<Network />);
    console.log('[Step 2/2] the code card is back, no new invite was asked for');
    expect(await screen.findByText('ws://r/relay#OLD')).toBeInTheDocument();
    expect(screen.getByText('Waiting for the other device')).toBeInTheDocument();
    expect(calls('POST', '/api/pairing/invite')).toHaveLength(0);
  });

  it('reopening Settings while joining shows the connecting card', async () => {
    pairing = { stage: 'joining', invite: null };
    render(<Network />);
    expect(await screen.findByText('Connecting to the other device')).toBeInTheDocument();
  });

  it('cancel on the code card ends the invite and brings back Add device', async () => {
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    await screen.findByText('ws://r/relay#TOK');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(calls('POST', '/api/pairing/cancel')).toHaveLength(1);
    expect(screen.queryByText('ws://r/relay#TOK')).toBeNull();
    expect(screen.getByRole('button', { name: 'Add device' })).toBeInTheDocument();
  });

  it('cancel while connecting ends the join', async () => {
    pairing = { stage: 'joining', invite: null };
    render(<Network />);
    await screen.findByText('Connecting to the other device');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(calls('POST', '/api/pairing/cancel')).toHaveLength(1);
    expect(screen.queryByText('Connecting to the other device')).toBeNull();
  });

  it('only the code card and the connecting card offer Cancel', async () => {
    render(<Network />);
    await screen.findByLabelText('Node name');
    expect(screen.queryByRole('button', { name: 'Cancel' })).toBeNull();
  });
});

describe('Network: pairing outcome', () => {
  it('a pairing that fails on the other device shows why and adds no device', async () => {
    console.log('[Step 1/3] add device, the numbers come');
    pending = json({ sas: '123456', peer_name: 'Phone' });
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    expect(await screen.findByText('123456', {}, { timeout: 4000 })).toBeInTheDocument();
    console.log('[Step 2/3] the other device rejects: the card goes, the reason stays');
    pending = null;
    pairing = { stage: 'idle', invite: null, error: 'Rejected on the other device' };
    expect(await screen.findByText('Rejected on the other device', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByText('123456')).toBeNull();
    console.log('[Step 3/3] no new device, Add device is back');
    expect(screen.queryByText('Phone')).toBeNull();
    expect(screen.getByRole('button', { name: 'Add device' })).toBeInTheDocument();
  });

  it('after confirm it waits for the other device, then shows a failure', async () => {
    pending = json({ sas: '123456', peer_name: 'Phone' });
    render(<Network />);
    await screen.findByLabelText('Node name');
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    await screen.findByText('123456', {}, { timeout: 4000 });
    pending = null;
    pairing = { stage: 'finishing', invite: null, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    expect(screen.getByText('Waiting for the other device')).toBeInTheDocument();
    pairing = { stage: 'idle', invite: null, error: 'The other device did not finish pairing' };
    expect(await screen.findByText('The other device did not finish pairing', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByText('Waiting for the other device')).toBeNull();
  });

  it('a pairing that succeeds refreshes the device count', async () => {
    pending = json({ sas: '123456', peer_name: 'Phone' });
    render(<Network />);
    expect(await screen.findByText('r · 3 devices')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Add device' }));
    await screen.findByText('123456', {}, { timeout: 4000 });
    pending = null;
    pairing = { stage: 'finishing', invite: null, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    network = { ...joined, devices: 4 };
    pairing = { stage: 'idle', invite: null, error: null };
    expect(await screen.findByText('r · 4 devices', {}, { timeout: 4000 })).toBeInTheDocument();
  });

  it('the device count follows the device list once the new device is a member', async () => {
    console.log('[Step 1/3] three devices; a pairing ends before the host lists the new one');
    let listed = nodes.slice(0, 3);
    const base = f.getMockImplementation() as (url: string, init?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (url: string, init?: RequestInit) => {
      if (url === '/api/nodes') return json(listed);
      if (url === '/api/network') return json({ ...joined, devices: listed.length });
      return base(url, init);
    });
    render(<Network />);
    expect(await screen.findByText('r · 3 devices')).toBeInTheDocument();
    console.log('[Step 2/3] the next device list poll includes the new device');
    listed = [...listed, { node_id: 'phone', name: 'Phone', is_self: false, online: true, trust: 'public', agents: false, private: 'none' }];
    await act(async () => {
      await useNodesStore.getState().load();
    });
    console.log('[Step 3/3] the header line counts it without reopening Settings');
    expect(await screen.findByText('r · 4 devices')).toBeInTheDocument();
  });

  it('reopening Settings after a failed pairing shows the reason', async () => {
    pairing = { stage: 'idle', invite: null, error: 'Pairing timed out' };
    render(<Network />);
    expect(await screen.findByText('Pairing timed out')).toBeInTheDocument();
  });
});

describe('Network: not in a network', () => {
  const code = 'ws://r/relay#AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA';
  beforeEach(() => {
    network = alone;
  });

  it('offers Join first and Create second, nothing else', async () => {
    render(<Network />);
    const join = await screen.findByRole('button', { name: 'Join a network' });
    const create = screen.getByRole('button', { name: 'Create a network' });
    expect(join.compareDocumentPosition(create) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    const phrase = screen.getByRole('button', { name: 'Use the recovery phrase' });
    expect(create.compareDocumentPosition(phrase) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(screen.queryByRole('button', { name: 'Add device' })).toBeNull();
    expect(screen.getByLabelText('Node name')).toHaveValue('Home');
  });

  it('gets back in with the recovery phrase through the relay it knew, then offers the stores to restore from', async () => {
    console.log('[Step 1/3] open the recovery phrase');
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Use the recovery phrase' }));
    expect(screen.getByRole('heading', { name: 'Get back in' })).toBeInTheDocument();
    expect(screen.getByLabelText('Relay')).toHaveValue('ws://r/relay');
    console.log('[Step 2/3] paste the words and get back in');
    fireEvent.paste(screen.getByLabelText('Word 1'), {
      clipboardData: { getData: () => 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Get back in' }));
    expect(JSON.parse((calls('POST', '/api/recovery/join')[0][1] as RequestInit).body as string).relay_url).toBe('ws://r/relay');
    console.log('[Step 3/3] back in: restore from the store');
    expect(await screen.findByText('You are back in Home net')).toBeInTheDocument();
    expect(screen.getByText('Box keeps encrypted copies of your Private files.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Restore from Box' }));
    expect(await screen.findByText('Holds nothing yet')).toBeInTheDocument();
    expect(screen.queryByText('You are back in Home net')).toBeNull();
  });

  it('back in through a device not yet known as a store: offered when it holds copies, and its row lists them', async () => {
    via = 'vps';
    viaVault = { owners: [{ owner: 'old', name: 'Old pc', ts: Date.now() - 4 * MIN, files: 3, bytes: 1e6 }] };
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Use the recovery phrase' }));
    fireEvent.paste(screen.getByLabelText('Word 1'), {
      clipboardData: { getData: () => 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Get back in' }));
    expect(await screen.findByText('Vps keeps encrypted copies of your Private files.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Restore from Vps' }));
    expect(await screen.findByText('Copies on Vps')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Restore Old pc here' })).toBeInTheDocument();
  });

  it('back in while the way in still connects: its copies are offered once it answers', async () => {
    via = 'vps';
    vaultFails = [502, 502];
    viaVault = { owners: [{ owner: 'old', name: 'Old pc', ts: Date.now() - 4 * MIN, files: 3, bytes: 1e6 }] };
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Use the recovery phrase' }));
    fireEvent.paste(screen.getByLabelText('Word 1'), {
      clipboardData: { getData: () => 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Get back in' }));
    expect(await screen.findByText('Vps keeps encrypted copies of your Private files.', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(calls('GET', '/api/vault/vps')).toHaveLength(3);
  });

  it('back in through a device that refuses its copies list: asked once', async () => {
    via = 'vps';
    vaultFails = [403];
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Use the recovery phrase' }));
    fireEvent.paste(screen.getByLabelText('Word 1'), {
      clipboardData: { getData: () => 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Get back in' }));
    await waitFor(() => expect(calls('GET', '/api/vault/vps')).toHaveLength(1));
    await new Promise((r) => setTimeout(r, 1500));
    expect(calls('GET', '/api/vault/vps')).toHaveLength(1);
  });

  it('back in through a device that holds no copies: it is not offered', async () => {
    via = 'vps';
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Use the recovery phrase' }));
    fireEvent.paste(screen.getByLabelText('Word 1'), {
      clipboardData: { getData: () => 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Get back in' }));
    expect(await screen.findByText('Box keeps encrypted copies of your Private files.')).toBeInTheDocument();
    await waitFor(() => expect(calls('GET', '/api/vault/vps')).toHaveLength(1));
    expect(screen.queryByRole('button', { name: 'Restore from Vps' })).toBeNull();
  });

  it('back in: Later puts the note away', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Use the recovery phrase' }));
    fireEvent.paste(screen.getByLabelText('Word 1'), {
      clipboardData: { getData: () => 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about' },
    });
    await userEvent.click(screen.getByRole('button', { name: 'Get back in' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Later' }));
    expect(screen.queryByText('You are back in Home net')).toBeNull();
    expect(screen.queryByText('Holds nothing yet')).toBeNull();
  });

  it('without a chosen name the name comes first: prefilled, and Join and Create wait for it', async () => {
    unnamed = true;
    render(<Network />);
    const field = await screen.findByLabelText('Node name');
    expect(field).toHaveValue('devbox');
    expect(screen.getByRole('button', { name: 'Join a network' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Create a network' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Save name' }));
    expect(JSON.parse((calls('PATCH', '/api/settings')[0][1] as RequestInit).body as string)).toEqual({ node_name: 'devbox' });
    await waitFor(() => expect(screen.getByRole('button', { name: 'Join a network' })).toBeEnabled());
    expect(screen.getByRole('button', { name: 'Create a network' })).toBeEnabled();
  });

  it('says who removed this device until it is dismissed', async () => {
    console.log('[Step 1/3] another device removed this one');
    network = { ...alone, removed_by: 'Laptop' };
    render(<Network />);
    expect(await screen.findByText('Removed from the network by Laptop')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Join a network' })).toBeInTheDocument();
    console.log('[Step 2/3] dismiss it');
    await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }));
    expect(calls('POST', '/api/network/dismiss')).toHaveLength(1);
    console.log('[Step 3/3] the notice is gone');
    await waitFor(() => expect(screen.queryByText('Removed from the network by Laptop')).toBeNull());
  });

  it('shows no removal notice when nobody removed this device', async () => {
    network = { ...alone, removed_by: null };
    render(<Network />);
    await screen.findByRole('button', { name: 'Join a network' });
    expect(screen.queryByText(/Removed from the network/)).toBeNull();
    expect(screen.queryByRole('button', { name: 'Dismiss' })).toBeNull();
  });

  it('join sends the code, connects, then shows the numbers without the private toggle', async () => {
    console.log('[Step 1/3] open Join and paste a device code');
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Join a network' }));
    const field = screen.getByLabelText('Code from the other device');
    expect(screen.getByRole('button', { name: 'Join' })).toBeDisabled();
    await userEvent.type(field, code);
    expect(screen.getByText('Joins the network on r')).toBeInTheDocument();
    console.log('[Step 2/3] join');
    await userEvent.click(screen.getByRole('button', { name: 'Join' }));
    const body = JSON.parse((calls('POST', '/api/pairing/join')[0][1] as RequestInit).body as string);
    expect(body).toEqual({ code, name: 'Home' });
    expect(await screen.findByText('Connecting to the other device')).toBeInTheDocument();
    console.log('[Step 3/3] the numbers come, confirm');
    pending = json({ sas: '111222', peer_name: 'hostid' });
    expect(await screen.findByText('111222', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByRole('checkbox', { name: 'Trust private' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    expect(calls('POST', '/api/pairing/confirm')).toHaveLength(1);
  });

  it('a relay code pasted into Join offers to create instead', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Join a network' }));
    await userEvent.type(screen.getByLabelText('Code from the other device'), 'relay.example.com?key=k');
    expect(screen.getByRole('button', { name: 'Join' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Create a network with it' }));
    expect(screen.getByLabelText('Relay code')).toHaveValue('relay.example.com?key=k');
  });

  it('create checks the relay, then starts the network', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Create a network' }));
    await userEvent.type(screen.getByLabelText('Relay code'), 'relay.example.com?key=k');
    expect(screen.getByLabelText('Network name')).toHaveAttribute('placeholder', 'relay.example.com');
    await userEvent.type(screen.getByLabelText('Network name'), 'Home');
    await userEvent.click(screen.getByRole('button', { name: 'Create network' }));
    const check = JSON.parse((calls('POST', '/api/relay/check')[0][1] as RequestInit).body as string);
    expect(check).toEqual({ relay_url: 'wss://relay.example.com/relay?key=k' });
    const body = JSON.parse((calls('POST', '/api/network/create')[0][1] as RequestInit).body as string);
    expect(body).toEqual({ relay_url: 'wss://relay.example.com/relay?key=k', name: 'Home' });
    expect(await screen.findByRole('button', { name: 'Add device' })).toBeInTheDocument();
  });

  it('create stops when the relay does not answer', async () => {
    relayCheck = { ok: false, error: 'relay key missing or wrong' };
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Create a network' }));
    await userEvent.type(screen.getByLabelText('Relay code'), 'relay.example.com?key=bad');
    await userEvent.click(screen.getByRole('button', { name: 'Create network' }));
    expect(await screen.findByText('relay key missing or wrong')).toBeInTheDocument();
    expect(calls('POST', '/api/network/create')).toHaveLength(0);
  });

  it('a join that fails before the numbers shows why', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Join a network' }));
    await userEvent.type(screen.getByLabelText('Code from the other device'), code);
    pairing = { stage: 'joining', invite: null, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Join' }));
    expect(await screen.findByText('Connecting to the other device')).toBeInTheDocument();
    pairing = { stage: 'idle', invite: null, error: 'The code was used, expired or cancelled' };
    expect(await screen.findByText('The code was used, expired or cancelled', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.queryByText('Connecting to the other device')).toBeNull();
    expect(screen.getByLabelText('Code from the other device')).toBeInTheDocument();
  });

  it('a joiner whose numbers the host rejects sees why on the join form until the next action', async () => {
    console.log('[Step 1/4] join with a device code, the numbers come');
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Join a network' }));
    await userEvent.type(screen.getByLabelText('Code from the other device'), code);
    pairing = { stage: 'joining', invite: null, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Join' }));
    pending = json({ sas: '111222', peer_name: 'Host' });
    pairing = { stage: 'confirm', invite: null, error: null };
    await screen.findByText('111222', {}, { timeout: 4000 });
    console.log('[Step 2/4] confirm here, the host still decides');
    pending = null;
    pairing = { stage: 'finishing', invite: null, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Confirm' }));
    expect(screen.getByText('Waiting for the other device')).toBeInTheDocument();
    console.log('[Step 3/4] the host rejects: the join form is back with the reason');
    pairing = { stage: 'idle', invite: null, error: 'Rejected on the other device' };
    expect(await screen.findByText('Rejected on the other device', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.getByLabelText('Code from the other device')).toBeInTheDocument();
    // The node keeps reporting the last failure: later polls must not hide it.
    await act(async () => {
      await new Promise((r) => setTimeout(r, 1500));
    });
    expect(screen.getByText('Rejected on the other device')).toBeInTheDocument();
    console.log('[Step 4/4] the next action clears it');
    await userEvent.click(screen.getByRole('button', { name: 'Back' }));
    expect(screen.queryByText('Rejected on the other device')).toBeNull();
  });

  it('a joiner that reopened Settings while waiting sees the rejection on the join form', async () => {
    console.log('[Step 1/3] this device confirmed, Settings was closed and is opened again');
    pairing = { stage: 'finishing', invite: null, error: null };
    render(<Network />);
    expect(await screen.findByText('Waiting for the other device')).toBeInTheDocument();
    console.log('[Step 2/3] the host rejects');
    pairing = { stage: 'idle', invite: null, error: 'Rejected on the other device' };
    expect(await screen.findByText('Rejected on the other device', {}, { timeout: 4000 })).toBeInTheDocument();
    console.log('[Step 3/3] the reason is on the join form, ready for a new code');
    expect(screen.getByLabelText('Code from the other device')).toBeInTheDocument();
  });

  it('a joiner rejected by the host before deciding sees why', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Join a network' }));
    await userEvent.type(screen.getByLabelText('Code from the other device'), code);
    pairing = { stage: 'joining', invite: null, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Join' }));
    pending = json({ sas: '111222', peer_name: 'Host' });
    pairing = { stage: 'confirm', invite: null, error: null };
    await screen.findByText('111222', {}, { timeout: 4000 });
    pending = null;
    pairing = { stage: 'idle', invite: null, error: 'Rejected on the other device' };
    expect(await screen.findByText('Rejected on the other device', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.getByLabelText('Code from the other device')).toBeInTheDocument();
  });

  it('the joiner card names the host by its device name', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Join a network' }));
    await userEvent.type(screen.getByLabelText('Code from the other device'), code);
    pairing = { stage: 'joining', invite: null, error: null };
    await userEvent.click(screen.getByRole('button', { name: 'Join' }));
    pending = json({ sas: '111222', peer_name: 'Charlie' });
    pairing = { stage: 'confirm', invite: null, error: null };
    expect(await screen.findByText('111222', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(screen.getByText('What Charlie may do on Home')).toBeInTheDocument();
  });

  it('back returns to the choice', async () => {
    render(<Network />);
    await userEvent.click(await screen.findByRole('button', { name: 'Create a network' }));
    await userEvent.click(screen.getByRole('button', { name: 'Back' }));
    expect(screen.getByRole('button', { name: 'Join a network' })).toBeInTheDocument();
  });

  it('reopening Settings while joining shows the connecting card', async () => {
    pairing = { stage: 'joining', invite: null };
    render(<Network />);
    expect(await screen.findByText('Connecting to the other device')).toBeInTheDocument();
  });
});
