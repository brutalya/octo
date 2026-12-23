import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from './App';
import { api } from './api/client';
import { useThreadsStore } from './stores/threads';
import { useNodesStore } from './stores/nodes';
import { useDevicesStore } from './stores/devices';
import { useFilesStore } from './stores/files';
import { useChatStore } from './stores/chat';
import { useViewStore } from './stores/view';
import type { NodeInfo, Thread } from './api/types';

const t = (id: string, title: string): Thread => ({
  id, title, provider: 'claude', space: 'public', approval: 'confirm', model: null, effort: null, cwd: null, origin: 'octo', context: null, created_at: 1, updated_at: 1,
});
const node = (node_id: string, name: string, is_self: boolean): NodeInfo => ({
  node_id, name, is_self, online: true, trust: is_self ? null : 'full', agents: is_self ? null : true,
} as NodeInfo);

function mockPhone(phone: boolean) {
  window.matchMedia = ((q: string) => ({
    matches: phone,
    media: q,
    addEventListener: () => {},
    removeEventListener: () => {},
  })) as unknown as typeof window.matchMedia;
}

const settle = () => act(async () => new Promise((r) => setTimeout(r, 25)));
/** One press of the back button. */
const back = async () => {
  act(() => window.history.back());
  await settle();
};
const title = () => screen.getByRole('banner').textContent;
const openChat = async (name: string) => {
  await userEvent.click(screen.getByRole('button', { name: 'Menu' }));
  await userEvent.click(screen.getByRole('button', { name: 'Search all chats' }));
  await userEvent.click(await screen.findByRole('button', { name: `Open ${name}` }));
  await settle();
};

const listHere = [t('a', 'First'), t('b', 'Second'), t('c', 'Third')];
const listPc = [t('p1', 'Pc newest'), t('p2', 'Pc older')];

beforeEach(() => {
  mockPhone(true);
  localStorage.clear();
  window.history.pushState(null, ''); // a start of its own for every test
  vi.spyOn(api, 'importSessionsOn').mockResolvedValue([]);
  useViewStore.setState({ page: null, settings: false });
  useNodesStore.setState({
    nodes: [node('me', 'Home', true), node('pc', 'Desk', false)],
    selectedId: null,
    load: vi.fn().mockResolvedValue(undefined),
  } as never);
  useDevicesStore.setState({
    lists: { me: listHere, pc: listPc },
    access: { pc: { private_files: false, agents: true } },
    load: vi.fn().mockResolvedValue(undefined),
    refresh: vi.fn().mockResolvedValue(undefined),
  } as never);
  useThreadsStore.setState({
    threads: listHere,
    providers: [{ kind: 'claude', installed: true, is_local: false }],
    activeId: 'a',
    menuOpen: false,
    error: null,
    // As the real one: the open device's list; with nothing open the newest thread opens.
    load: vi.fn(async () => {
      const threads = useNodesStore.getState().selectedId === 'pc' ? listPc : listHere;
      const { activeId } = useThreadsStore.getState();
      useThreadsStore.setState({ threads, activeId: threads.some((x) => x.id === activeId) ? activeId : threads[0].id });
    }),
    loadProviders: vi.fn().mockResolvedValue(undefined),
  } as never);
  useChatStore.setState({ load: vi.fn().mockResolvedValue(undefined), resume: vi.fn().mockResolvedValue(undefined) } as never);
  useFilesStore.setState({ load: vi.fn().mockResolvedValue(undefined), preview: null } as never);
});

afterEach(() => {
  vi.restoreAllMocks();
  // @ts-expect-error matchMedia is optional in jsdom
  delete window.matchMedia;
});

describe('back on a phone', () => {
  it('closes New chat and stays on the chat under it', async () => {
    render(<App />);
    await userEvent.click(screen.getByRole('button', { name: 'Menu' }));
    await userEvent.click(screen.getByRole('button', { name: 'New chat' }));
    await settle();
    await back();
    expect(screen.queryByRole('dialog', { name: 'New chat' })).toBeNull();
    expect(title()).toContain('First');
  });

  it('returns through the chats opened before, in order, then nothing is left', async () => {
    render(<App />);
    const start = window.history.state;
    await openChat('Second');
    await openChat('Third');
    expect(title()).toContain('Third');
    await back();
    expect(title()).toContain('Second');
    await back();
    expect(title()).toContain('First');
    expect(window.history.state).toEqual(start);
  });

  it('opening the chat that is already open adds no step', async () => {
    render(<App />);
    const start = window.history.state;
    await openChat('First');
    expect(window.history.state).toEqual(start);
  });

  it('returns from a device tab to the first tab, then to the chat', async () => {
    render(<App />);
    await userEvent.click(screen.getByRole('button', { name: 'Menu' }));
    await userEvent.click(screen.getByRole('button', { name: 'Home, this device' }));
    await settle();
    await userEvent.click(screen.getByRole('tab', { name: 'Chats' }));
    await back();
    expect(screen.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true');
    await back();
    expect(screen.queryByRole('tab', { name: 'Overview' })).toBeNull();
    expect(title()).toContain('First');
  });

  it('returns from a chat opened on a device page to that page', async () => {
    render(<App />);
    await userEvent.click(screen.getByRole('button', { name: 'Menu' }));
    await userEvent.click(screen.getByRole('button', { name: 'Home, this device' }));
    await userEvent.click(screen.getByRole('tab', { name: 'Chats' }));
    await userEvent.click(within(screen.getByRole('list', { name: 'Chats on Home' })).getByRole('button', { name: 'Second' }));
    await settle();
    await back();
    expect(screen.getByRole('tab', { name: 'Chats' })).toHaveAttribute('aria-selected', 'true');
  });

  it('returns to the chat of the device that was open', async () => {
    render(<App />);
    await openChat('Pc older');
    expect(useNodesStore.getState().selectedId).toBe('pc');
    await back();
    expect(useNodesStore.getState().selectedId).toBeNull();
    expect(useThreadsStore.getState().activeId).toBe('a');
  });

  it('returns from a new chat on another device in one press', async () => {
    const made = t('new', 'Fresh');
    useThreadsStore.setState({
      create: vi.fn(async () => {
        await new Promise((r) => setTimeout(r, 10)); // the device's own list lands first
        useThreadsStore.setState((s) => ({ threads: [made, ...s.threads], activeId: 'new' }));
      }),
    } as never);
    vi.spyOn(api, 'providersOn').mockResolvedValue([{ kind: 'claude', installed: true, is_local: false }] as never);
    render(<App />);
    act(() => useThreadsStore.getState().openMenu(true));
    const dialog = screen.getByRole('dialog', { name: 'New chat' });
    await userEvent.selectOptions(within(dialog).getByRole('combobox', { name: 'Device' }), 'pc');
    await userEvent.click(await within(dialog).findByRole('button', { name: 'Start on Desk' }));
    await settle();
    expect(title()).toContain('Fresh');
    await back();
    expect(useNodesStore.getState().selectedId).toBeNull();
    expect(title()).toContain('First');
  });

  it('going forward changes nothing, and back still works after it', async () => {
    render(<App />);
    await openChat('Second');
    await openChat('Third');
    await back();
    act(() => window.history.forward());
    await settle();
    expect(title()).toContain('Second');
    await back();
    expect(title()).toContain('First');
  });

  it('skips a chat that was deleted meanwhile', async () => {
    render(<App />);
    await openChat('Second');
    await openChat('Third');
    act(() => useThreadsStore.setState({ threads: listHere.filter((x) => x.id !== 'b') }));
    await back();
    expect(title()).toContain('First');
  });

  it('closes one layer per press: preview, files sheet', async () => {
    render(<App />);
    await userEvent.click(screen.getByRole('button', { name: 'Files' }));
    act(() => useFilesStore.setState({ preview: { space: 'public', path: 'a.txt', text: 'hi' } }));
    await settle();
    await back();
    expect(screen.queryByRole('dialog', { name: 'a.txt' })).toBeNull();
    expect(screen.getByRole('tab', { name: 'Private' })).toBeInTheDocument();
    await back();
    expect(screen.queryByRole('tab', { name: 'Private' })).toBeNull();
  });

  it('closes one layer per press: settings, all chats, menu', async () => {
    render(<App />);
    await userEvent.click(screen.getByRole('button', { name: 'Menu' }));
    await userEvent.click(screen.getByRole('button', { name: 'Search all chats' }));
    await userEvent.click(screen.getByRole('button', { name: 'Settings' }));
    await back();
    expect(screen.queryByRole('dialog', { name: 'Settings' })).toBeNull();
    expect(await screen.findByRole('button', { name: 'Open First' })).toBeInTheDocument();
    await back();
    expect(screen.queryByRole('button', { name: 'Open First' })).toBeNull();
    expect(screen.getByRole('dialog', { name: 'Menu' })).toBeInTheDocument();
    await back();
    expect(screen.queryByRole('dialog', { name: 'Menu' })).toBeNull();
    await waitFor(() => expect(title()).toContain('First'));
  });

  it('desktop: chats and dialogs add nothing to the browser history', async () => {
    mockPhone(false);
    render(<App />);
    const push = vi.spyOn(window.history, 'pushState');
    act(() => useViewStore.getState().openDevice('me'));
    act(() => useThreadsStore.getState().openMenu(true));
    await settle();
    expect(push).not.toHaveBeenCalled();
  });
});
