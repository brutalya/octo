import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ShareDialog } from './ShareDialog';
import { useSharesStore } from '../stores/shares';
import { useNodesStore } from '../stores/nodes';
import type { NodeInfo } from '../api/types';
import type { ShareUnit } from '../api/shares';

const node = (node_id: string, name: string, trust: NodeInfo['trust'], is_self = false): NodeInfo => ({
  node_id, name, is_self, online: true, trust, agents: false,
});
const unit: ShareUnit = { id: 'U1', kind: 'folder', name: 'Plans', creator: 'me', members: ['me', 'pc'], autosync: false, mount: 'Plans' };
const share = vi.fn(async () => unit);
const addMember = vi.fn(async () => {});
const removeMember = vi.fn(async () => {});
const onClose = vi.fn();

beforeEach(() => {
  vi.clearAllMocks();
  useNodesStore.setState({ nodes: [node('me', 'Laptop', null, true), node('pc', 'Pc', 'full'), node('ph', 'Phone', 'full'), node('tv', 'Tv', 'public')] });
  useSharesStore.setState({ units: [unit], files: {}, error: null, share, addMember, removeMember });
});

describe('ShareDialog', () => {
  it('offers only the devices that are Mine', () => {
    render(<ShareDialog target={{ kind: 'path', path: 'work/Plans', dir: true }} onClose={onClose} />);
    expect(screen.getByRole('checkbox', { name: 'Pc' })).toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Phone' })).toBeInTheDocument();
    expect(screen.queryByRole('checkbox', { name: 'Tv' })).toBeNull();
    expect(screen.queryByRole('checkbox', { name: 'Laptop' })).toBeNull();
  });

  it('shares a Private path in place with the picked devices', async () => {
    render(<ShareDialog target={{ kind: 'path', path: 'work/Plans', dir: true }} onClose={onClose} />);
    expect(screen.getByRole('button', { name: 'Share' })).toBeDisabled();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Phone' }));
    await userEvent.click(screen.getByRole('button', { name: 'Share' }));
    expect(share).toHaveBeenCalledWith({ from_path: 'work/Plans' }, ['ph']);
    expect(onClose).toHaveBeenCalled();
  });

  it('creates a new shared folder by name', async () => {
    render(<ShareDialog target={{ kind: 'new' }} onClose={onClose} />);
    await userEvent.type(screen.getByRole('textbox', { name: 'Folder name' }), 'Trips');
    await userEvent.click(screen.getByRole('checkbox', { name: 'Pc' }));
    await userEvent.click(screen.getByRole('button', { name: 'Share' }));
    expect(share).toHaveBeenCalledWith({ name: 'Trips' }, ['pc']);
  });

  it('a shared unit shows its members checked; checking adds at once', async () => {
    render(<ShareDialog target={{ kind: 'unit', id: 'U1' }} onClose={onClose} />);
    expect(screen.getByRole('checkbox', { name: 'Pc' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'Phone' })).not.toBeChecked();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Phone' }));
    expect(addMember).toHaveBeenCalledWith('U1', 'ph');
  });

  it('unchecking a member asks before removing it from the folder on every device', async () => {
    render(<ShareDialog target={{ kind: 'unit', id: 'U1' }} onClose={onClose} />);
    await userEvent.click(screen.getByRole('checkbox', { name: 'Pc' }));
    expect(removeMember).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(removeMember).not.toHaveBeenCalled();
    await userEvent.click(screen.getByRole('checkbox', { name: 'Pc' }));
    await userEvent.click(screen.getByRole('button', { name: 'Remove Pc from this folder' }));
    expect(removeMember).toHaveBeenCalledWith('U1', 'pc');
  });

  it('a shared file says file', async () => {
    useSharesStore.setState({ units: [{ ...unit, kind: 'file', name: 'tax.pdf' }] });
    render(<ShareDialog target={{ kind: 'unit', id: 'U1' }} onClose={onClose} />);
    await userEvent.click(screen.getByRole('checkbox', { name: 'Pc' }));
    expect(screen.getByRole('button', { name: 'Remove Pc from this file' })).toBeInTheDocument();
  });

  it('shows why the last change was refused, and starts without an old error', async () => {
    useSharesStore.setState({ error: 'stale' });
    render(<ShareDialog target={{ kind: 'unit', id: 'U1' }} onClose={onClose} />);
    expect(screen.queryByText('stale')).toBeNull();
    act(() => useSharesStore.setState({ error: 'invalid name' }));
    expect(screen.getByRole('alert')).toHaveTextContent('invalid name');
  });

  it('with no other device in Private it says where to change that', () => {
    useNodesStore.setState({ nodes: [node('me', 'Laptop', null, true), node('tv', 'Tv', 'public')] });
    render(<ShareDialog target={{ kind: 'path', path: 'a.md', dir: false }} onClose={onClose} />);
    expect(screen.getByText(/Settings → Network/)).toBeInTheDocument();
  });
});
