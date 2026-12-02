import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { FileTree } from './FileTree';
import { useFilesStore } from '../stores/files';
import { useSharesStore } from '../stores/shares';
import { useNodesStore } from '../stores/nodes';
import type { NodeInfo } from '../api/types';
import type { ShareFile, ShareUnit } from '../api/shares';

const node = (node_id: string, name: string, online: boolean, is_self = false): NodeInfo => ({
  node_id, name, is_self, online, trust: is_self ? null : 'full', agents: false,
});
const plans: ShareUnit = { id: 'U1', kind: 'folder', name: 'Plans', creator: 'me', members: ['me', 'pc', 'ph'], autosync: false, mount: 'Plans' };
const tax: ShareUnit = { id: 'U2', kind: 'file', name: 'tax.pdf', creator: 'pc', members: ['me', 'pc'], autosync: false, mount: '' };
const sf = (file_id: string, path: string, holders: string[], extra: Partial<ShareFile> = {}): ShareFile => ({
  file_id, path, kind: 'file', size: 10, modified: 1, holders, here: holders.includes('me'), online: true, outdated: null, ...extra,
});
const newer = sf('F1', 'notes.md', ['me', 'pc'], { outdated: { ver: { ts: 9, by: 'pc' }, by: 'pc', renamed: false, path: 'notes.md' } });
const moved = sf('F2', 'old.md', ['me', 'pc'], { outdated: { ver: { ts: 9, by: 'pc' }, by: 'pc', renamed: true, path: 'new.md' } });
const remote = sf('F3', 'far.md', ['pc']);
const offline = sf('F4', 'cold.md', ['ph'], { online: false });
const alone = sf('F5', 'solo.md', ['me']);
const sub = sf('D1', 'drafts', ['me'], { kind: 'dir' });

const s = {
  get: vi.fn(async () => {}),
  getDir: vi.fn(async () => 1),
  update: vi.fn(async () => {}),
  keep: vi.fn(async () => {}),
  saveCopy: vi.fn(async () => {}),
  remove: vi.fn(async () => {}),
  leave: vi.fn(async () => {}),
  setAutosync: vi.fn(async () => {}),
  renameFile: vi.fn(async () => {}),
  renameUnit: vi.fn(async () => {}),
  mkdir: vi.fn(async () => {}),
  upload: vi.fn(async () => {}),
  open: vi.fn(async () => {}),
};

beforeEach(() => {
  vi.clearAllMocks();
  useNodesStore.setState({ nodes: [node('me', 'Laptop', true, true), node('pc', 'Pc', true), node('ph', 'Phone', false)] });
  useFilesStore.setState({
    entries: { private: [{ path: 'mine.md', kind: 'file', size: 1, modified: 1 }], public: [{ path: 'pub.md', kind: 'file', size: 1, modified: 1 }] },
    others: { private: [], public: [] },
  });
  useSharesStore.setState({
    units: [plans, tax],
    files: { U1: [sub, newer, moved, remote, offline, alone], U2: [sf('T1', 'tax.pdf', ['me', 'pc'])] },
    error: null,
    ...s,
  });
});
afterEach(() => vi.unstubAllGlobals());

const openPlans = () => userEvent.click(screen.getByText('Plans'));
const menuOf = (text: string) => {
  fireEvent.contextMenu(screen.getByText(text));
  return screen.getByRole('menu');
};

describe('FileTree: shared Private folders and files', () => {
  it('shows a shared folder and a shared file in place, with the members on hover', () => {
    render(<FileTree space="private" device="Laptop" />);
    expect(screen.getByText('mine.md')).toBeInTheDocument();
    expect(screen.getByText('Plans')).toBeInTheDocument();
    expect(screen.getByText('tax.pdf')).toBeInTheDocument();
    const icons = screen.getAllByRole('img', { name: 'Shared' });
    expect(icons).toHaveLength(2);
    expect(icons[0].closest('[title]')).toHaveAttribute('title', 'Shared with Pc, Phone');
  });

  it('the Public tree has no shares', () => {
    render(<FileTree space="public" device="Laptop" />);
    expect(screen.queryByText('Plans')).toBeNull();
    fireEvent.contextMenu(screen.getByText('pub.md'));
    expect(screen.queryByRole('menuitem', { name: 'Share' })).toBeNull();
  });

  it('a file not here is dimmed with its holders and can be fetched', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    expect(screen.getByText('far.md').closest('button')).toHaveTextContent('Pc');
    await userEvent.click(within(menuOf('far.md')).getByRole('menuitem', { name: 'Get on Laptop' }));
    expect(s.get).toHaveBeenCalledWith('U1', 'F3');
  });

  it('a file only offline devices hold is dimmed and says so', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    const row = screen.getByText('cold.md').closest('div') as HTMLElement;
    expect(row.className).toContain('opacity-60');
    await userEvent.click(screen.getByText('cold.md'));
    expect(screen.getByRole('status')).toHaveTextContent('Phone is offline');
  });

  it('newer on another device: Update, Keep mine, Save as copy', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    expect(screen.getByText('newer on Pc')).toBeInTheDocument();
    await userEvent.click(within(menuOf('notes.md')).getByRole('menuitem', { name: 'Update' }));
    expect(s.update).toHaveBeenCalledWith('U1', newer);
    await userEvent.click(within(menuOf('notes.md')).getByRole('menuitem', { name: 'Keep mine' }));
    expect(s.keep).toHaveBeenCalledWith('U1', newer);
    await userEvent.click(within(menuOf('notes.md')).getByRole('menuitem', { name: 'Save as copy' }));
    expect(s.saveCopy).toHaveBeenCalledWith('U1', newer);
  });

  it('renamed on another device: Apply or Keep', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    expect(screen.getByText('renamed on Pc')).toHaveAttribute('title', 'Renamed on Pc to new.md');
    const m = menuOf('old.md');
    expect(within(m).queryByRole('menuitem', { name: 'Save as copy' })).toBeNull();
    await userEvent.click(within(m).getByRole('menuitem', { name: 'Apply' }));
    expect(s.update).toHaveBeenCalledWith('U1', moved);
    await userEvent.click(within(menuOf('old.md')).getByRole('menuitem', { name: 'Keep' }));
    expect(s.keep).toHaveBeenCalledWith('U1', moved);
  });

  it('clicking an outdated file offers the choice instead of opening it', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    await userEvent.click(screen.getByText('notes.md'));
    expect(s.open).not.toHaveBeenCalled();
    expect(screen.getByRole('menuitem', { name: 'Update' })).toBeInTheDocument();
  });

  it('clicking a file held here opens it', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    await userEvent.click(screen.getByText('solo.md'));
    expect(s.open).toHaveBeenCalledWith('U1', alone, 'Plans/solo.md');
  });

  it('delete removes only this copy, and says when no other device has it', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    await userEvent.click(within(menuOf('notes.md')).getByRole('menuitem', { name: 'Delete' }));
    expect(screen.getByText('Removes the copy on this device')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Delete' }));
    expect(s.remove).toHaveBeenCalledWith('U1', 'F1');
    await userEvent.click(within(menuOf('solo.md')).getByRole('menuitem', { name: 'Delete' }));
    expect(screen.getByText('No other device has this file')).toBeInTheDocument();
  });

  it('the shared folder has auto-sync, share, rename and leave', async () => {
    render(<FileTree space="private" device="Laptop" />);
    const m = menuOf('Plans');
    const sync = within(m).getByRole('menuitemcheckbox', { name: 'Auto-sync' });
    expect(sync).toHaveAttribute('aria-checked', 'false');
    await userEvent.click(sync);
    expect(s.setAutosync).toHaveBeenCalledWith('U1', true);
    await userEvent.click(within(menuOf('Plans')).getByRole('menuitem', { name: 'Leave' }));
    expect(screen.getByText('Files not on this device will no longer be listed')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('menuitem', { name: 'Leave' }));
    expect(s.leave).toHaveBeenCalledWith('U1');
  });

  it('auto-sync on shows on the folder row', () => {
    useSharesStore.setState({ units: [{ ...plans, autosync: true }] });
    render(<FileTree space="private" device="Laptop" />);
    expect(screen.getByRole('img', { name: 'Auto-sync on' })).toBeInTheDocument();
  });

  it('Share on the shared folder opens its member list', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await userEvent.click(within(menuOf('Plans')).getByRole('menuitem', { name: 'Share' }));
    expect(screen.getByRole('dialog', { name: 'Share Plans' })).toBeInTheDocument();
    expect(screen.getByRole('checkbox', { name: 'Pc' })).toBeChecked();
  });

  it('a shared file unit has share, auto-sync and leave on its own menu', () => {
    render(<FileTree space="private" device="Laptop" />);
    const m = menuOf('tax.pdf');
    expect(within(m).getByRole('menuitem', { name: 'Share' })).toBeInTheDocument();
    expect(within(m).getByRole('menuitemcheckbox', { name: 'Auto-sync' })).toBeInTheDocument();
    expect(within(m).getByRole('menuitem', { name: 'Leave' })).toBeInTheDocument();
  });

  it('Get all inside the shared folder fetches what is not here', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await userEvent.click(within(menuOf('Plans')).getByRole('menuitem', { name: 'Get all on Laptop' }));
    expect(s.getDir).toHaveBeenCalledWith('U1', '');
  });

  it('renames inside the unit by its own path, and the folder by unit name', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    await userEvent.click(within(menuOf('solo.md')).getByRole('menuitem', { name: 'Rename' }));
    const input = screen.getByRole('textbox');
    await userEvent.clear(input);
    await userEvent.type(input, 'duo.md{Enter}');
    expect(s.renameFile).toHaveBeenCalledWith('U1', 'F5', 'duo.md');
    await userEvent.click(within(menuOf('Plans')).getByRole('menuitem', { name: 'Rename' }));
    const input2 = screen.getByRole('textbox');
    await userEvent.clear(input2);
    await userEvent.type(input2, 'Ideas{Enter}');
    expect(s.renameUnit).toHaveBeenCalledWith(plans, 'Ideas');
  });

  it('new folder and upload inside a shared subfolder go to the unit', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    await userEvent.click(within(menuOf('drafts')).getByRole('menuitem', { name: 'New folder' }));
    await userEvent.type(screen.getByRole('textbox'), 'old{Enter}');
    expect(s.mkdir).toHaveBeenCalledWith('U1', 'drafts/old');
    await userEvent.click(within(menuOf('drafts')).getByRole('menuitem', { name: 'Upload here' }));
    const file = new File(['x'], 'x.txt');
    await userEvent.upload(screen.getByLabelText('Upload to folder'), file);
    expect(s.upload).toHaveBeenCalledWith('U1', 'drafts', [file]);
  });

  it('versions list each device version', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async () =>
        new Response(
          JSON.stringify({
            file_id: 'F1',
            kind: 'file',
            here: { ts: 1, by: 'me' },
            versions: [
              { ver: { ts: 1, by: 'me' }, parent: null, path: 'notes.md', size: 10, modified: 1, hash: 'a', holders: ['me'] },
              { ver: { ts: 9, by: 'pc' }, parent: { ts: 1, by: 'me' }, path: 'notes.md', size: 12, modified: 9, hash: 'b', holders: ['pc'] },
            ],
          }),
          { status: 200 },
        ),
      ),
    );
    render(<FileTree space="private" device="Laptop" />);
    await openPlans();
    await userEvent.click(within(menuOf('notes.md')).getByRole('menuitem', { name: 'Versions' }));
    const list = await screen.findByRole('list', { name: 'Versions' });
    expect(within(list).getAllByRole('listitem')).toHaveLength(2);
    expect(list).toHaveTextContent('Laptop');
    expect(list).toHaveTextContent('Pc');
  });

  it('an unshared Private file or folder can be shared; the root menu omits New shared folder', async () => {
    render(<FileTree space="private" device="Laptop" />);
    await userEvent.click(within(menuOf('mine.md')).getByRole('menuitem', { name: 'Share' }));
    expect(screen.getByRole('dialog', { name: 'Share mine.md' })).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Close' }));
    const rootMenu = menuOf('Private');
    expect(within(rootMenu).getByRole('menuitem', { name: 'New folder' })).toBeInTheDocument();
    expect(within(rootMenu).getByRole('menuitem', { name: 'Upload here' })).toBeInTheDocument();
    expect(within(rootMenu).queryByRole('menuitem', { name: 'New shared folder' })).toBeNull();
  });

  describe('selecting and attaching shared Private entries', () => {
    const emptyUnit: ShareUnit = { id: 'U3', kind: 'folder', name: 'EmptyShare', creator: 'me', members: ['me', 'pc'], autosync: false, mount: 'EmptyShare' };
    const gammaOnlyUnit: ShareUnit = { id: 'U4', kind: 'folder', name: 'GammaOnly', creator: 'me', members: ['me', 'ph'], autosync: false, mount: 'GammaOnly' };

    it('renders checkboxes on shared folders, shared files, and files inside shared folders, but not empty folders', async () => {
      useSharesStore.setState({
        units: [plans, tax, emptyUnit],
        files: {
          U1: [sub, newer, remote],
          U2: [sf('T1', 'tax.pdf', ['me', 'pc'])],
          U3: [],
        },
      });
      const onSelect = vi.fn();
      render(<FileTree space="private" device="Laptop" selected={new Set()} onSelect={onSelect} />);
      expect(screen.getByRole('checkbox', { name: 'Select Plans' })).toBeInTheDocument();
      expect(screen.getByRole('checkbox', { name: 'Select tax.pdf' })).toBeInTheDocument();
      expect(screen.queryByRole('checkbox', { name: 'Select EmptyShare' })).toBeNull();
      await openPlans();
      expect(screen.getByRole('checkbox', { name: 'Select notes.md' })).toBeInTheDocument();
      expect(screen.getByRole('checkbox', { name: 'Select far.md' })).toBeInTheDocument();
      expect(screen.queryByRole('checkbox', { name: 'Select drafts' })).toBeNull();
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select Plans' }));
      expect(onSelect).toHaveBeenCalledWith(['Plans/notes.md', 'Plans/far.md'], true);
    });

    it('enforces checkbox enablement rules and reports disabled reasons', async () => {
      useSharesStore.setState({
        units: [plans, tax, gammaOnlyUnit],
        files: {
          U1: [remote],
          U2: [sf('T1', 'tax.pdf', ['me', 'pc'])],
          U4: [sf('G1', 'secret.txt', ['me'])],
        },
      });
      const onSelect = vi.fn();
      const onDisabledPick = vi.fn();
      const { rerender } = render(
        <FileTree
          space="private"
          threadSpace="private"
          device="Laptop"
          chatNode="pc"
          selected={new Set()}
          onSelect={onSelect}
          onDisabledPick={onDisabledPick}
        />,
      );
      // Unshared Private file is disabled on a remote chat
      const mineCb = screen.getByRole('checkbox', { name: 'Select mine.md' });
      expect(mineCb).toHaveAttribute('aria-disabled', 'true');
      await userEvent.click(mineCb);
      expect(onSelect).not.toHaveBeenCalled();
      expect(onDisabledPick).toHaveBeenLastCalledWith('mine.md is not shared with Pc');

      // Shared folder where chat device (Pc) is NOT a member is disabled
      const gammaCb = screen.getByRole('checkbox', { name: 'Select GammaOnly' });
      expect(gammaCb).toHaveAttribute('aria-disabled', 'true');
      await userEvent.click(gammaCb);
      expect(onDisabledPick).toHaveBeenLastCalledWith('GammaOnly is not shared with Pc');

      // Shared folder where chat device (Pc) IS a member is enabled (even if far.md is not on Pc? Here far.md is on Pc; test not-on-Pc too)
      const plansCb = screen.getByRole('checkbox', { name: 'Select Plans' });
      expect(plansCb).not.toHaveAttribute('aria-disabled');
      await userEvent.click(plansCb);
      expect(onSelect).toHaveBeenCalledWith(['Plans/far.md'], true);

      // When tab space differs from chat space, all checkboxes are disabled
      rerender(
        <FileTree
          space="private"
          threadSpace="public"
          device="Laptop"
          chatNode={null}
          selected={new Set()}
          onSelect={onSelect}
          onDisabledPick={onDisabledPick}
        />,
      );
      const localCb = screen.getByRole('checkbox', { name: 'Select tax.pdf' });
      expect(localCb).toHaveAttribute('aria-disabled', 'true');
      await userEvent.click(localCb);
      expect(onDisabledPick).toHaveBeenLastCalledWith('Open a private chat to attach');
    });

    it('menu Attach to chat follows the same rules as checkboxes for shared and unshared Private files', async () => {
      useSharesStore.setState({
        units: [plans, tax, gammaOnlyUnit],
        files: {
          U1: [alone], // only on 'me', not yet on 'pc', though 'pc' is a member
          U2: [sf('T1', 'tax.pdf', ['me', 'pc'])],
          U4: [sf('G1', 'secret.txt', ['me'])],
        },
      });
      const onAttach = vi.fn();
      render(<FileTree space="private" threadSpace="private" device="Laptop" chatNode="pc" onAttach={onAttach} />);
      // Unshared Private file when chat runs on Pc: no Attach to chat
      expect(within(menuOf('mine.md')).queryByRole('menuitem', { name: 'Attach to chat' })).toBeNull();
      // Shared file in unit where Pc is not a member: no Attach to chat
      await userEvent.click(screen.getByText('GammaOnly'));
      expect(within(menuOf('secret.txt')).queryByRole('menuitem', { name: 'Attach to chat' })).toBeNull();
      // Shared file in unit where Pc IS a member (even when Pc does not hold it yet): Attach to chat IS offered
      await openPlans();
      await userEvent.click(within(menuOf('solo.md')).getByRole('menuitem', { name: 'Attach to chat' }));
      expect(onAttach).toHaveBeenCalledWith(expect.objectContaining({ path: 'Plans/solo.md' }));
    });
  });
});
