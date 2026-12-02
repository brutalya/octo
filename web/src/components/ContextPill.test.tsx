import { describe, it, expect } from 'vitest';
import { render, screen, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ContextPill, formatTokens } from './ContextPill';
import type { ContextUse, Thread } from '../api/types';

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
