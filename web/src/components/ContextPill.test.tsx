import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ContextPill, formatTokens } from './ContextPill';
import type { ContextBreakdown, ContextUse, Thread } from '../api/types';

const thread = (context: ContextUse | null, over: Partial<Thread> = {}): Thread => ({
  id: 't1',
  title: 'T',
  provider: 'ollama',
  space: 'private',
  approval: 'confirm',
  model: 'qwen3:14b',
  effort: null,
  cwd: null,
  origin: 'octo',
  context,
  created_at: 0,
  updated_at: 0,
  ...over,
});

const pill = () => screen.getByRole('button', { name: /^Context/ });
const ring = () => pill().querySelector('circle[data-ring="value"]');

describe('formatTokens', () => {
  it('reads like the mockup', () => {
    expect(formatTokens(950)).toBe('950');
    expect(formatTokens(2_840)).toBe('2.8k');
    expect(formatTokens(22_700)).toBe('22.7k');
    expect(formatTokens(89_000)).toBe('89k');
    expect(formatTokens(89_400)).toBe('89.4k');
    expect(formatTokens(999_900)).toBe('1M');
    expect(formatTokens(128_000)).toBe('128k');
    expect(formatTokens(1_048_576)).toBe('1M');
    expect(formatTokens(1_500_000)).toBe('1.5M');
  });
});

describe('ContextPill', () => {
  it('is not shown before any usage was reported', () => {
    const { container } = render(<ContextPill thread={thread(null)} />);
    expect(container).toBeEmptyDOMElement();
  });

  it('shows used and limit with a ring', () => {
    render(<ContextPill thread={thread({ used: 12_000, limit: 128_000 })} />);
    expect(pill()).toHaveTextContent('12k / 128k');
    expect(pill()).toHaveAccessibleName('Context: 12k of 128k, 9%');
    expect(ring()).not.toBeNull();
  });

  it('shows the number alone, without a ring, when no limit is known', () => {
    render(<ContextPill thread={thread({ used: 31_000, limit: null })} />);
    expect(pill()).toHaveTextContent(/^31k$/);
    expect(ring()).toBeNull();
  });

  it.each([
    [50_000, '#d4af37'],
    [170_000, '#f5b438'],
    [195_000, '#f87171'],
  ])('colors the ring by how full it is (%i of 200k)', (used, color) => {
    render(<ContextPill thread={thread({ used, limit: 200_000 })} />);
    expect(ring()).toHaveAttribute('stroke', color);
  });

  it('caps the ring at full when the use is over the limit', () => {
    render(<ContextPill thread={thread({ used: 210_000, limit: 200_000 })} />);
    expect(pill()).toHaveAccessibleName('Context: 210k of 200k, 100%');
  });

  it('opens a panel with the bar and the model', async () => {
    render(<ContextPill thread={thread({ used: 12_000, limit: 128_000 })} />);
    await userEvent.click(pill());
    const panel = screen.getByRole('dialog', { name: 'Context' });
    expect(within(panel).getByText('12k / 128k · 9%')).toBeInTheDocument();
    expect(within(panel).getByRole('progressbar')).toHaveAttribute('aria-valuenow', '9');
    expect(within(panel).getByText('qwen3:14b')).toBeInTheDocument();
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('has no bar in the panel when no limit is known', async () => {
    render(<ContextPill thread={thread({ used: 31_000, limit: null }, { model: null })} />);
    await userEvent.click(pill());
    const panel = screen.getByRole('dialog', { name: 'Context' });
    expect(within(panel).getByText('31k')).toBeInTheDocument();
    expect(within(panel).queryByRole('progressbar')).toBeNull();
  });
});

const breakdown: ContextBreakdown = {
  model: 'claude-opus-5-5',
  categories: [
    { name: 'System prompt', tokens: 3_800, percent: 0.4 },
    { name: 'System tools', tokens: 11_000, percent: 1.1 },
    { name: 'Messages', tokens: 47_500, percent: 23.8 },
    { name: 'Free space', tokens: 116_400, percent: 58.2 },
    { name: 'Autocompact buffer', tokens: 33_000, percent: 16.5 },
  ],
};

describe('ContextPill breakdown (Claude)', () => {
  let fetchMock: ReturnType<typeof vi.fn>;
  let reply: ContextBreakdown | null;
  beforeEach(() => {
    reply = breakdown;
    fetchMock = vi.fn(async () =>
      reply ? new Response(JSON.stringify(reply)) : new Response('busy', { status: 409 }),
    );
    vi.stubGlobal('fetch', fetchMock);
  });
  afterEach(() => vi.unstubAllGlobals());

  const claude = () => thread({ used: 89_000, limit: 200_000 }, { provider: 'claude', space: 'public', model: 'opus' });
  const contextCalls = () => fetchMock.mock.calls.filter(([u]) => String(u).endsWith('/threads/t1/context'));

  it('asks the thread for /context when opened and shows the grid and legend', async () => {
    render(<ContextPill thread={claude()} />);
    expect(contextCalls()).toHaveLength(0);
    await userEvent.click(pill());
    const panel = screen.getByRole('dialog', { name: 'Context' });
    expect(within(panel).getByText('89k / 200k · 45%')).toBeInTheDocument();
    const legend = await within(panel).findByRole('list', { name: 'Context by category' });
    const rows = within(legend).getAllByRole('listitem').map((r) => r.textContent);
    // used categories largest first, then the buffer, free space last
    expect(rows).toEqual([
      'Messages47.5k24%',
      'System tools11k1%',
      'System prompt3.8k0.4%',
      'Autocompact buffer33k17%',
      'Free space116k58%',
    ]);
    const cells = panel.querySelectorAll('[data-cell]');
    expect(cells).toHaveLength(100);
    expect(panel.querySelectorAll('[data-cell="Messages"]')).toHaveLength(24);
    expect(cells[0].getAttribute('data-cell')).toBe('Messages');
    expect(panel.querySelectorAll('[data-cell="Free space"]')).toHaveLength(58);
    expect(within(panel).getByText('claude-opus-5-5 · updated after the last turn')).toBeInTheDocument();
    expect(within(panel).queryByRole('progressbar')).toBeNull();
    expect(contextCalls()).toHaveLength(1);
  });

  it('keeps the bar when the breakdown is not available (busy or empty)', async () => {
    reply = null;
    render(<ContextPill thread={claude()} />);
    await userEvent.click(pill());
    const panel = screen.getByRole('dialog', { name: 'Context' });
    await vi.waitFor(() => expect(contextCalls()).toHaveLength(1));
    await vi.waitFor(() => expect(within(panel).queryByRole('status')).toBeNull());
    expect(within(panel).getByRole('progressbar')).toBeInTheDocument();
    expect(within(panel).queryByRole('list')).toBeNull();
  });

  it('shows the bar with a spinner until the breakdown arrives', async () => {
    let answer: (r: Response) => void = () => {};
    fetchMock.mockImplementationOnce(() => new Promise<Response>((r) => (answer = r)));
    render(<ContextPill thread={claude()} />);
    await userEvent.click(pill());
    const panel = screen.getByRole('dialog', { name: 'Context' });
    expect(within(panel).getByRole('progressbar')).toBeInTheDocument();
    expect(within(panel).getByRole('status', { name: 'Loading breakdown' })).toBeInTheDocument();
    answer(new Response(JSON.stringify(breakdown)));
    await within(panel).findByRole('list', { name: 'Context by category' });
    expect(within(panel).queryByRole('status')).toBeNull();
    expect(within(panel).queryByRole('progressbar')).toBeNull();
  });

  it('reopens on the same grid until the thread changes', async () => {
    const { rerender } = render(<ContextPill thread={claude()} />);
    await userEvent.click(pill());
    await screen.findByRole('list', { name: 'Context by category' });
    await userEvent.click(pill());
    expect(screen.queryByRole('dialog')).toBeNull();
    await userEvent.click(pill());
    expect(screen.getByRole('list', { name: 'Context by category' })).toBeInTheDocument();
    expect(contextCalls()).toHaveLength(1);
    await userEvent.click(pill());
    // a new turn: the grid is asked again, the bar with a spinner shows meanwhile
    rerender(<ContextPill thread={{ ...claude(), updated_at: 5 }} />);
    fetchMock.mockImplementationOnce(() => new Promise<Response>(() => {}));
    await userEvent.click(pill());
    const panel = screen.getByRole('dialog', { name: 'Context' });
    expect(within(panel).getByRole('status', { name: 'Loading breakdown' })).toBeInTheDocument();
    expect(within(panel).getByRole('progressbar')).toBeInTheDocument();
    expect(contextCalls()).toHaveLength(2);
  });

  it('does not ask other providers', async () => {
    render(<ContextPill thread={thread({ used: 12_000, limit: 128_000 })} />);
    await userEvent.click(pill());
    expect(contextCalls()).toHaveLength(0);
  });
});
