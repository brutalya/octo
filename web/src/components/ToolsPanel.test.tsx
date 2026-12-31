import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ChatInput } from './ChatInput';
import { ThreadHeader } from './ThreadHeader';
import { useThreadsStore } from '../stores/threads';
import type { Thread } from '../api/types';

const thread = (over: Partial<Thread> = {}): Thread => ({
  id: 't1',
  title: 'T',
  provider: 'api',
  connection: 'a1',
  space: 'private',
  approval: 'confirm',
  model: 'qwen3',
  effort: null,
  cwd: null,
  origin: 'octo',
  context: null,
  created_at: 1,
  updated_at: 1,
  ...over,
});

const sent: unknown[] = [];

/** The chat as the app shows it: with the thread of the store. */
function Chat() {
  const t = useThreadsStore((s) => s.threads[0]);
  return <ChatInput thread={t} space={t.space} streaming={false} onSend={() => true} onStop={() => {}} />;
}

beforeEach(() => {
  sent.length = 0;
  useThreadsStore.setState({ threads: [thread()] });
  vi.stubGlobal(
    'fetch',
    vi.fn(async (_url: string, init?: RequestInit) => {
      if (init?.method !== 'PATCH') return new Response('[]');
      const body = JSON.parse(String(init.body)) as { tools: Thread['tools'] };
      sent.push(body);
      return new Response(JSON.stringify(thread({ tools: body.tools })));
    }),
  );
});
afterEach(() => vi.unstubAllGlobals());

const mode = (action: string, name: string) =>
  within(screen.getByRole('group', { name: `Products ${action}` })).getByRole('button', { name });

describe('tools of a chat', () => {
  it('are off until picked, and off again when all are', async () => {
    render(<Chat />);
    await userEvent.click(screen.getByRole('button', { name: 'Tools' }));
    for (const a of ['find', 'add', 'change']) expect(mode(a, 'Off')).toHaveAttribute('aria-pressed', 'true');
    await userEvent.click(mode('add', 'Ask'));
    expect(sent).toEqual([{ tools: { products: { find: 'off', add: 'ask', change: 'off' } } }]);
    await waitFor(() => expect(mode('add', 'Ask')).toHaveAttribute('aria-pressed', 'true'));
    await userEvent.click(mode('add', 'Off'));
    expect(sent[1]).toEqual({ tools: {} });
  });

  it('shows the usual mode of an action that has none set', async () => {
    useThreadsStore.setState({ threads: [thread({ tools: { products: { add: 'auto' } } })] });
    render(<Chat />);
    await userEvent.click(screen.getByRole('button', { name: 'Tools' }));
    expect(mode('find', 'Auto')).toHaveAttribute('aria-pressed', 'true');
    expect(mode('add', 'Auto')).toHaveAttribute('aria-pressed', 'true');
    expect(mode('change', 'Ask')).toHaveAttribute('aria-pressed', 'true');
  });

  it('are only there for a chat on an API, which has no other approval mode', () => {
    const { rerender } = render(<ThreadHeader thread={thread()} />);
    expect(screen.queryByRole('group', { name: 'Tool approval' })).toBeNull();
    rerender(<ThreadHeader thread={thread({ provider: 'claude' })} />);
    expect(screen.getByRole('group', { name: 'Tool approval' })).toBeInTheDocument();
    useThreadsStore.setState({ threads: [thread({ provider: 'claude' })] });
    render(<Chat />);
    expect(screen.queryByRole('button', { name: 'Tools' })).toBeNull();
  });
});
