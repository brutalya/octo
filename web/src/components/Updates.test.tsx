import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Updates } from './Updates';
import { useUpdateStore } from '../stores/update';
import type { UpdateState, UpdateView } from '../api/types';

const available: UpdateState = { state: 'available', next: '9.9.9', page: 'https://example.com/v9.9.9', can_install: true };
const view = (update: UpdateState, agents = 0, terminals = 0): UpdateView => ({ version: '1.0.0', agents, terminals, update });
let served: UpdateView | null;
let f: ReturnType<typeof vi.fn>;
const posted = () => f.mock.calls.filter((c) => (c[1] as RequestInit | undefined)?.method === 'POST').map((c) => c[0]);

beforeEach(() => {
  served = view(available);
  f = vi.fn(async (url: string) => {
    if (url.endsWith('/cancel')) return new Response(null, { status: 204 });
    return new Response(JSON.stringify(served));
  });
  vi.stubGlobal('fetch', f);
  useUpdateStore.setState({ view: served });
});
afterEach(() => vi.unstubAllGlobals());

const show = (update: UpdateState, agents = 0) => {
  served = view(update, agents);
  useUpdateStore.setState({ view: served });
  render(<Updates />);
};

describe('Updates', () => {
  it.each<[UpdateState, string, string | null]>([
    [{ state: 'current' }, 'up to date', 'Check'],
    [{ state: 'checking' }, 'Checking', null],
    [available, '9.9.9 is out · What is new', 'Update to 9.9.9'],
    [{ ...available, can_install: false }, '9.9.9 is out · Download: this copy of Octo cannot update itself', null],
    [{ state: 'downloading', next: '9.9.9', done: 4_100_000, total: 9_500_000 }, 'Downloading 9.9.9 · 4.1 of 9.5 MB', 'Cancel'],
    [{ state: 'waiting', next: '9.9.9', provider: 'ollama' }, '9.9.9 is ready · waits for an answer from Ollama', 'Cancel'],
    [{ state: 'waiting', next: '9.9.9', provider: null }, '9.9.9 is ready · waits for the work on a server', 'Cancel'],
    [{ state: 'installing', next: '9.9.9' }, 'Installing 9.9.9', null],
    [{ state: 'failed', next: null, error: 'no connection' }, 'Cannot check: no connection', 'Retry'],
    [{ state: 'failed', next: '9.9.9', error: 'the download is damaged' }, '9.9.9 was not installed: the download is damaged. 1.0.0 is unchanged.', 'Try again'],
  ])('shows %o', (update, line, button) => {
    show(update);
    expect(screen.getByRole('heading', { name: 'Octo 1.0.0' })).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveTextContent(line);
    expect(screen.queryAllByRole('button').map((b) => b.textContent)).toEqual(button ? [button] : []);
  });

  it('asks first, says how many agents keep working, then starts', async () => {
    show(available);
    // two agents began after the page was read last
    served = view(available, 2, 1);
    await userEvent.click(screen.getByRole('button', { name: 'Update to 9.9.9' }));
    expect(screen.getByRole('dialog', { name: 'Update Octo to 9.9.9?' })).toBeInTheDocument();
    expect(await screen.findByText('2 agents are at work here and keep working')).toBeInTheDocument();
    expect(screen.getByText('1 terminal is open and will be closed')).toBeInTheDocument();
    expect(posted()).toEqual([]);
    served = view({ state: 'downloading', next: '9.9.9', done: 0, total: null }, 2);
    await userEvent.click(screen.getByRole('button', { name: 'Update' }));
    expect(posted()).toEqual(['/api/update/start']);
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent('Downloading 9.9.9'));
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('does not start when cancelled, and one agent is one', async () => {
    show(available, 1);
    await userEvent.click(screen.getByRole('button', { name: 'Update to 9.9.9' }));
    expect(screen.getByText('1 agent is at work here and keeps working')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(posted()).toEqual([]);
  });

  it('cancels a download', async () => {
    show({ state: 'downloading', next: '9.9.9', done: 1, total: 2 });
    served = view(available);
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(posted()).toEqual(['/api/update/cancel']);
    expect(await screen.findByRole('button', { name: 'Update to 9.9.9' })).toBeInTheDocument();
  });

  it('follows the state while something is under way and keeps it when Octo is away', async () => {
    vi.useFakeTimers();
    try {
      served = view({ state: 'installing', next: '9.9.9' });
      const stop = useUpdateStore.getState().watch();
      await vi.advanceTimersByTimeAsync(0);
      f.mockRejectedValueOnce(new TypeError('Failed to fetch'));
      await vi.advanceTimersByTimeAsync(1000);
      expect(useUpdateStore.getState().view?.update.state).toBe('installing');
      served = view({ state: 'failed', next: '9.9.9', error: 'no permission' });
      await vi.advanceTimersByTimeAsync(1000);
      expect(useUpdateStore.getState().view?.update.state).toBe('failed');
      stop();
      const n = f.mock.calls.length;
      await vi.advanceTimersByTimeAsync(300_000);
      expect(f.mock.calls.length).toBe(n);
    } finally {
      vi.useRealTimers();
    }
  });

  it('is not there when this Octo does not update itself', () => {
    useUpdateStore.setState({ view: null });
    const { container } = render(<Updates />);
    expect(container).toBeEmptyDOMElement();
  });
});
