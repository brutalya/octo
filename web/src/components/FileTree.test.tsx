import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { FileTree } from './FileTree';
import { useFilesStore } from '../stores/files';
import { useNodesStore } from '../stores/nodes';
import { useTransfersStore } from '../stores/transfers';
import type { TransferView } from '../api/transfers';

const renameEverywhere = vi.fn(async () => {});
const removeEverywhere = vi.fn(async () => true);
const getHere = vi.fn(async () => 1);
const mkdir = vi.fn(async () => {});
const open = vi.fn(async () => {});

beforeEach(() => {
  vi.clearAllMocks();
  useFilesStore.setState({
    entries: {
      private: [],
      public: [
        { path: 'docs', kind: 'dir', size: 0, modified: 1 },
        { path: 'docs/a.md', kind: 'file', size: 3, modified: 1 },
        { path: 'top.txt', kind: 'file', size: 1, modified: 1 },
      ],
    },
    others: { private: [], public: [] },
    otherApps: { private: false, public: false },
    renameEverywhere, removeEverywhere, getHere, mkdir, open,
  });
  useTransfersStore.setState({ list: [], uploads: [], batch: [], free: { public: null, private: null } });
});

/** Through the question the open menu asks. */
const deleteEverywhere = async () => {
  await userEvent.click(screen.getByRole('menuitem', { name: 'Delete everywhere...' }));
  expect(removeEverywhere).not.toHaveBeenCalled();
  await userEvent.click(await screen.findByRole('menuitem', { name: 'Delete everywhere' }));
};

describe('FileTree', () => {
  it('folders start collapsed and toggle on click', async () => {
    render(<FileTree space="public" />);
    expect(screen.getByText('top.txt')).toBeInTheDocument();
    expect(screen.queryByText('a.md')).toBeNull();
    await userEvent.click(screen.getByText('docs'));
    expect(screen.getByText('a.md')).toBeInTheDocument();
    await userEvent.click(screen.getByText('docs'));
    expect(screen.queryByText('a.md')).toBeNull();
  });

  it('click on a file opens preview', async () => {
    render(<FileTree space="public" />);
    await userEvent.click(screen.getByText('top.txt'));
    expect(open).toHaveBeenCalledWith('public', 'top.txt');
  });

  it('offers Open with for a file that is here, where other apps may open it', async () => {
    const openInApp = vi.fn(async () => {});
    const held = { path: 'far.txt', kind: 'file' as const, size: 1, modified: 1 };
    useFilesStore.setState({ openInApp, others: { private: [], public: [{ id: 'n2', name: 'PC', entries: [held] }] } });
    render(<FileTree space="public" />);
    fireEvent.contextMenu(screen.getByText('top.txt'));
    expect(screen.queryByRole('menuitem', { name: 'Open with' })).toBeNull();
    act(() => useFilesStore.setState({ otherApps: { public: true, private: false } }));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Open with' }));
    expect(openInApp).toHaveBeenCalledWith('public', 'top.txt');
    fireEvent.contextMenu(screen.getByText('far.txt'));
    expect(screen.getByRole('menuitem', { name: /^Get on/ })).toBeInTheDocument();
    expect(screen.queryByRole('menuitem', { name: 'Open with' })).toBeNull();
  });

  it('context menu deletes', async () => {
    render(<FileTree space="public" />);
    fireEvent.contextMenu(screen.getByText('top.txt'));
    await deleteEverywhere();
    expect(removeEverywhere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'top.txt', here: true, on: [] }));
  });

  it('context menu renames inline', async () => {
    render(<FileTree space="public" />);
    fireEvent.contextMenu(screen.getByText('top.txt'));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
    const input = screen.getByRole('textbox');
    await userEvent.clear(input);
    await userEvent.type(input, 'next.txt{Enter}');
    expect(renameEverywhere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'top.txt' }), 'next.txt');
  });

  it('renaming a nested file keeps its directory', async () => {
    render(<FileTree space="public" />);
    await userEvent.click(screen.getByText('docs'));
    fireEvent.contextMenu(screen.getByText('a.md'));
    await userEvent.click(screen.getByRole('menuitem', { name: 'Rename' }));
    const input = screen.getByRole('textbox');
    await userEvent.clear(input);
    await userEvent.type(input, 'b.md{Enter}');
    expect(renameEverywhere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'docs/a.md' }), 'docs/b.md');
  });

  it('new folder inside a directory', async () => {
    render(<FileTree space="public" />);
    fireEvent.contextMenu(screen.getByText('docs'));
    await userEvent.click(screen.getByRole('menuitem', { name: 'New folder' }));
    await userEvent.type(screen.getByRole('textbox'), 'sub{Enter}');
    expect(mkdir).toHaveBeenCalledWith('public', 'docs/sub');
  });

  it('files are draggable carrying space and path', () => {
    render(<FileTree space="public" />);
    const set = vi.fn();
    fireEvent.dragStart(screen.getByText('top.txt'), { dataTransfer: { setData: set } });
    expect(set).toHaveBeenCalledWith('application/x-octo-file', JSON.stringify({ space: 'public', path: 'top.txt' }));
  });

  it('NameInput reports done once even when Enter is followed by blur', async () => {
    render(<FileTree space="public" newRoot onNewRootDone={() => {}} />);
    const input = screen.getByRole('textbox');
    await userEvent.type(input, 'x{Enter}');
    fireEvent.blur(input);
    expect(mkdir).toHaveBeenCalledTimes(1);
  });

  it('Actions button opens the menu without toggling; Enter toggles a folder', async () => {
    render(<FileTree space="public" />);
    await userEvent.click(screen.getAllByRole('button', { name: 'Actions' })[0]);
    expect(screen.getByRole('menuitem', { name: 'Rename' })).toBeInTheDocument();
    expect(screen.queryByText('a.md')).toBeNull();
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('menu')).toBeNull();
    const dir = screen.getByRole('button', { name: /docs/, expanded: false });
    dir.focus();
    await userEvent.keyboard('{Enter}');
    expect(screen.getByText('a.md')).toBeInTheDocument();
  });

  it('row actions button shows on hover on desktop, not only on phones', () => {
    render(<FileTree space="public" />);
    const btn = screen.getAllByRole('button', { name: 'Actions' })[0];
    expect(btn.className).toMatch(/group-hover:flex/);
  });

  describe('across devices', () => {
    const fromLinux = () =>
      useFilesStore.setState({
        others: {
          private: [],
          public: [{ id: 'lin', name: 'linux', entries: [
            { path: 'docs/a.md', kind: 'file', size: 3, modified: 1 },
            { path: 'report.pdf', kind: 'file', size: 2048, modified: 1 },
          ] }],
        },
      });

    it('a file only on another device is marked with that device and offers Get here', async () => {
      console.log('[Step 1/3] pc is open; linux also has report.pdf');
      fromLinux();
      render(<FileTree space="public" device="pc" />);
      console.log('[Step 2/3] the row names linux; clicking it opens its menu instead of a preview');
      const row = screen.getByRole('button', { name: /report\.pdf/ });
      expect(row).toHaveTextContent('linux');
      expect(screen.getAllByRole('img', { name: 'Only on other devices' })).toHaveLength(1);
      await userEvent.click(screen.getByText('report.pdf'));
      expect(open).not.toHaveBeenCalled();
      expect(screen.getByRole('menu')).toHaveTextContent('not on pc');
      console.log('[Step 3/3] Get on pc copies it here');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Get on pc' }));
      expect(getHere).toHaveBeenCalledWith('public', [expect.objectContaining({ path: 'report.pdf', on: [{ id: 'lin', name: 'linux' }] })]);
    });

    it('a file on several devices is deleted on all of them', async () => {
      fromLinux();
      render(<FileTree space="public" device="pc" />);
      await userEvent.click(screen.getByText('docs'));
      fireEvent.contextMenu(screen.getByText('a.md'));
      await deleteEverywhere();
      expect(removeEverywhere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'docs/a.md', here: true, on: [{ id: 'lin', name: 'linux' }] }));
    });

    it('the space menu gets everything missing here', async () => {
      fromLinux();
      render(<FileTree space="public" device="pc" />);
      await userEvent.click(screen.getByRole('button', { name: 'Public actions' }));
      expect(screen.getByRole('menu')).toHaveTextContent('3 files · 1 not on pc');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Get all on pc' }));
      expect(getHere).toHaveBeenCalledWith('public', [expect.objectContaining({ path: 'report.pdf' })]);
    });
  });

  describe('picking', () => {
    it('a folder checkbox picks the files inside; the root picks all', async () => {
      const onSelect = vi.fn();
      render(<FileTree space="public" selected={new Set(['docs/a.md'])} onSelect={onSelect} />);
      expect(screen.getByRole('checkbox', { name: 'Select docs' })).toBeChecked();
      const all = screen.getByRole('checkbox', { name: 'Select all in Public' }) as HTMLInputElement;
      expect(all.indeterminate).toBe(true);
      await userEvent.click(all);
      expect(onSelect).toHaveBeenCalledWith(['docs/a.md', 'top.txt'], true);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select docs' }));
      expect(onSelect).toHaveBeenLastCalledWith(['docs/a.md'], false);
    });

    it('Attach to chat is offered when a chat can take the file', async () => {
      const onAttach = vi.fn();
      render(<FileTree space="public" onAttach={onAttach} />);
      fireEvent.contextMenu(screen.getByText('top.txt'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Attach to chat' }));
      expect(onAttach).toHaveBeenCalledWith(expect.objectContaining({ path: 'top.txt' }));
    });

    it('Attach to chat is offered for a Public file held only by another device when chat runs on Beta (B8)', async () => {
      useFilesStore.setState({
        others: {
          private: [],
          public: [{ id: 'gamma', name: 'Gamma', entries: [{ path: 'gamma-only.txt', kind: 'file', size: 4, modified: 1 }] }],
        },
      });
      const onAttach = vi.fn();
      render(<FileTree space="public" threadSpace="public" chatNode="beta" onAttach={onAttach} />);
      fireEvent.contextMenu(screen.getByText('gamma-only.txt'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Attach to chat' }));
      expect(onAttach).toHaveBeenCalledWith(expect.objectContaining({ path: 'gamma-only.txt' }));
    });

    it('Upload here opens the file chooser from the click itself, then uploads into that folder', async () => {
      const upload = vi.fn(async () => []);
      useFilesStore.setState({ upload });
      const click = vi.spyOn(HTMLInputElement.prototype, 'click');
      try {
        render(<FileTree space="public" />);
        await userEvent.click(screen.getByText('docs'));
        fireEvent.contextMenu(screen.getByText('a.md'));
        expect(screen.queryByRole('menuitem', { name: 'Upload here' })).toBeNull();
        fireEvent.contextMenu(screen.getByText('docs'));
        await userEvent.click(screen.getByRole('menuitem', { name: 'Upload here' }));
        const chooser = screen.getByLabelText('Upload to folder');
        expect(click.mock.contexts).toContain(chooser);
        expect(screen.queryByRole('menuitem', { name: 'Upload here' })).toBeNull();
        const f = new File(['x'], 'x.txt');
        await userEvent.upload(chooser, f);
        expect(upload).toHaveBeenCalledWith('public', 'docs', [f]);
      } finally {
        click.mockRestore();
      }
    });

    it('Upload here uploads into that folder', async () => {
      const upload = vi.fn(async () => []);
      useFilesStore.setState({ upload });
      render(<FileTree space="public" />);
      fireEvent.contextMenu(screen.getByText('docs'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Upload here' }));
      const f = new File(['x'], 'x.txt');
      await userEvent.upload(screen.getByLabelText('Upload to folder'), f);
      expect(upload).toHaveBeenCalledWith('public', 'docs', [f]);
    });
  });

  describe('moving', () => {
    it('Move to folder lists the other folders and moves there on every device', async () => {
      const moveToPrivate = vi.fn(async () => {});
      useFilesStore.setState({ moveToPrivate });
      render(<FileTree space="public" device="pc" />);
      fireEvent.contextMenu(screen.getByText('top.txt'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Move to folder' }));
      // its own folder (the top) is not offered
      expect(screen.queryByRole('menuitem', { name: 'Public' })).toBeNull();
      await userEvent.click(screen.getByRole('menuitem', { name: 'docs' }));
      expect(renameEverywhere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'top.txt' }), 'docs/top.txt');
    });

    it('a folder is never offered as a place inside itself', async () => {
      render(<FileTree space="public" device="pc" />);
      await userEvent.click(screen.getByText('docs'));
      fireEvent.contextMenu(screen.getByText('a.md'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Move to folder' }));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Public' }));
      expect(renameEverywhere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'docs/a.md' }), 'a.md');
      fireEvent.contextMenu(screen.getByText('docs'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Move to folder' }));
      expect(screen.queryByRole('menuitem', { name: 'docs' })).toBeNull();
    });

    it('Move to Private is offered for Public files only', async () => {
      const moveToPrivate = vi.fn(async () => {});
      useFilesStore.setState({ moveToPrivate });
      const { unmount } = render(<FileTree space="public" />);
      fireEvent.contextMenu(screen.getByText('top.txt'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Move to Private' }));
      expect(moveToPrivate).toHaveBeenCalledWith(expect.objectContaining({ path: 'top.txt' }));
      unmount();
      useFilesStore.setState({ entries: { public: [], private: [{ path: 's.md', kind: 'file', size: 1, modified: 1 }] } });
      render(<FileTree space="private" />);
      fireEvent.contextMenu(screen.getByText('s.md'));
      expect(screen.queryByRole('menuitem', { name: 'Move to Private' })).toBeNull();
    });
  });

  it('the space menu switches auto-sync when this device offers it', async () => {
    const toggle = vi.fn();
    render(<FileTree space="public" device="pc" autoSync={{ on: false, toggle }} />);
    expect(screen.getByText('Auto-sync off')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Public actions' }));
    const sw = screen.getByRole('menuitemcheckbox', { name: 'Auto-sync Public' });
    expect(sw).toHaveAttribute('aria-checked', 'false');
    await userEvent.click(sw);
    expect(toggle).toHaveBeenCalled();
  });

  describe('devices that have not answered', () => {
    const remote = (stale?: 'connecting' | 'offline') => ({
      id: 'lin',
      name: 'linux',
      stale,
      entries: [{ path: 'design/b.png', kind: 'file' as const, size: 4, modified: 1 }],
    });
    const showRemote = (stale?: 'connecting' | 'offline') =>
      useFilesStore.setState({ others: { private: [], public: [remote(stale)] } });

    it('its cached files are dimmed with a connecting marker', async () => {
      showRemote('connecting');
      render(<FileTree space="public" />);
      await userEvent.click(screen.getByText('design'));
      expect(screen.getByRole('img', { name: 'Connecting' })).toBeInTheDocument();
      expect(screen.getByText('b.png').closest('div')).toHaveClass('opacity-60');
      expect(screen.queryByText(/unreachable/)).toBeNull();
    });

    it('an offline device being tried counts as connecting', async () => {
      showRemote('offline');
      useNodesStore.setState({ trying: ['lin'] });
      render(<FileTree space="public" />);
      await userEvent.click(screen.getByText('design'));
      expect(screen.getByRole('img', { name: 'Connecting' })).toBeInTheDocument();
      await userEvent.click(screen.getByText('b.png'));
      expect(screen.getByRole('status')).toHaveTextContent('Connecting to linux');
      act(() => useNodesStore.setState({ trying: [] }));
      expect(screen.getByRole('img', { name: 'Offline' })).toBeInTheDocument();
    });

    it('a confirmed device shows the plain cloud marker', async () => {
      showRemote(undefined);
      render(<FileTree space="public" />);
      await userEvent.click(screen.getByText('design'));
      expect(screen.getByRole('img', { name: 'Only on other devices' })).toBeInTheDocument();
      expect(screen.queryByRole('img', { name: 'Connecting' })).toBeNull();
    });

    it('using a file that only a connecting device has says so instead of acting', async () => {
      showRemote('connecting');
      render(<FileTree space="public" />);
      await userEvent.click(screen.getByText('design'));
      await userEvent.click(screen.getByText('b.png'));
      expect(open).not.toHaveBeenCalled();
      expect(screen.getByRole('status')).toHaveTextContent('Connecting to linux');
      expect(screen.queryByRole('menu')).toBeNull();
    });

    it('a file only on an offline device names it when clicked', async () => {
      console.log('[Step 1/2] linux was indexed before and is offline now');
      showRemote('offline');
      render(<FileTree space="public" device="pc" />);
      await userEvent.click(screen.getByText('design'));
      expect(screen.getByRole('img', { name: 'Offline' })).toBeInTheDocument();
      console.log('[Step 2/2] clicking the row explains why nothing opens');
      await userEvent.click(screen.getByText('b.png'));
      expect(screen.getByRole('status')).toHaveTextContent('linux is offline');
      expect(getHere).not.toHaveBeenCalled();
    });

    it('the context menu of such a file answers each action with the same message', async () => {
      showRemote('offline');
      render(<FileTree space="public" device="pc" />);
      await userEvent.click(screen.getByText('design'));
      for (const name of ['Rename', 'Delete', 'Move to folder']) {
        fireEvent.contextMenu(screen.getByText('b.png'));
        const item = screen.getByRole('menuitem', { name: new RegExp(name) });
        expect(item).toBeEnabled();
        await userEvent.click(item);
        expect(screen.getByRole('status')).toHaveTextContent('linux is offline');
      }
      expect(removeEverywhere).not.toHaveBeenCalled();
    });

    it('a file also on a live device can still be fetched; a delete would miss the offline copy', async () => {
      useFilesStore.setState({
        others: {
          private: [],
          public: [remote('offline'), { id: 'pc', name: 'pc', entries: remote().entries }],
        },
      });
      render(<FileTree space="public" device="me" />);
      await userEvent.click(screen.getByText('design'));
      await userEvent.click(screen.getByText('b.png'));
      await userEvent.click(screen.getByRole('menuitem', { name: /Get on/ }));
      expect(getHere).toHaveBeenCalled();
      fireEvent.contextMenu(screen.getByText('b.png'));
      await userEvent.click(screen.getByRole('menuitem', { name: /Delete/ }));
      expect(removeEverywhere).not.toHaveBeenCalled();
      expect(screen.getByRole('status')).toHaveTextContent('linux is offline');
    });
  });

  describe('Public across the devices', () => {
    const node = (node_id: string, name: string, o: object = {}) => ({ node_id, name, is_self: false, online: true, trust: 'full' as const, agents: true, ...o });
    const line = (o: object) => ({ path: 'n.md', kind: 'file' as const, size: 3, modified: 1, version: 'f:1:me', here: true, on: ['me', 'home'], ...o });
    const removeHere = vi.fn(async (): Promise<number | null> => 0);
    const answers: Record<string, unknown> = {};
    const show = (...lines: object[]) => {
      useFilesStore.setState({ entries: { private: [], public: lines.map(line) }, removeHere });
      render(<FileTree space="public" device="laptop" />);
    };
    const menu = (name: string) => fireEvent.contextMenu(screen.getByText(name));
    const items = () => screen.getAllByRole('menuitem').map((i) => i.textContent);
    beforeEach(() => {
      useNodesStore.setState({ nodes: [node('me', 'laptop', { is_self: true }), node('home', 'home-server'), node('phone', 'phone', { online: false })], trying: [] });
      answers['/api/public/period'] = { days: 30 };
      vi.stubGlobal('fetch', vi.fn(async (u: string) => new Response(JSON.stringify(answers[u] ?? {}), { status: u in answers ? 200 : 404 })));
    });
    afterEach(() => {
      vi.unstubAllGlobals();
      useNodesStore.setState({ nodes: [], trying: [] });
    });

    it('a file that is here, and one that is elsewhere', () => {
      show({}, { path: 'far.md', here: false, on: ['home'] }, { path: 'away.md', here: false, on: ['phone'] });
      menu('n.md');
      expect(screen.getByRole('menu')).toHaveTextContent('on laptop and home-server');
      expect(items()).toEqual(['Rename', 'Move to folder', 'Move to Private', 'Previous versions', 'Remove from laptop', 'Delete everywhere...']);
      menu('far.md');
      expect(items()).toEqual(['Get on laptop', 'Rename', 'Move to folder', 'Move to Private', 'Previous versions', 'Delete everywhere...']);
      expect(screen.getByRole('button', { name: /away\.md/ })).toHaveTextContent('phone');
      expect(screen.getByRole('img', { name: 'Offline' })).toBeInTheDocument();
    });

    it('an offline holder does not stand in the way of a delete: it follows once it is back', async () => {
      show({ on: ['me', 'phone'] });
      menu('n.md');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Delete everywhere...' }));
      expect(await screen.findByText('Deletes n.md on every device. You can restore it for 30 days.')).toBeInTheDocument();
      await userEvent.click(screen.getByRole('menuitem', { name: 'Cancel' }));
      expect(items()).toContain('Rename');
      await deleteEverywhere();
      expect(removeEverywhere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'n.md', version: 'f:1:me' }));
    });

    it('says so when it cannot be restored', async () => {
      answers['/api/public/period'] = { days: 0 };
      show({});
      menu('n.md');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Delete everywhere...' }));
      expect(await screen.findByText('Deletes n.md on every device. It cannot be restored.')).toBeInTheDocument();
    });

    it('the last copy that can be reached stays, and it says why', async () => {
      removeHere.mockResolvedValueOnce(1);
      show({ on: ['me'] });
      menu('n.md');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Remove from laptop' }));
      expect(removeHere).toHaveBeenCalledWith('public', expect.objectContaining({ path: 'n.md' }));
      expect(await screen.findByRole('status')).toHaveTextContent('n.md stays: no other device that is on has it');
    });

    it('a folder that is only elsewhere names the devices that have its files', () => {
      show(
        { path: 'd', kind: 'dir', version: null, here: false, on: [] },
        { path: 'd/e', kind: 'dir', version: null, here: false, on: [] },
        { path: 'd/e/x', here: false, on: ['home'] },
        { path: 'd/y', here: false, on: ['home', 'phone'] },
      );
      expect(screen.getByRole('button', { name: /^d/ })).toHaveTextContent('dhome-server, phone');
    });

    it('a folder is removed here only if something of it is here', () => {
      show({ path: 'd', kind: 'dir', version: null, on: [] }, { path: 'd/x', here: false, on: ['home'] });
      menu('d');
      expect(items()).not.toContain('Remove from laptop');
      expect(items()).toContain('Delete everywhere...');
    });

    it('a file of which only an earlier version is left offers that', async () => {
      show({ here: false, on: [] });
      const row = screen.getByRole('button', { name: /n\.md/ });
      expect(row).toHaveTextContent('on no device');
      await userEvent.click(row);
      expect(items()).toEqual(['Rename', 'Move to folder', 'Previous versions', 'Delete everywhere...']);
    });

    it('its menu opens the deleted files, a file its versions', async () => {
      answers['/api/spaces/public/deleted'] = [];
      answers['/api/spaces/public/versions?path=n.md'] = [{ version: 'f:1:me', size: 3, made_at: 1, device: 'laptop', left: null, available: true, only_on: [] }];
      show({});
      await userEvent.click(screen.getByRole('button', { name: 'Public actions' }));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Recently deleted' }));
      expect(await screen.findByText('Nothing deleted')).toBeInTheDocument();
      await userEvent.click(screen.getByRole('button', { name: 'Close' }));
      menu('n.md');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Previous versions' }));
      expect(await screen.findByRole('dialog', { name: 'Versions of n.md' })).toHaveTextContent('Current');
    });

    it('Private has the same menus, without Move to Private', async () => {
      answers['/api/spaces/private/deleted'] = [];
      answers['/api/spaces/private/versions?path=n.md'] = [{ version: 'f:1:me', size: 3, made_at: 1, device: 'laptop', left: null, available: true, only_on: [] }];
      useFilesStore.setState({ entries: { public: [], private: [line({}), line({ path: 'far.md', here: false, on: ['home'] })] }, removeHere });
      render(<FileTree space="private" device="laptop" />);
      menu('far.md');
      expect(items()).toEqual(['Get on laptop', 'Rename', 'Move to folder', 'Previous versions', 'Delete everywhere...']);
      menu('n.md');
      expect(items()).toEqual(['Rename', 'Move to folder', 'Previous versions', 'Remove from laptop', 'Delete everywhere...']);
      await userEvent.click(screen.getByRole('menuitem', { name: 'Remove from laptop' }));
      expect(removeHere).toHaveBeenCalledWith('private', expect.objectContaining({ path: 'n.md' }));
      menu('n.md');
      await deleteEverywhere();
      expect(removeEverywhere).toHaveBeenCalledWith('private', expect.objectContaining({ path: 'n.md', version: 'f:1:me' }));
      menu('n.md');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Previous versions' }));
      expect(await screen.findByRole('dialog', { name: 'Versions of n.md' })).toHaveTextContent('Current');
      await userEvent.click(screen.getByRole('button', { name: 'Close' }));
      await userEvent.click(screen.getByRole('button', { name: 'Private actions' }));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Recently deleted' }));
      expect(await screen.findByText('Nothing deleted')).toBeInTheDocument();
    });

    it('a Private file goes to a chat only on a device with Private access', () => {
      useNodesStore.setState({ nodes: [node('me', 'laptop', { is_self: true }), node('home', 'home-server', { private: 'full' }), node('vps', 'vps', { private: 'stores' })] });
      useFilesStore.setState({ entries: { public: [], private: [line({})] } });
      const tree = (chatNode: string | null) => <FileTree space="private" threadSpace="private" device="laptop" chatNode={chatNode} selected={new Set()} onSelect={() => {}} onAttach={() => {}} />;
      const { rerender } = render(tree('home'));
      const box = () => screen.getByRole('checkbox', { name: 'Select n.md' });
      expect(box()).not.toHaveAttribute('aria-disabled', 'true');
      rerender(tree('vps'));
      expect(box()).toHaveAttribute('aria-disabled', 'true');
      menu('n.md');
      expect(items()).not.toContain('Attach to chat');
    });
  });

  describe('transfers', () => {
    const MB = 1024 * 1024;
    const GB = 1024 * MB;
    const linux = (files: { path: string; size: number }[]) =>
      useFilesStore.setState({
        others: {
          private: [],
          public: [{ id: 'lin', name: 'linux', entries: files.map((f) => ({ ...f, kind: 'file' as const, modified: 1 })) }],
        },
      });
    const pull = (o: Partial<TransferView>): TransferView => ({
      id: 't1', space: 'public', path: 'big.bin', to_space: 'public', to_path: 'big.bin',
      from: 'lin', from_name: 'linux', bytes_done: 0, total: 0, state: 'running', ...o,
    });

    it('a file on its way here shows its progress in its row instead of where it is', () => {
      linux([{ path: 'big.bin', size: 61 * MB }]);
      useTransfersStore.setState({ list: [pull({ bytes_done: 12.4 * MB, total: 61 * MB })] });
      render(<FileTree space="public" device="pc" />);
      const row = screen.getByText('big.bin').closest('li') as HTMLElement;
      expect(row).toHaveTextContent('12.4 / 61.0 MB · 20%');
      expect(row).not.toHaveTextContent('linux');
      expect(screen.getByRole('progressbar')).toHaveAttribute('aria-valuenow', '20');
    });

    it('a file moving to Private shows it in its Public row; a failed one offers Retry', async () => {
      const retry = vi.fn(async () => {});
      useTransfersStore.setState({
        retry,
        list: [pull({ path: 'top.txt', to_space: 'private', to_path: 'top.txt', state: 'failed', bytes_done: 140 * MB, total: 380 * MB, reason: 'saving failed' })],
      });
      render(<FileTree space="public" device="pc" />);
      expect(screen.getByText('Failed at 140 / 380 MB: saving failed')).toBeInTheDocument();
      await userEvent.click(screen.getByRole('button', { name: 'Retry' }));
      expect(retry).toHaveBeenCalledWith('t1');
    });

    it('deleting a file clears its failed transfer', async () => {
      const forget = vi.fn(async () => {});
      useTransfersStore.setState({
        forget,
        list: [pull({ path: 'top.txt', to_path: 'top.txt', state: 'failed', reason: 'x' })],
      });
      render(<FileTree space="public" device="pc" />);
      fireEvent.contextMenu(screen.getByText('top.txt'));
      await deleteEverywhere();
      expect(removeEverywhere).toHaveBeenCalled();
      await vi.waitFor(() => expect(forget).toHaveBeenCalledWith('public', 'top.txt'));
    });

    it('a delete that failed keeps its failed transfer', async () => {
      // The holder was offline: nothing was deleted, so the failure and its Retry stay.
      removeEverywhere.mockResolvedValueOnce(false);
      const forget = vi.fn(async () => {});
      useTransfersStore.setState({
        forget,
        list: [pull({ path: 'top.txt', to_path: 'top.txt', state: 'failed', reason: 'x' })],
      });
      render(<FileTree space="public" device="pc" />);
      fireEvent.contextMenu(screen.getByText('top.txt'));
      await deleteEverywhere();
      await vi.waitFor(() => expect(removeEverywhere).toHaveBeenCalled());
      await new Promise((r) => setTimeout(r, 20));
      expect(forget).not.toHaveBeenCalled();
    });

    it('a retried file shows the new pull, not the old failure', () => {
      linux([{ path: 'big.bin', size: 61 * MB }]);
      useTransfersStore.setState({
        list: [
          pull({ state: 'failed', reason: 'linux went offline', total: 61 * MB }),
          pull({ id: 't2', bytes_done: 12.4 * MB, total: 61 * MB }),
        ],
      });
      render(<FileTree space="public" device="pc" />);
      const row = screen.getByText('big.bin').closest('li') as HTMLElement;
      expect(row).toHaveTextContent('12.4 / 61.0 MB · 20%');
      expect(row).not.toHaveTextContent('Failed');
    });

    it('a Get of several files asks first, with their size and the free space here', async () => {
      linux([{ path: 'a.bin', size: 1.2 * GB }, { path: 'b.bin', size: 1.2 * GB }]);
      useTransfersStore.setState({ free: { public: 9.8 * GB, private: null } });
      render(<FileTree space="public" device="pc" />);
      await userEvent.click(screen.getByRole('button', { name: 'Public actions' }));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Get all on pc' }));
      expect(getHere).not.toHaveBeenCalled();
      expect(screen.getByRole('menu')).toHaveTextContent('Get 2 files here?2.4 GB');
      expect(screen.getByRole('menu')).toHaveTextContent('pc has 9.8 GB free.');
      await userEvent.click(screen.getByRole('menuitem', { name: 'Get' }));
      expect(getHere).toHaveBeenCalledWith('public', [expect.objectContaining({ path: 'a.bin' }), expect.objectContaining({ path: 'b.bin' })]);
      expect(screen.queryByRole('menu')).toBeNull();
    });

    it('a Get of more than fits here is not offered', async () => {
      linux([{ path: 'big.bin', size: 3 * GB }]);
      useTransfersStore.setState({ free: { public: 1 * GB, private: null } });
      render(<FileTree space="public" device="pc" />);
      await userEvent.click(screen.getByText('big.bin'));
      await userEvent.click(screen.getByRole('menuitem', { name: 'Get on pc' }));
      expect(screen.getByRole('menu')).toHaveTextContent('Not enough space.');
      expect(screen.getByRole('menuitem', { name: 'Get' })).toBeDisabled();
      await userEvent.click(screen.getByRole('menuitem', { name: 'Cancel' }));
      expect(getHere).not.toHaveBeenCalled();
    });
  });

  describe('header', () => {
    it('is just the space name, with no device and no spinner', () => {
      render(<FileTree space="public" device="pc" />);
      expect(screen.getByRole('button', { name: 'Public' })).toBeInTheDocument();
      expect(screen.queryByText(/on pc/)).toBeNull();
      expect(screen.queryByRole('img', { name: 'Connecting' })).toBeNull();
    });

    it('shows the auto-sync state beside it', () => {
      render(<FileTree space="public" device="pc" autoSync={{ on: true, toggle: vi.fn() }} />);
      expect(screen.getByText('Auto-sync on').closest('button')).toHaveTextContent(/^Public/);
    });
  });
});
