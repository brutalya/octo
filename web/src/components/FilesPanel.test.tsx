import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, fireEvent, act } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { FilesPanel } from './FilesPanel';
import { useFilesStore } from '../stores/files';
import { useThreadsStore } from '../stores/threads';
import { TRY_MS, useNodesStore } from '../stores/nodes';
import { useAttachStore } from '../stores/attach';
import { useTransfersStore } from '../stores/transfers';
import type { FileEntry, Thread } from '../api/types';

const th = (id: string, space: Thread['space']): Thread => ({
  id, title: id, provider: 'ollama', space, approval: 'confirm', model: 'm', effort: null, cwd: null, origin: 'octo', context: null, created_at: 1, updated_at: 1,
});
const load = vi.fn(async () => {});
const upload = vi.fn(async () => [] as FileEntry[]);
const realLoadOthers = useFilesStore.getState().loadOthers;

beforeEach(() => {
  vi.clearAllMocks();
  useFilesStore.setState({ entries: { private: [], public: [] }, older: [], noSpace: { private: false, public: false }, preview: null, load, upload });
  useThreadsStore.setState({ threads: [th('a', 'public'), th('b', 'private')], activeId: 'a' });
});

describe('FilesPanel', () => {
  it('shows the transfers strip above the drop area while files move', () => {
    useTransfersStore.setState({
      batch: ['u1'],
      list: [],
      uploads: [{ id: 'u1', space: 'public', path: 'n.bin', done: 1024 * 1024, total: 2 * 1024 * 1024, state: 'running' }],
    });
    render(<FilesPanel />);
    const strip = screen.getByText('Uploading 1 of 1 · 1.0 MB / 2.0 MB');
    const drop = screen.getByText('Drop files here');
    expect(strip.compareDocumentPosition(drop) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    act(() => useTransfersStore.setState({ batch: [], uploads: [] }));
    expect(screen.queryByText(/Uploading/)).toBeNull();
  });

  it('tab follows the active thread space', () => {
    render(<FilesPanel />);
    expect(screen.getByRole('tab', { name: 'Public' })).toHaveAttribute('aria-selected', 'true');
    act(() => useThreadsStore.setState({ activeId: 'b' }));
    expect(screen.getByRole('tab', { name: 'Private' })).toHaveAttribute('aria-selected', 'true');
  });

  it('user can pick the other tab and it loads that space', async () => {
    render(<FilesPanel />);
    await userEvent.click(screen.getByRole('tab', { name: 'Private' }));
    expect(screen.getByRole('tab', { name: 'Private' })).toHaveAttribute('aria-selected', 'true');
    expect(load).toHaveBeenCalledWith('private');
  });

  it('dropping files uploads them to the active space root', () => {
    render(<FilesPanel />);
    const file = new File(['x'], 'x.txt');
    fireEvent.drop(screen.getByTestId('files-drop'), { dataTransfer: { files: [file], types: ['Files'] } });
    expect(upload).toHaveBeenCalledWith('public', '', [file]);
  });

  it('collapses', async () => {
    render(<FilesPanel />);
    await userEvent.click(screen.getByRole('button', { name: 'Collapse files' }));
    expect(screen.queryByRole('tab', { name: 'Public' })).toBeNull();
    await userEvent.click(screen.getByRole('button', { name: 'Expand files' }));
    expect(screen.getByRole('tab', { name: 'Public' })).toBeInTheDocument();
  });

  it('shows a text preview', () => {
    useFilesStore.setState({ preview: { space: 'public', path: 'a.md', text: 'hello body' } });
    render(<FilesPanel />);
    expect(screen.getByText('hello body')).toBeInTheDocument();
  });

  it('shows a long text to its end (#149)', () => {
    const text = `${'some line of a log\n'.repeat(20_000)}the end`;
    useFilesStore.setState({ preview: { space: 'public', path: 'a.log', text } });
    render(<FilesPanel />);
    expect(screen.getByRole('dialog').querySelector('pre')?.textContent === text).toBe(true);
  });

  it('shows an image preview without a text block', () => {
    useFilesStore.setState({ preview: { space: 'private', path: 'x.png', text: '', imageUrl: 'blob:abc' } });
    render(<FilesPanel />);
    expect(screen.getByRole('img', { name: 'x.png' })).toHaveAttribute('src', 'blob:abc');
  });

  it('has an upload button on desktop too', async () => {
    render(<FilesPanel />);
    const file = new File(['x'], 'x.txt');
    await userEvent.upload(screen.getByLabelText('Upload file'), file);
    expect(upload).toHaveBeenCalledWith('public', '', [file]);
    expect(screen.getByRole('button', { name: 'Upload' })).toBeInTheDocument();
  });

  it('opens the preview in a dialog that Escape closes', async () => {
    const closePreview = vi.fn();
    useFilesStore.setState({ preview: { space: 'public', path: 'docs/a.md', text: 'hello body' }, closePreview });
    render(<FilesPanel />);
    const dialog = screen.getByRole('dialog', { name: 'docs/a.md' });
    expect(dialog).toHaveTextContent('hello body');
    await userEvent.keyboard('{Escape}');
    expect(closePreview).toHaveBeenCalled();
  });

  it('a click outside the preview closes it', async () => {
    const closePreview = vi.fn();
    useFilesStore.setState({ preview: { space: 'public', path: 'a.md', text: 'x' }, closePreview });
    render(<FilesPanel />);
    await userEvent.click(screen.getByTestId('preview-backdrop'));
    expect(closePreview).toHaveBeenCalled();
  });

  describe('picking files for the chat', () => {
    const f = (path: string): FileEntry => ({ path, kind: 'file', size: 1, modified: 1 });
    const loadOthers = vi.fn(async () => {});

    beforeEach(() => {
      useAttachStore.setState({ fromFiles: [] });
      useNodesStore.setState({
        nodes: [
          { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
          { node_id: 'pc', name: 'pc', is_self: false, online: true, trust: 'full', agents: true },
          { node_id: 'off', name: 'laptop', is_self: false, online: false, trust: 'full', agents: true },
        ],
        selectedId: 'pc',
      });
    });

    it('passes every other device (never this one, whichever is open for chats) with whether it is online, and whether this list has its files', async () => {
      useFilesStore.setState({ loadOthers, older: ['off'] });
      render(<FilesPanel />);
      await vi.waitFor(() =>
        expect(loadOthers).toHaveBeenCalledWith('public', [
          { id: 'pc', name: 'pc', online: true, listed: true },
          { id: 'off', name: 'laptop', online: false, listed: false },
        ]),
      );
    });

    it('picked files go to the chat; ones only elsewhere are pulled to this node first as a transfer with progress', async () => {
      console.log('[Step 1/3] this device runs the chat; b.md is only on pc');
      useNodesStore.setState({ selectedId: null });
      useTransfersStore.setState({ list: [], uploads: [], batch: [] });
      const fetchMock = vi.fn(async (url: string) => {
        if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
        if (url === '/api/files/fetch') return new Response(JSON.stringify({ id: 'tx1' }), { status: 202 });
        if (url === '/api/transfers') {
          return new Response(
            JSON.stringify([
              {
                id: 'tx1', space: 'public', path: 'b.md', to_space: 'public', to_path: 'b.md',
                from: 'pc', from_name: 'pc', bytes_done: 1, total: 1, state: 'done',
              },
            ]),
          );
        }
        return new Response('[]');
      });
      vi.stubGlobal('fetch', fetchMock);
      useFilesStore.setState({
        loadOthers,
        entries: { private: [], public: [f('a.md')] },
        others: { private: [], public: [{ id: 'pc', name: 'pc', entries: [f('b.md')] }] },
      });
      render(<FilesPanel />);
      console.log('[Step 2/3] pick both and attach');
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select all in Public' }));
      expect(screen.getByText('2 selected')).toBeInTheDocument();
      const clearBtn = screen.getByRole('button', { name: 'Clear' });
      expect(clearBtn.textContent).toBe('');
      await userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      console.log('[Step 3/3] b.md was pulled here node-side (transfers API), both are attached, the bar is gone');
      await vi.waitFor(() =>
        expect(useAttachStore.getState().fromFiles).toEqual([
          { space: 'public', path: 'a.md' },
          { space: 'public', path: 'b.md' },
        ]),
      );
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/files/fetch',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ space: 'public', path: 'b.md', from: ['pc'], size: 1 }),
        }),
      );
      expect(fetchMock).not.toHaveBeenCalledWith('/api/files/public/fetch', expect.anything());
      expect(screen.queryByText(/selected/)).toBeNull();
      vi.unstubAllGlobals();
    });

    describe('a file larger than the chat takes (20 MB a file)', () => {
      const MB = 1024 * 1024;
      const big = (path: string, size: number): FileEntry => ({ path, kind: 'file', size, modified: 1 });
      let fetchMock: ReturnType<typeof vi.fn>;

      beforeEach(() => {
        useNodesStore.setState({ selectedId: null });
        useTransfersStore.setState({ list: [], uploads: [], batch: [] });
        fetchMock = vi.fn(async (url: string) => {
          if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
          if (url === '/api/files/fetch') return new Response(JSON.stringify({ id: 'tx1' }), { status: 202 });
          return new Response('[]');
        });
        vi.stubGlobal('fetch', fetchMock);
        useFilesStore.setState({
          loadOthers,
          entries: { private: [], public: [] },
          others: { private: [], public: [{ id: 'pc', name: 'pc', entries: [big('big.bin', 30 * MB)] }] },
        });
      });
      afterEach(() => vi.unstubAllGlobals());

      it('cannot be picked for the chat, even under 40 MB in total', async () => {
        render(<FilesPanel />);
        await userEvent.click(screen.getByRole('checkbox', { name: 'Select all in Public' }));
        expect(screen.getByText('Up to 20 MB a file')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Attach to chat' })).toBeDisabled();
      });

      it('is refused from the row menu with the same words, before anything is pulled', async () => {
        render(<FilesPanel />);
        fireEvent.contextMenu(screen.getByText('big.bin'));
        await userEvent.click(screen.getByRole('menuitem', { name: 'Attach to chat' }));
        expect(screen.getByRole('status')).toHaveTextContent('Up to 20 MB a file');
        expect(fetchMock).not.toHaveBeenCalledWith('/api/files/fetch', expect.anything());
        expect(useAttachStore.getState().fromFiles).toEqual([]);
      });
    });

    it('a file that landed here meanwhile (the pull answers 409) is attached without an error', async () => {
      useNodesStore.setState({ selectedId: null });
      useTransfersStore.setState({ list: [], uploads: [], batch: [] });
      const fetchMock = vi.fn(async (url: string) => {
        if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
        if (url === '/api/files/fetch') {
          return new Response(JSON.stringify({ error: 'already exists' }), { status: 409 });
        }
        return new Response('[]');
      });
      vi.stubGlobal('fetch', fetchMock);
      useFilesStore.setState({
        loadOthers,
        entries: { private: [], public: [] },
        others: { private: [], public: [{ id: 'pc', name: 'pc', entries: [f('b.md')] }] },
      });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select all in Public' }));
      await userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      await vi.waitFor(() =>
        expect(useAttachStore.getState().fromFiles).toEqual([{ space: 'public', path: 'b.md' }]),
      );
      expect(screen.queryByText(/already exists/)).toBeNull();
      vi.unstubAllGlobals();
    });

    it('when chat runs on another device, missing Public files are fetched on the chat node and attached with spinner', async () => {
      let release: () => void = () => {};
      const gate = new Promise<void>((r) => (release = r));
      const fetchMock = vi.fn(async (url: string) => {
        if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
        if (url === '/api/nodes/pc/files/public/fetch') {
          await gate;
          return new Response(null, { status: 204 });
        }
        return new Response('[]');
      });
      vi.stubGlobal('fetch', fetchMock);
      useFilesStore.setState({
        loadOthers,
        entries: { private: [], public: [f('a.md')] },
        others: { private: [], public: [{ id: 'pc', name: 'pc', entries: [f('b.md')] }] },
      });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select all in Public' }));
      const clickPromise = userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      await vi.waitFor(() => expect(screen.getByText('Getting 1 file on pc…')).toBeInTheDocument());
      expect(screen.getByRole('button', { name: 'Clear' })).toBeDisabled();
      expect(screen.getByRole('button', { name: 'Attach to chat' })).toBeDisabled();
      release();
      await clickPromise;
      await vi.waitFor(() =>
        expect(useAttachStore.getState().fromFiles).toEqual([
          { space: 'public', path: 'b.md' },
          { space: 'public', path: 'a.md' },
        ]),
      );
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/nodes/pc/files/public/fetch',
        expect.objectContaining({
          method: 'POST',
          body: JSON.stringify({ path: 'a.md', from: ['me'] }),
        }),
      );
      vi.unstubAllGlobals();
    });

    it('a device that has the content, perhaps under another name, is asked to put the file there', async () => {
      const fetchMock = vi.fn(async (url: string) =>
        url === '/api/settings' ? new Response(JSON.stringify({ public_sync: false, private_sync: false })) : url.endsWith('/fetch') ? new Response(null, { status: 204 }) : new Response('[]'),
      );
      vi.stubGlobal('fetch', fetchMock);
      useFilesStore.setState({
        loadOthers,
        entries: { private: [], public: [{ ...f('c.md'), here: false, on: ['pc'], version: 'v' }] },
        others: { private: [], public: [] },
      });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select all in Public' }));
      await userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      await vi.waitFor(() => expect(useAttachStore.getState().fromFiles).toEqual([{ space: 'public', path: 'c.md' }]));
      expect(fetchMock).toHaveBeenCalledWith(
        '/api/nodes/pc/files/public/fetch',
        expect.objectContaining({ body: JSON.stringify({ path: 'c.md', from: ['pc'] }) }),
      );
      vi.unstubAllGlobals();
    });

    it('when a picked file has an offline holder, shows reason line and still attaches the rest', async () => {
      const fetchMock = vi.fn(async (url: string) => {
        if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
        return new Response('[]');
      });
      vi.stubGlobal('fetch', fetchMock);
      useFilesStore.setState({
        loadOthers,
        entries: { private: [], public: [] },
        others: {
          private: [],
          public: [
            { id: 'pc', name: 'pc', entries: [f('b.md')] },
            { id: 'off', name: 'laptop', entries: [f('cold.md')], stale: 'offline' },
          ],
        },
      });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select all in Public' }));
      await userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      expect(useAttachStore.getState().fromFiles).toEqual([{ space: 'public', path: 'b.md' }]);
      expect(screen.getByRole('status')).toHaveTextContent('cold.md: laptop is offline');
      vi.unstubAllGlobals();
    });

    it('Private files of this device show disabled checkbox and reason line when chat is on another device', async () => {
      useThreadsStore.setState({ activeId: 'b' });
      useFilesStore.setState({ loadOthers, entries: { private: [f('s.md')], public: [] } });
      render(<FilesPanel />);
      const cb = screen.getByRole('checkbox', { name: 'Select s.md' });
      expect(cb).toHaveAttribute('aria-disabled', 'true');
      await userEvent.click(cb);
      expect(screen.getByRole('status')).toHaveTextContent('pc has no access to Private');
      expect(screen.queryByRole('button', { name: 'Attach to chat' })).toBeNull();
    });

    it('files of the other space show disabled checkbox and reason line instead of bar hint', async () => {
      useFilesStore.setState({ loadOthers, entries: { private: [f('s.md')], public: [] } });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('tab', { name: 'Private' }));
      const cb = screen.getByRole('checkbox', { name: 'Select s.md' });
      expect(cb).toHaveAttribute('aria-disabled', 'true');
      await userEvent.click(cb);
      expect(screen.getByText('Open a private chat to attach')).toBeInTheDocument();
      expect(screen.queryByRole('button', { name: 'Attach to chat' })).toBeNull();
    });

    it('a Private file the chat device does not have is fetched there', async () => {
      const f1 = '/api/nodes/pc/files/private/fetch';
      const fetchMock = vi.fn(async (url: string) => {
        if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
        return url === f1 ? new Response(null, { status: 204 }) : new Response('[]');
      });
      vi.stubGlobal('fetch', fetchMock);
      useThreadsStore.setState({ activeId: 'b' });
      useNodesStore.setState((s) => ({ nodes: s.nodes.map((n) => (n.node_id === 'pc' ? { ...n, private: 'full' as const } : n)) }));
      const line = { ...f('Plans/spec.txt'), version: 'f:1:me', here: true, on: ['me'] };
      useFilesStore.setState({ loadOthers, entries: { private: [f('Plans'), line].map((e, i) => (i ? e : { ...e, kind: 'dir' as const })), public: [] }, others: { private: [], public: [] } });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select Plans' }));
      await userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      expect(fetchMock).toHaveBeenCalledWith(f1, expect.objectContaining({ method: 'POST', body: JSON.stringify({ path: 'Plans/spec.txt', from: ['me'] }) }));
      expect(useAttachStore.getState().fromFiles).toEqual([{ space: 'private', path: 'Plans/spec.txt' }]);
      vi.unstubAllGlobals();
    });
  });

  it('this device offers its Public auto-sync switch', async () => {
    console.log('[Step 1/2] pc is open for chats; this device setting says off');
    useNodesStore.setState({
      nodes: [
        { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
        { node_id: 'pc', name: 'pc', is_self: false, online: true, trust: 'full', agents: true },
      ],
      selectedId: 'pc',
    });
    const f = vi.fn(async (_url: string, init?: RequestInit) =>
      new Response(JSON.stringify({ public_sync: init?.method === 'PATCH' })),
    );
    vi.stubGlobal('fetch', f);
    render(<FilesPanel />);
    expect(await screen.findByText('Auto-sync off')).toBeInTheDocument();
    console.log('[Step 2/2] switching it on saves the setting');
    await userEvent.click(screen.getByRole('button', { name: 'Public actions' }));
    await userEvent.click(screen.getByRole('menuitemcheckbox', { name: 'Auto-sync Public' }));
    expect(await screen.findByText('Auto-sync on')).toBeInTheDocument();
    const patch = f.mock.calls.find((c) => ((c as unknown[])[1] as RequestInit | undefined)?.method === 'PATCH') as unknown as [string, RequestInit];
    expect(patch[0]).toBe('/api/settings');
    expect(JSON.parse(patch[1].body as string)).toEqual({ public_sync: true });
    vi.unstubAllGlobals();
  });

  it('Private has its own switch, and says when files wait for space', async () => {
    useNodesStore.setState({ nodes: [{ node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null }], selectedId: null });
    let on = false;
    const f = vi.fn(async (url: string, init?: RequestInit) => {
      if (url !== '/api/settings') return new Response('[]');
      if (init?.method === 'PATCH') on = (JSON.parse(init.body as string) as { private_sync: boolean }).private_sync;
      return new Response(JSON.stringify({ public_sync: true, private_sync: on }));
    });
    vi.stubGlobal('fetch', f);
    render(<FilesPanel />);
    await userEvent.click(await screen.findByText('Private', { selector: 'button, button *' }));
    expect(await screen.findByText('Auto-sync off')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Private actions' }));
    await userEvent.click(screen.getByRole('menuitemcheckbox', { name: 'Auto-sync Private' }));
    expect(await screen.findByText('Auto-sync on')).toBeInTheDocument();
    const patch = f.mock.calls.find((c) => c[1]?.method === 'PATCH');
    expect(JSON.parse(patch?.[1]?.body as string)).toEqual({ private_sync: true });
    act(() => useFilesStore.setState({ noSpace: { private: true, public: false } }));
    expect(screen.getByText('No space left')).toBeInTheDocument();
    vi.unstubAllGlobals();
  });

  it('a switch that fails changes only its own space', async () => {
    useNodesStore.setState({ nodes: [{ node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null }], selectedId: null });
    let refuse = () => {};
    const f = vi.fn(async (url: string, init?: RequestInit) => {
      if (url !== '/api/settings') return new Response('[]');
      const p = init?.method === 'PATCH' ? (JSON.parse(init.body as string) as Record<string, boolean>) : {};
      if ('public_sync' in p) await new Promise<void>((_, no) => (refuse = () => no(new Error('gone'))));
      return new Response(JSON.stringify({ public_sync: false, private_sync: p.private_sync ?? false }));
    });
    vi.stubGlobal('fetch', f);
    render(<FilesPanel />);
    const flip = async (name: string) => {
      await userEvent.click(screen.getByText(name, { selector: 'button, button *' }));
      await userEvent.click(await screen.findByRole('button', { name: `${name} actions` }));
      await userEvent.click(screen.getByRole('menuitemcheckbox', { name: `Auto-sync ${name}` }));
      expect(await screen.findByText('Auto-sync on')).toBeInTheDocument();
    };
    await screen.findByText('Auto-sync off');
    await userEvent.click(screen.getByRole('button', { name: 'Public actions' }));
    await userEvent.click(screen.getByRole('menuitemcheckbox', { name: 'Auto-sync Public' }));
    await flip('Private');
    await act(async () => refuse());
    expect(screen.getByText('Auto-sync on')).toBeInTheDocument();
    vi.unstubAllGlobals();
  });

  describe('Public is one space', () => {
    const f = (path: string): FileEntry => ({ path, kind: 'file', size: 1, modified: 1 });
    const nodes = [
      { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
      { node_id: 'pc', name: 'pc', is_self: false, online: false, trust: 'full' as const, agents: true },
    ];

    it.each([null, 'pc'])('shows the same tree and header whichever device is open (%s)', (open) => {
      console.log('[Step 1/2] pc is offline but was indexed; open device = ' + open);
      useNodesStore.setState({ nodes, selectedId: open });
      useFilesStore.setState({
        loadOthers: vi.fn(async () => {}),
        entries: { private: [], public: [f('here.md')] },
        others: { private: [], public: [{ id: 'pc', name: 'pc', entries: [f('pc.md')], stale: 'offline' }] },
        links: { pc: { name: 'pc', state: 'offline' } },
      });
      render(<FilesPanel />);
      console.log('[Step 2/2] header is Public only, both files are listed, no spinner');
      expect(screen.getByRole('button', { name: 'Public' })).toBeInTheDocument();
      expect(screen.queryByText(/on phone|on pc/)).toBeNull();
      expect(screen.queryByRole('img', { name: 'Connecting' })).toBeNull();
      expect(screen.getByText('here.md')).toBeInTheDocument();
      expect(screen.getByText('pc.md')).toBeInTheDocument();
    });

    it('clicking a file of the offline device says it is offline', async () => {
      useNodesStore.setState({ nodes, selectedId: 'pc' });
      useFilesStore.setState({
        loadOthers: vi.fn(async () => {}),
        entries: { private: [], public: [] },
        others: { private: [], public: [{ id: 'pc', name: 'pc', entries: [f('pc.md')], stale: 'offline' }] },
      });
      render(<FilesPanel />);
      await userEvent.click(screen.getByText('pc.md'));
      expect(screen.getByRole('status')).toHaveTextContent('pc is offline');
    });
  });

  describe('a device paired just now (#101)', () => {
    const me = { node_id: 'me', name: 'Alpha', is_self: true, online: true, trust: null, agents: null };
    const beta = { node_id: 'beta', name: 'Beta', is_self: false, online: false, trust: 'full' as const, agents: true };
    afterEach(() => vi.unstubAllGlobals());

    it('is not left "offline" once its session is up', async () => {
      console.log('[Step 1/3] pairing confirmed: Beta is a member, its session not up yet');
      vi.stubGlobal(
        'fetch',
        vi.fn(async (url: string) => {
          if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
          if (url === '/api/nodes/beta/files/public') {
            return new Response(JSON.stringify([{ path: 'public-Beta.txt', kind: 'file', size: 9, modified: 1 }]));
          }
          return new Response('[]');
        }),
      );
      useFilesStore.setState({ loadOthers: realLoadOthers, older: ['beta'], links: {}, others: { private: [], public: [] } });
      useNodesStore.setState({ nodes: [me, beta], selectedId: null });
      render(<FilesPanel />);
      expect(await screen.findByText('Beta is offline')).toBeInTheDocument();

      console.log('[Step 2/3] the next node poll reports Beta online');
      act(() => useNodesStore.setState({ nodes: [me, { ...beta, online: true }] }));

      console.log('[Step 3/3] Beta is asked at once: its files show, the offline line goes');
      expect(await screen.findByText('public-Beta.txt', {}, { timeout: 1000 })).toBeInTheDocument();
      expect(screen.queryByText('Beta is offline')).toBeNull();
    });
  });

  describe('connecting', () => {
    const loadOthers = vi.fn(async () => {});
    beforeEach(() => {
      useNodesStore.setState({
        nodes: [
          { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null },
          { node_id: 'lin', name: 'linux', is_self: false, online: true, trust: 'full', agents: true },
        ],
        selectedId: null,
      });
      useFilesStore.setState({ loadOthers, error: null });
    });

    it('shows no error while a device is connecting', () => {
      useFilesStore.setState({ links: { lin: { name: 'linux', state: 'connecting' } } });
      render(<FilesPanel />);
      expect(screen.queryByText(/offline|unreachable/)).toBeNull();
    });

    it('names an offline device and reconnects on request, asking even a device marked offline', async () => {
      const reconnect = vi.fn();
      useNodesStore.setState({ reconnect, trying: [] });
      useFilesStore.setState({ links: { lin: { name: 'linux', state: 'offline' } } });
      render(<FilesPanel />);
      expect(screen.getByText('linux is offline')).toBeInTheDocument();
      loadOthers.mockClear();
      await userEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
      expect(reconnect).toHaveBeenCalledWith('lin');
      await vi.waitFor(() => expect(loadOthers).toHaveBeenCalledWith('public', [{ id: 'lin', name: 'linux', online: true, listed: true }]));
    });

    it('says it is connecting while the device is tried, without Reconnect', () => {
      useFilesStore.setState({ links: { lin: { name: 'linux', state: 'offline' } } });
      useNodesStore.setState({ trying: ['lin'] });
      render(<FilesPanel />);
      expect(screen.getByText('Connecting to linux')).toBeInTheDocument();
      expect(screen.queryByText(/offline/)).toBeNull();
      expect(screen.queryByRole('button', { name: 'Reconnect' })).toBeNull();
      act(() => useNodesStore.setState({ trying: [] }));
      expect(screen.getByText('linux is offline')).toBeInTheDocument();
    });

    it('the line is gone once the device answers', () => {
      useFilesStore.setState({ links: { lin: { name: 'linux', state: 'offline' } } });
      render(<FilesPanel />);
      act(() => useFilesStore.setState({ links: { lin: { name: 'linux', state: 'online' } } }));
      expect(screen.queryByText(/offline/)).toBeNull();
    });
  });

  describe('Reconnect with the real file requests', () => {
    const me = { node_id: 'me', name: 'phone', is_self: true, online: true, trust: null, agents: null };
    const lin = { node_id: 'lin', name: 'linux', is_self: false, online: true, trust: 'full' as const, agents: true, private: 'full' as const };
    const realReconnect = useNodesStore.getInitialState().reconnect;
    /** Answers of the device's file list: null = 502, otherwise a list; a promise keeps it waiting. */
    let files: () => Promise<FileEntry[] | null>;
    const asked = vi.fn();
    /** Requests kept waiting by `hang`, let go after the test. */
    let hung: (() => void)[] = [];
    const hang = () => new Promise<null>((r) => hung.push(() => r(null)));
    beforeEach(() => {
      asked.mockClear();
      files = async () => null;
      vi.stubGlobal(
        'fetch',
        vi.fn(async (url: string) => {
          if (url === '/api/settings') return new Response(JSON.stringify({ public_sync: false, private_sync: false }));
          if (url === '/api/nodes') return new Response(JSON.stringify(useNodesStore.getState().nodes));
          if (url === '/api/nodes/lin/files/public') {
            asked();
            const list = await files();
            return list ? new Response(JSON.stringify(list)) : new Response('node unreachable', { status: 502 });
          }
          return new Response('[]');
        }),
      );
      useNodesStore.setState({ nodes: [me, lin], selectedId: null, trying: [], reconnect: realReconnect });
      useFilesStore.setState({ loadOthers: realLoadOthers, older: ['lin'], links: {}, others: { private: [], public: [] }, error: null });
    });
    afterEach(async () => {
      hung.forEach((go) => go());
      hung = [];
      await act(async () => {});
      useNodesStore.setState({ nodes: [], trying: [] });
      vi.unstubAllGlobals();
    });

    it('an offline device stays named as connecting for the whole try and is not asked for files', async () => {
      useNodesStore.setState({ nodes: [me, { ...lin, online: false }] });
      render(<FilesPanel />);
      await screen.findByText('linux is offline');
      await userEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
      await act(async () => {});
      expect(screen.getByText('Connecting to linux')).toBeInTheDocument();
      expect(asked).not.toHaveBeenCalled();
      useNodesStore.setState({ nodes: [me, lin] });
      await act(() => useNodesStore.getState().load()); // ends the try
    });

    it('an online device whose files failed is asked again and shown as connecting', async () => {
      const devices = [{ id: 'lin', name: 'linux', online: true }];
      for (let i = 0; i < 3; i++) await realLoadOthers('public', devices);
      render(<FilesPanel />);
      await screen.findByText('linux is offline');
      await act(async () => {});
      asked.mockClear();
      let answer: (v: FileEntry[]) => void = () => {};
      files = () => new Promise((r) => (answer = r));
      await userEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
      expect(screen.getByText('Connecting to linux')).toBeInTheDocument();
      expect(screen.queryByText(/is offline/)).toBeNull();
      expect(asked).toHaveBeenCalledTimes(1);
      await act(async () => answer([{ path: 'x.md', kind: 'file', size: 1, modified: 1 }]));
      expect(await screen.findByText('x.md')).toBeInTheDocument();
      expect(screen.queryByText('Connecting to linux')).toBeNull();
    });

    it('a device that came back is not called offline while its files load', async () => {
      useNodesStore.setState({ nodes: [me, { ...lin, online: false }] });
      render(<FilesPanel />);
      await screen.findByText('linux is offline');
      files = hang;
      await act(async () => useNodesStore.setState({ nodes: [me, lin] }));
      expect(asked).toHaveBeenCalled();
      expect(screen.queryByText('linux is offline')).toBeNull();
      expect(screen.getByText('Connecting to linux')).toBeInTheDocument();
    });

    it('a device that is online but never answers is offline again after the try, with Reconnect', async () => {
      vi.useFakeTimers();
      try {
        const devices = [{ id: 'lin', name: 'linux', online: true }];
        for (let i = 0; i < 3; i++) await realLoadOthers('public', devices);
        render(<FilesPanel />);
        await act(() => vi.advanceTimersByTimeAsync(0));
        files = hang;
        fireEvent.click(screen.getByRole('button', { name: 'Reconnect' }));
        await act(() => vi.advanceTimersByTimeAsync(TRY_MS - 100));
        expect(screen.getByText('Connecting to linux')).toBeInTheDocument();
        await act(() => vi.advanceTimersByTimeAsync(200));
        expect(screen.getByText('linux is offline')).toBeInTheDocument();
        expect(screen.getByRole('button', { name: 'Reconnect' })).toBeInTheDocument();
      } finally {
        vi.useRealTimers();
      }
    });

    it('a try that ran out while nothing was asked does not call the device offline when it is asked again', async () => {
      vi.useFakeTimers();
      try {
        const devices = [{ id: 'lin', name: 'linux', online: true }];
        for (let i = 0; i < 3; i++) await realLoadOthers('public', devices);
        render(<FilesPanel />);
        await act(() => vi.advanceTimersByTimeAsync(0));
        fireEvent.click(screen.getByRole('button', { name: 'Reconnect' })); // one more miss
        await act(() => vi.advanceTimersByTimeAsync(100));
        fireEvent.click(screen.getByRole('tab', { name: 'Private' }));
        await act(() => vi.advanceTimersByTimeAsync(TRY_MS + 100));
        files = hang;
        fireEvent.click(screen.getByRole('tab', { name: 'Public' }));
        await act(() => vi.advanceTimersByTimeAsync(0));
        expect(screen.queryByText('linux is offline')).toBeNull();
        expect(screen.getByText('Connecting to linux')).toBeInTheDocument();
      } finally {
        vi.useRealTimers();
      }
    });

    it('Private says a device went offline even if its last Public request succeeded', async () => {
      useThreadsStore.setState({ activeId: 'b' });
      useFilesStore.setState({ links: { lin: { name: 'linux', state: 'online' } } });
      render(<FilesPanel />);
      await act(async () => {});
      act(() => useNodesStore.setState({ nodes: [me, { ...lin, online: false }] }));
      expect(screen.getByText('linux is offline')).toBeInTheDocument();
    });

    it('attaching names only the holders being tried as connecting', async () => {
      const lap = { ...lin, node_id: 'lap', name: 'laptop', online: false };
      useNodesStore.setState({ nodes: [me, { ...lin, online: false }, lap], trying: ['lin'] });
      const entries: FileEntry[] = [{ path: 'b.png', kind: 'file', size: 1, modified: 1 }];
      useFilesStore.setState({
        others: {
          private: [],
          public: [
            { id: 'lin', name: 'linux', entries, stale: 'offline' },
            { id: 'lap', name: 'laptop', entries, stale: 'offline' },
          ],
        },
      });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select b.png' }));
      await userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      expect(screen.getByRole('status').textContent).toBe('b.png: connecting to linux');
    });

    it('Private follows the device itself, not a Public request left unfinished', async () => {
      useThreadsStore.setState({ activeId: 'b' });
      useNodesStore.setState({ nodes: [me, { ...lin, online: false }] });
      useFilesStore.setState({ links: { lin: { name: 'linux', state: 'connecting', retried: true } } });
      render(<FilesPanel />);
      await act(async () => {});
      expect(screen.getByText('linux is offline')).toBeInTheDocument();
      act(() => useNodesStore.setState({ nodes: [me] })); // removed from the network
      expect(screen.queryByText('linux is offline')).toBeNull();
    });

    it('Private refreshes at the normal pace while a Public request is left unfinished', async () => {
      vi.useFakeTimers();
      try {
        useThreadsStore.setState({ activeId: 'b' });
        useFilesStore.setState({ links: { lin: { name: 'linux', state: 'connecting' } } });
        render(<FilesPanel />);
        await act(() => vi.advanceTimersByTimeAsync(0));
        load.mockClear();
        await act(() => vi.advanceTimersByTimeAsync(15_000));
        expect(load).not.toHaveBeenCalled();
      } finally {
        vi.useRealTimers();
      }
    });

    it('attaching a file of a device being tried says it is connecting', async () => {
      useNodesStore.setState({ nodes: [me, { ...lin, online: false }], trying: ['lin'] });
      useFilesStore.setState({
        others: {
          private: [],
          public: [{ id: 'lin', name: 'linux', entries: [{ path: 'b.png', kind: 'file', size: 1, modified: 1 }], stale: 'offline' }],
        },
      });
      render(<FilesPanel />);
      await userEvent.click(screen.getByRole('checkbox', { name: 'Select b.png' }));
      await userEvent.click(screen.getByRole('button', { name: 'Attach to chat' }));
      expect(screen.getByRole('status')).toHaveTextContent('b.png: connecting to linux');
    });

    it('Private does not call an online device offline because its Public files failed', async () => {
      useFilesStore.setState({ links: { lin: { name: 'linux', state: 'offline' } } });
      useThreadsStore.setState({ activeId: 'b' });
      render(<FilesPanel />);
      await act(async () => {});
      expect(screen.queryByText('linux is offline')).toBeNull();
      act(() => useNodesStore.setState({ nodes: [me, { ...lin, online: false }] }));
      expect(screen.getByText('linux is offline')).toBeInTheDocument();
    });
  });
});
