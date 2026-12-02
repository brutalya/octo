import { describe, it, expect, beforeEach } from 'vitest';
import { render, screen, within } from '@testing-library/react';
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
              { space: 'private', path: 'Plans/notes.md', unit: 'u1', file_id: 'f1' },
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
