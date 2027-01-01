import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, within, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { ModelPicker, clearModelCache } from './ModelPicker';
import { useThreadsStore } from '../stores/threads';
import type { Thread } from '../api/types';

const ALL = ['low', 'medium', 'high', 'xhigh', 'max'];
const lists: Record<string, unknown[]> = {
  claude: [
    { id: 'opus', name: 'Opus', efforts: ALL },
    { id: 'sonnet', name: 'Sonnet', efforts: ALL },
  ],
  antigravity: [{ id: 'gemini-4-hydrogen', name: 'Gemini 4 Hydrogen', efforts: ['low', 'high'] }],
  ollama: [
    { id: 'llama3:8b', name: 'llama3:8b', efforts: [] },
    { id: 'qwen2', name: 'qwen2', efforts: [] },
  ],
};

const thread = (over: Partial<Thread> = {}): Thread => ({
  id: 't1',
  title: 'T',
  provider: 'claude',
  space: 'public',
  approval: 'confirm',
  model: null,
  effort: null,
  cwd: null,
  origin: 'octo',
  context: null,
  created_at: 0,
  updated_at: 0,
  ...over,
});

let fetchMock: ReturnType<typeof vi.fn>;
const setModel = vi.fn(async () => {});

beforeEach(() => {
  vi.clearAllMocks();
  clearModelCache();
  fetchMock = vi.fn(async (url: string) => {
    const kind = /providers\/(\w+)\/models/.exec(url)?.[1] ?? '';
    return new Response(JSON.stringify(lists[kind] ?? []));
  });
  vi.stubGlobal('fetch', fetchMock);
  useThreadsStore.setState({ setModel });
});
afterEach(() => vi.unstubAllGlobals());

const chip = () => screen.getByRole('button', { name: /^Model/ });
const models = () => screen.getByRole('listbox', { name: 'Model' });
const option = (name: RegExp) => within(models()).getByRole('option', { name });
const efforts = () => screen.getByRole('listbox', { name: 'Reasoning effort' });

describe('ModelPicker', () => {
  it('shows Default when the thread uses the CLI default', () => {
    render(<ModelPicker thread={thread()} />);
    expect(chip()).toHaveTextContent('Default');
  });

  it('shows the model and its effort', async () => {
    render(<ModelPicker thread={thread({ model: 'opus', effort: 'high' })} />);
    expect(chip()).toHaveTextContent('opus · High');
    // the list gives the display name
    await waitFor(() => expect(chip()).toHaveTextContent('Opus · High'));
  });

  it('opens the list, a model opens its efforts, an effort picks both', async () => {
    render(<ModelPicker thread={thread({ model: 'opus', effort: 'high' })} />);
    await userEvent.click(chip());
    expect(option(/Default/)).toBeInTheDocument();
    expect(option(/Opus/)).toHaveAttribute('aria-selected', 'true');
    await userEvent.click(option(/Sonnet/));
    expect(setModel).not.toHaveBeenCalled();
    await userEvent.click(within(efforts()).getByRole('option', { name: 'Max' }));
    expect(setModel).toHaveBeenCalledWith('t1', 'sonnet', 'max');
    expect(screen.queryByRole('listbox', { name: 'Model' })).toBeNull();
  });

  it('marks the current effort of the selected model', async () => {
    render(<ModelPicker thread={thread({ model: 'opus', effort: 'high' })} />);
    await userEvent.click(chip());
    await userEvent.click(option(/Opus/));
    expect(within(efforts()).getByRole('option', { name: 'High' })).toHaveAttribute('aria-selected', 'true');
  });

  it("claude's default model takes an effort too", async () => {
    render(<ModelPicker thread={thread({ model: 'opus' })} />);
    await userEvent.click(chip());
    await userEvent.click(option(/Default/));
    await userEvent.click(within(efforts()).getByRole('option', { name: 'Low' }));
    expect(setModel).toHaveBeenCalledWith('t1', null, 'low');
  });

  it("agy's default model has no effort and is picked at once", async () => {
    render(<ModelPicker thread={thread({ provider: 'antigravity', model: 'gemini-4-hydrogen', effort: 'high' })} />);
    await userEvent.click(chip());
    await userEvent.click(option(/Default/));
    expect(setModel).toHaveBeenCalledWith('t1', null, null);
  });

  it('models without efforts are picked at once; HTTP providers have no Default', async () => {
    render(<ModelPicker thread={thread({ provider: 'ollama', space: 'private', model: 'llama3:8b' })} />);
    await userEvent.click(chip());
    await waitFor(() => expect(option(/qwen2/)).toBeInTheDocument());
    expect(within(models()).queryByRole('option', { name: /Default/ })).toBeNull();
    await userEvent.click(option(/qwen2/));
    expect(setModel).toHaveBeenCalledWith('t1', 'qwen2', null);
  });

  it('Escape closes the list', async () => {
    render(<ModelPicker thread={thread()} />);
    await userEvent.click(chip());
    expect(models()).toBeInTheDocument();
    await userEvent.keyboard('{Escape}');
    expect(screen.queryByRole('listbox', { name: 'Model' })).toBeNull();
  });

  it('asks the device for its list once', async () => {
    const { unmount } = render(<ModelPicker thread={thread()} />);
    await userEvent.click(chip());
    await waitFor(() => expect(option(/Opus/)).toBeInTheDocument());
    unmount();
    render(<ModelPicker thread={thread()} />);
    await userEvent.click(chip());
    expect(option(/Opus/)).toBeInTheDocument();
    expect(fetchMock.mock.calls.filter(([u]) => String(u).includes('/models'))).toHaveLength(1);
  });

  it('a picker on screen asks again when the lists are dropped', async () => {
    render(<ModelPicker thread={thread()} />);
    await userEvent.click(chip());
    await waitFor(() => expect(option(/Opus/)).toBeInTheDocument());
    act(() => clearModelCache());
    await waitFor(() => expect(fetchMock.mock.calls.filter(([u]) => String(u).includes('/models'))).toHaveLength(2));
  });
});
