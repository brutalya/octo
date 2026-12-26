import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Files, formatSize } from './Files';
import { useFilesStore } from '../stores/files';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const idle = { state: 'idle', done: 0, total: 0, error: null };
let view: Record<string, unknown>;
let f: ReturnType<typeof vi.fn>;
const posted = (url: string): unknown => {
  const c = f.mock.calls.find((x) => x[0] === url && (x[1] as RequestInit | undefined)?.method === 'POST');
  return c ? JSON.parse(((c[1] as RequestInit).body as string) || 'null') : undefined;
};
const check = {
  display: '~/Sync',
  public_dir: '/home/u/Sync/octo/public',
  current: { files: 128, bytes: 3.1 * 1024 ** 3 },
  target: { files: 4, bytes: 100 },
};

beforeEach(() => {
  view = { public_dir: '/data/public', can_pick: false, can_open: false, status: idle };
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/api/settings/files') return json(view);
    if (url === '/api/spaces/public') return json({ available: true, no_space: false, older: [], entries: [] });
    if (url === '/api/settings/files/pick') return json({ path: '/home/u/Sync' });
    if (url === '/api/settings/files/check') return json(check);
    if (url === '/api/settings') {
      view = { ...view, ...(JSON.parse(init?.body as string) as object) };
      return json({});
    }
    if (url === '/api/settings/files/open') return json({});
    if (url === '/api/settings/files/root') {
      const b = JSON.parse(init?.body as string) as { move: boolean };
      view = { ...view, public_dir: check.public_dir, status: { ...idle, state: 'done' } };
      return json(b.move ? { state: 'moving', done: 0, total: 128, error: null } : view.status);
    }
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

describe('Files settings', () => {
  it('shows the public folder read-only and the private files note', async () => {
    render(<Files />);
    const input = await screen.findByLabelText('Public folder');
    expect(input).toHaveValue('/data/public');
    expect(input).toHaveAttribute('readonly');
    expect(screen.getByText('Seen by every device in the network and by agents in Public chats.')).toBeInTheDocument();
    expect(screen.getByText('Private files')).toBeInTheDocument();
    expect(
      screen.getByText('Encrypted inside Octo.'),
    ).toBeInTheDocument();
    // only a phone opens files in other apps
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
    // Open only where the device has a file manager
    expect(screen.queryByRole('button', { name: 'Open' })).not.toBeInTheDocument();
  });

  it('lets other apps open Private files only once it is switched on', async () => {
    view = { ...view, can_open_with: true, open_private: false };
    render(<Files />);
    const s = await screen.findByRole('switch', { name: 'Open in other apps' });
    expect(s).toHaveAttribute('aria-checked', 'false');
    expect(screen.getByText('The app you choose gets a decrypted copy.')).toBeInTheDocument();
    await userEvent.click(s);
    await waitFor(() => expect(s).toHaveAttribute('aria-checked', 'true'));
    await waitFor(() => expect(useFilesStore.getState().otherApps).toEqual({ public: true, private: true }));
    await userEvent.click(s);
    await waitFor(() => expect(useFilesStore.getState().otherApps).toEqual({ public: true, private: false }));
  });

  it('opens the folder when the device can', async () => {
    view.can_open = true;
    render(<Files />);
    await userEvent.click(await screen.findByRole('button', { name: 'Open' }));
    expect(posted('/api/settings/files/open')).toBeNull();
  });

  it('without a picker, Change makes the path editable and asks before moving', async () => {
    render(<Files />);
    const input = await screen.findByLabelText('Public folder');
    await userEvent.click(screen.getByRole('button', { name: 'Change' }));
    expect(input).not.toHaveAttribute('readonly');
    await userEvent.clear(input);
    await userEvent.type(input, '/home/u/Sync{Enter}');
    expect(posted('/api/settings/files/check')).toEqual({ path: '/home/u/Sync' });
    const d = await screen.findByRole('dialog', { name: 'Use ~/Sync?' });
    expect(
      within(d).getByText(
        'The current folder has 128 files, 3.1 GB. The new folder already has 4 files; they become Public.',
      ),
    ).toBeInTheDocument();
    expect(within(d).getByText('Name clashes are kept as "name (2)".')).toBeInTheDocument();
    const names = within(d).getAllByRole('button').map((b) => b.textContent);
    expect(names).toEqual(['Cancel', 'Leave files', 'Move files']);
    expect(within(d).getByRole('button', { name: 'Move files' })).toHaveFocus();
  });

  it('omits the second sentence when the new folder is empty', async () => {
    check.target = { files: 0, bytes: 0 };
    view.can_pick = true;
    render(<Files />);
    await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
    const d = await screen.findByRole('dialog');
    expect(within(d).getByText('The current folder has 128 files, 3.1 GB.')).toBeInTheDocument();
    check.target = { files: 4, bytes: 100 };
  });

  it('with a picker, Change picks; Leave files switches at once', async () => {
    view.can_pick = true;
    render(<Files />);
    await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
    expect(posted('/api/settings/files/pick')).toBeNull();
    const d = await screen.findByRole('dialog');
    await userEvent.click(within(d).getByRole('button', { name: 'Leave files' }));
    expect(posted('/api/settings/files/root')).toEqual({ path: '/home/u/Sync', move: false });
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(await screen.findByDisplayValue('/home/u/Sync/octo/public')).toBeInTheDocument();
  });

  describe('the Public file list follows the new folder', () => {
    const listed = () => f.mock.calls.filter((x) => x[0] === '/api/spaces/public').length;

    it('right after Leave files', async () => {
      view.can_pick = true;
      render(<Files />);
      await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
      expect(listed()).toBe(0);
      await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Leave files' }));
      await vi.waitFor(() => expect(listed()).toBe(1));
    });

    it('when a move ends, not while it runs', async () => {
      view.can_pick = true;
      render(<Files />);
      await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
      await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Move files' }));
      expect(screen.getByText('Moving 0 of 128 files')).toBeInTheDocument();
      expect(listed()).toBe(0);
      await screen.findByDisplayValue('/home/u/Sync/octo/public', {}, { timeout: 3000 });
      await vi.waitFor(() => expect(listed()).toBe(1));
    });

    it('when Settings closes during a move', async () => {
      view.can_pick = true;
      const { unmount } = render(<Files />);
      await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
      await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Move files' }));
      expect(listed()).toBe(0);
      unmount();
      await vi.waitFor(() => expect(listed()).toBe(1));
    });

    it('when a move ends after Settings closed', async () => {
      view.can_pick = true;
      const { unmount } = render(<Files />);
      await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
      await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Move files' }));
      // the move is still running on the server when Settings closes
      view = { ...view, status: { state: 'moving', done: 5, total: 128, error: null } };
      unmount();
      await new Promise((r) => setTimeout(r, 1500));
      expect(listed()).toBe(0);
      view = { ...view, status: { ...idle, state: 'done' } };
      await vi.waitFor(() => expect(listed()).toBe(1), { timeout: 3000 });
    });
  });

  it('a cancelled pick does nothing', async () => {
    view.can_pick = true;
    const answer = f.getMockImplementation() as (u: string, i?: RequestInit) => Promise<Response>;
    f.mockImplementation(async (u: string, i?: RequestInit) => (u === '/api/settings/files/pick' ? json({ path: null }) : answer(u, i)));
    render(<Files />);
    await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
    expect(posted('/api/settings/files/pick')).toBeNull();
    expect(posted('/api/settings/files/check')).toBeUndefined();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('Move files shows progress until the move is done', async () => {
    view.can_pick = true;
    render(<Files />);
    await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
    const d = await screen.findByRole('dialog');
    await userEvent.click(within(d).getByRole('button', { name: 'Move files' }));
    expect(posted('/api/settings/files/root')).toEqual({ path: '/home/u/Sync', move: true });
    expect(screen.getByText('Moving 0 of 128 files')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Change' })).toBeDisabled();
    expect(await screen.findByDisplayValue('/home/u/Sync/octo/public', {}, { timeout: 3000 })).toBeInTheDocument();
    expect(screen.queryByText(/^Moving/)).not.toBeInTheDocument();
  });

  it('dims the page behind the dialog with a literal dark scrim', async () => {
    // palette colours (slate-900, black) are inverted for the dark theme and would wash white
    view.can_pick = true;
    render(<Files />);
    await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
    await screen.findByRole('dialog');
    const scrim = screen.getByTestId('files-move-scrim');
    expect(scrim.className).toContain('bg-[rgba(0,0,0,0.4)]');
    expect(scrim.className).not.toMatch(/bg-(slate|black)/);
  });

  it('Cancel closes the dialog without changing anything', async () => {
    view.can_pick = true;
    render(<Files />);
    await userEvent.click(await screen.findByRole('button', { name: 'Change' }));
    await userEvent.click(within(await screen.findByRole('dialog')).getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(posted('/api/settings/files/root')).toBeUndefined();
  });

  it('shows a refused folder as an error', async () => {
    f.mockImplementation(async (url: string) =>
      url === '/api/settings/files/check'
        ? json({ error: 'a system folder cannot hold Octo\'s files' }, 400)
        : json(view),
    );
    render(<Files />);
    const input = await screen.findByLabelText('Public folder');
    await userEvent.click(screen.getByRole('button', { name: 'Change' }));
    await userEvent.clear(input);
    await userEvent.type(input, '/etc{Enter}');
    expect(await screen.findByText('a system folder cannot hold Octo\'s files')).toBeInTheDocument();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('shows a failed move', async () => {
    view.status = { state: 'failed', done: 3, total: 9, error: 'the copy of a.txt does not match the original' };
    render(<Files />);
    expect(await screen.findByText('the copy of a.txt does not match the original')).toBeInTheDocument();
  });
});

describe('formatSize', () => {
  it('uses binary units with one decimal above KB', () => {
    expect(formatSize(0)).toBe('0 B');
    expect(formatSize(512)).toBe('512 B');
    expect(formatSize(2048)).toBe('2 KB');
    expect(formatSize(5.5 * 1024 ** 2)).toBe('5.5 MB');
    expect(formatSize(3.1 * 1024 ** 3)).toBe('3.1 GB');
  });
});
