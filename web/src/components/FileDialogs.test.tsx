import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { RecentlyDeleted, Versions } from './FileDialogs';
import type { DeletedFile, FileVersion } from '../api/types';

const DAY = 86_400_000;
const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
let rows: unknown[];
let refuse: string | null;
let sent: unknown[];
let asked: string[];
beforeEach(() => {
  refuse = null;
  sent = [];
  asked = [];
  vi.stubGlobal(
    'fetch',
    vi.fn(async (url: string, init?: RequestInit) => {
      asked.push(url);
      if (url === '/api/spaces/public/restore' || url === '/api/spaces/private/restore') {
        sent.push(JSON.parse(init?.body as string));
        if (refuse) return json({ error: refuse }, 409);
        rows = rows.slice(1);
        return new Response(null, { status: 204 });
      }
      if (url === '/api/spaces/public' || url === '/api/spaces/private') return json({ available: true, no_space: false, older: [], entries: [] });
      return json(rows);
    }),
  );
});
afterEach(() => vi.unstubAllGlobals());

const text = async (list: string) => within(await screen.findByRole('list', { name: list })).findAllByRole('listitem').then((l) => l.map((x) => x.textContent));

describe('Recently deleted', () => {
  const gone = (o: Partial<DeletedFile>): DeletedFile => ({
    path: 'Documents/invoice.pdf', kind: 'file', files: 1, size: 212 * 1024, deleted_at: 1, device: 'laptop', left: 23.4 * DAY, available: true, only_on: [], versions: ['a:1:x'], ...o,
  });

  it('one row for a folder; what is only on an offline device cannot be restored now', async () => {
    rows = [
      gone({ path: 'Trip 2025', kind: 'dir', files: 128, size: 640 * 1024 ** 2, device: 'phone', left: 29 * DAY, versions: ['t:1:x', 'u:1:x'] }),
      gone({}),
      gone({ path: 'scan.png', device: 'phone', left: 1000, available: false, only_on: ['phone'], versions: ['s:1:x'] }),
    ];
    render(<RecentlyDeleted space="public" onClose={() => {}} />);
    expect(await text('Recently deleted')).toEqual([
      'Trip 2025128 files, 640 MBDeleted on phone · 29 days leftRestore',
      'invoice.pdfDocuments · 212 KBDeleted on laptop · 24 days leftRestore',
      'scan.png212 KB · only on phone, offlineDeleted on phone · 1 day leftRestore',
    ]);
    expect(screen.getByRole('button', { name: 'Restore scan.png' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Restore Trip 2025' }));
    expect(sent).toEqual([{ versions: ['t:1:x', 'u:1:x'] }]);
    await waitFor(() => expect(screen.queryByText('Trip 2025')).toBeNull());
  });

  it('a refused restore says why and leaves the list', async () => {
    rows = [gone({})];
    refuse = 'Public folder is moving';
    render(<RecentlyDeleted space="public" onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Restore invoice.pdf' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('Public folder is moving');
    expect(screen.getByRole('button', { name: 'Restore invoice.pdf' })).toBeEnabled();
  });
});

describe('Versions', () => {
  it('the current one first; another is restored over what was seen', async () => {
    const at = new Date();
    at.setHours(14, 20, 0, 0);
    const v = (o: Partial<FileVersion>): FileVersion => ({ version: 'f:2:x', size: 3174, made_at: at.getTime(), device: 'desktop', left: null, available: true, only_on: [], ...o });
    rows = [v({}), v({ version: 'f:1:x', device: 'laptop', left: 15 * DAY, made_at: new Date(2024, 11, 12, 8, 15).getTime() }), v({ version: 'f:0:x', left: DAY, available: false, only_on: ['phone', 'nas'] })];
    render(<Versions space="private" path="docs/notes.md" onClose={() => {}} />);
    expect(await text('Versions')).toEqual([
      'Today, 14:203 KB · desktopCurrent',
      '12 Dec 2024, 08:153 KB · laptop · 15 days leftRestore',
      'Today, 14:203 KB · desktop · 1 day leftOnly on phone, nas, offlineRestore',
    ]);
    expect(screen.getByRole('button', { name: 'Restore Today, 14:20' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Restore 12 Dec 2024, 08:15' }));
    expect(sent).toEqual([{ versions: ['f:1:x'], onto: { path: 'docs/notes.md', version: 'f:2:x' } }]);
    expect(asked.every((u) => u.startsWith('/api/spaces/private'))).toBe(true);
  });
});
