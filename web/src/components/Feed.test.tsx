import { describe, it, expect, beforeEach, vi } from 'vitest';
import { fireEvent, render, screen, within } from '@testing-library/react';
import { Feed } from './Feed';
import { useChatStore } from '../stores/chat';
import type { Message } from '../api/types';

const msg = (partial: Partial<Message> & Pick<Message, 'id' | 'role' | 'content'>): Message => ({
  thread_id: 't1',
  attachments: [],
  created_at: 1,
  ...partial,
});

beforeEach(() => {
  useChatStore.setState({ messages: {}, streaming: {}, approvals: {} });
});

describe('Feed', () => {
  const stopped = msg({ id: 'm2', role: 'error', content: 'The agent stopped before it finished.' });

  it('offers to go on when the agent was cut off', () => {
    const send = vi.fn().mockResolvedValue(true);
    useChatStore.setState({ messages: { t1: [msg({ id: 'm1', role: 'user', content: 'hi' }), stopped] }, send });
    render(<Feed threadId="t1" />);
    fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
    expect(send).toHaveBeenCalledWith('t1', expect.stringContaining('go on'));
  });

  it('does not offer it once the chat went on, nor for other errors', () => {
    const other = msg({ id: 'm3', role: 'error', content: 'boom' });
    useChatStore.setState({ messages: { t1: [stopped, other] } });
    render(<Feed threadId="t1" />);
    expect(screen.queryByRole('button', { name: 'Continue' })).toBeNull();
  });

  it('turns web addresses in a user message into links, keeping the rest as text', () => {
    useChatStore.setState({
      messages: {
        t1: [msg({ id: 'm1', role: 'user', content: 'see https://e.com/a?b=1, and http://x.example.\nok' })],
      },
    });
    render(<Feed threadId="t1" />);
    const links = screen.getAllByRole('link');
    expect(links.map((a) => a.getAttribute('href'))).toEqual(['https://e.com/a?b=1', 'http://x.example']);
    expect(links[0]).toHaveAttribute('target', '_blank');
    expect(links[0]).toHaveAttribute('rel', 'noopener noreferrer');
    expect(links[0].parentElement).toHaveTextContent('see https://e.com/a?b=1, and http://x.example. ok');
  });

  it('does not link other schemes in a user message', () => {
    useChatStore.setState({
      messages: { t1: [msg({ id: 'm1', role: 'user', content: 'javascript:alert(1) file:///etc/passwd' })] },
    });
    render(<Feed threadId="t1" />);
    expect(screen.queryAllByRole('link')).toHaveLength(0);
  });

  it('renders right-aligned file chips under a sent user message with attachments', () => {
    useChatStore.setState({
      messages: {
        t1: [
          msg({
            id: 'm1',
            role: 'user',
            content: 'Check these files',
            attachments: [
              { space: 'public', path: 'docs/spec.txt' },
              { space: 'private', path: 'Plans/notes.md' },
            ],
          }),
          msg({ id: 'm2', role: 'assistant', content: 'Looks good' }),
          msg({ id: 'm3', role: 'user', content: 'Thanks', attachments: [] }),
        ],
      },
    });
    render(<Feed threadId="t1" />);
    const lists = screen.getAllByRole('list', { name: 'Attachments' });
    expect(lists).toHaveLength(1);
    const items = within(lists[0]).getAllByRole('listitem');
    expect(items).toHaveLength(2);
    expect(items[0]).toHaveTextContent('spec.txt');
    expect(items[1]).toHaveTextContent('notes.md');
    expect(items[0].querySelector('svg')).not.toBeNull();
    expect(lists[0].className).toContain('justify-end');
    expect(lists[0].closest('div')?.className).toContain('ml-auto');
  });
});
