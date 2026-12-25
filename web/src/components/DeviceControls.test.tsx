import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { DeviceControls } from './DeviceControls';
import type { NodeInfo } from '../api/types';

const vps: NodeInfo = { node_id: 'vps', name: 'Vps', is_self: false, online: true, trust: 'public', agents: false, private: 'none' };
const box: NodeInfo = { ...vps, node_id: 'box', name: 'Box', private: 'stores', stores: true };
const pc: NodeInfo = { ...vps, node_id: 'pc', name: 'Pc', trust: 'full', agents: true, private: 'full' };
let f: ReturnType<typeof vi.fn>;
const sent = () => f.mock.calls.map((c) => [(c[1] as RequestInit).method, c[0], (c[1] as RequestInit).body ?? null]);

beforeEach(() => {
  f = vi.fn(async () => new Response(null, { status: 204 }));
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

const show = (n: NodeInfo, guest = false) =>
  render(<DeviceControls n={n} selfName="Home" guest={guest} act={(run) => run()} />);
const access = (name: string) => screen.getByRole('checkbox', { name: `Private access for ${name}` });

describe('DeviceControls', () => {
  it('giving Private access asks first; Cancel has the focus and changes nothing', async () => {
    show(vps);
    expect(access('Vps')).not.toBeChecked();
    await userEvent.click(access('Vps'));
    const ask = screen.getByRole('alertdialog', { name: 'Give Vps access to Private?' });
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    await userEvent.keyboard('{Enter}');
    expect(ask).not.toBeInTheDocument();
    expect(access('Vps')).toHaveFocus();
    expect(sent()).toEqual([]);
    await userEvent.click(access('Vps'));
    await userEvent.click(screen.getByRole('button', { name: 'Give access' }));
    expect(sent()).toEqual([['PATCH', '/api/nodes/vps/trust', '{"trust":"full"}']]);
  });

  it('taking it asks too, and says what the device loses and keeps', async () => {
    show(pc);
    expect(access('Pc')).toBeChecked();
    await userEvent.click(access('Pc'));
    screen.getByRole('alertdialog', { name: 'Take Private access from Pc?' });
    expect(screen.getByText('Loses the Private key')).toBeInTheDocument();
    expect(screen.getByText('Keeps its own Private files, and what it stores for others')).toBeInTheDocument();
    expect(sent()).toEqual([]);
    await userEvent.click(screen.getByRole('button', { name: 'Take access' }));
    expect(sent()).toEqual([['PATCH', '/api/nodes/pc/trust', '{"trust":"public"}']]);
  });

  it('a question never turns into the opposite one when access changes elsewhere', async () => {
    const act = (run: () => Promise<void>) => run();
    const { rerender } = render(<DeviceControls n={pc} selfName="Home" guest={false} act={act} />);
    await userEvent.click(access('Pc'));
    rerender(<DeviceControls n={{ ...pc, private: 'none', trust: 'public' }} selfName="Home" guest={false} act={act} />);
    expect(screen.queryByRole('alertdialog')).toBeNull();
    expect(access('Pc')).not.toBeChecked();
  });

  it('a storage device without access has the switch off', () => {
    show(box);
    expect(access('Box')).not.toBeChecked();
  });

  it('agents: on asks first, off is one tap', async () => {
    const { unmount } = show(vps);
    await userEvent.click(screen.getByRole('checkbox', { name: 'Run agents for Vps' }));
    screen.getByRole('alertdialog', { name: 'Let Vps run agents on Home?' });
    expect(screen.getByText('Public chats only: Vps has no Private access')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    expect(sent()).toEqual([]);
    await userEvent.click(screen.getByRole('button', { name: 'Allow agents' }));
    unmount();
    show(pc);
    await userEvent.click(screen.getByRole('checkbox', { name: 'Run agents for Pc' }));
    expect(sent()).toEqual([
      ['PATCH', '/api/nodes/vps/agents', '{"agents":true}'],
      ['PATCH', '/api/nodes/pc/agents', '{"agents":false}'],
    ]);
  });

  it('removal asks first; escape cancels only the question', async () => {
    const onDocKey = vi.fn();
    document.addEventListener('keydown', onDocKey);
    try {
      show(vps);
      await userEvent.click(screen.getByRole('button', { name: 'Remove from network...' }));
      await userEvent.click(screen.getByText(/It disappears on every device/));
      await userEvent.keyboard('{Escape}');
      expect(screen.queryByRole('alertdialog')).toBeNull();
      expect(screen.getByRole('button', { name: 'Remove from network...' })).toHaveFocus();
      expect(onDocKey).not.toHaveBeenCalledWith(expect.objectContaining({ key: 'Escape' }));
    } finally {
      document.removeEventListener('keydown', onDocKey);
    }
    await userEvent.click(screen.getByRole('button', { name: 'Remove from network...' }));
    expect(sent()).toEqual([]);
    await userEvent.click(screen.getByRole('button', { name: 'Remove' }));
    expect(sent()).toEqual([['DELETE', '/api/nodes/vps', null]]);
  });

  it('a guest changes only its own choice', () => {
    show(vps, true);
    expect(screen.getAllByRole('checkbox')).toEqual([screen.getByRole('checkbox', { name: 'Run agents for Vps' })]);
    expect(screen.queryByRole('button', { name: 'Remove from network...' })).toBeNull();
    expect(screen.getByText('Only a device with full access to Private can change access or remove devices')).toBeInTheDocument();
  });
});
