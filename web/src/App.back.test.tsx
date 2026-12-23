import { StrictMode } from 'react';
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, screen, waitFor, within } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { App } from './App';
import { Confirm } from './components/DeviceControls';
import { moveTo } from './lib/screens';
import { api, setNodeBase } from './api/client';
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
  setNodeBase(null);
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
    await settle();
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

  it('a second press before the list of the device is in goes one chat further back', async () => {
    render(<App />);
    await openChat('Second');
    await openChat('Pc older');
    // The list of this device takes a while.
    useThreadsStore.setState({ load: vi.fn(() => new Promise<void>(() => {})) } as never);
    await back();
    expect(useThreadsStore.getState().activeId).toBe('b');
    await back();
    expect(useThreadsStore.getState().activeId).toBe('a');
  });

  it('returns to a chat made on another device that its last fetched list lacks', async () => {
    render(<App />);
    await openChat('Pc newest');
    const made = t('new', 'Fresh');
    act(() => useThreadsStore.setState({ threads: [made, ...listPc] }));
    act(() => moveTo(() => useThreadsStore.getState().select('new')));
    await openChat('Second');
    await back();
    expect(useNodesStore.getState().selectedId).toBe('pc');
    expect(useThreadsStore.getState().activeId).toBe('new');
  });

  it('a chat opened while a new one is made is where back returns first', async () => {
    let land = () => {};
    render(<App />);
    act(() =>
      moveTo(async () => {
        await new Promise<void>((r) => (land = r));
        useThreadsStore.setState((s) => ({ threads: [t('new', 'Fresh'), ...s.threads], activeId: 'new' }));
      }),
    );
    await openChat('Second');
    await act(async () => land());
    await settle();
    expect(title()).toContain('Fresh');
    await back();
    expect(title()).toContain('Second');
    await back();
    expect(title()).toContain('First');
  });

  it.each([
    ['there', 'Pc older', ['Pc older', 'First']],
    ['here', 'Second', ['First']],
  ])('a chat another device opened by itself while a new one is made is no step (next chat %s)', async (_, next, steps) => {
    let land = () => {};
    render(<App />);
    act(() =>
      moveTo(async () => {
        useNodesStore.getState().select('pc'); // its newest chat opens by itself
        await new Promise<void>((r) => (land = r));
        if (useNodesStore.getState().selectedId !== 'pc') return; // left meanwhile: not shown
        useThreadsStore.setState((s) => ({ threads: [t('new', 'Fresh'), ...s.threads], activeId: 'new' }));
      }),
    );
    await settle();
    expect(title()).toContain('Pc newest');
    await openChat(next);
    await act(async () => land());
    await settle();
    for (const step of steps) {
      await back();
      expect(title()).toContain(step);
    }
    expect(window.history.state).toBeNull();
  });

  it('a new chat that fails adds no step', async () => {
    let fail = () => {};
    render(<App />);
    const start = window.history.state;
    act(() => moveTo(() => new Promise<void>((r) => (fail = r))));
    await openChat('Second');
    await act(async () => fail());
    await back();
    expect(title()).toContain('First');
    expect(window.history.state).toEqual(start);
  });

  it('a step to the chat shown after a delete is dropped, so no press is wasted', async () => {
    render(<App />);
    const start = window.history.state;
    await openChat('Second');
    act(() => useThreadsStore.setState({ threads: listHere.filter((x) => x.id !== 'b'), activeId: 'a' }));
    await settle();
    expect(window.history.state).toEqual(start);
  });

  it('steps left over from before a reload are dropped on load', async () => {
    const start = window.history.state;
    window.history.pushState({ octoBack: 1 }, '');
    window.history.pushState({ octoBack: 2 }, '');
    render(<App />);
    await settle();
    expect(window.history.state).toEqual(start);
    await openChat('Second');
    await back();
    expect(title()).toContain('First');
  });

  it('an open sheet still closes on back after the screen was wide for a while', async () => {
    const subs = new Set<() => void>();
    const change = () => subs.forEach((f) => f());
    let wide = false;
    window.matchMedia = ((q: string) => ({
      get matches() {
        return !wide;
      },
      media: q,
      addEventListener: (_: string, cb: () => void) => subs.add(cb),
      removeEventListener: (_: string, cb: () => void) => subs.delete(cb),
    })) as unknown as typeof window.matchMedia;
    render(<App />);
    const start = window.history.state;
    await userEvent.click(screen.getByRole('button', { name: 'Files' }));
    act(() => ((wide = true), change()));
    await settle();
    act(() => ((wide = false), change()));
    await settle();
    expect(screen.getByRole('button', { name: 'Close files' })).toBeInTheDocument();
    await back();
    expect(screen.queryByRole('button', { name: 'Close files' })).toBeNull();
    expect(window.history.state).toEqual(start);
  });

  it('a page opened as a keeper of Private copies is one again after back', async () => {
    render(<App />);
    act(() => useViewStore.getState().openDevice('pc', 'overview', true));
    act(() => useViewStore.getState().setTab('chats'));
    await settle();
    await back();
    expect(useViewStore.getState().page).toMatchObject({ device: 'pc', tab: 'overview', keeper: true });
  });

  it('closes an inline question, not the page it is on', async () => {
    const onNo = vi.fn();
    render(<><App /><Confirm tone="remove" title="Remove?" yes="Remove" onYes={() => {}} onNo={onNo}>x</Confirm></>);
    await settle();
    await back();
    expect(onNo).toHaveBeenCalledTimes(1);
  });

  it('a new chat that is made while the menu is open: back closes the menu first', async () => {
    let land = () => {};
    render(<App />);
    act(() =>
      moveTo(async () => {
        await new Promise<void>((r) => (land = r));
        useThreadsStore.setState((s) => ({ threads: [t('new', 'Fresh'), ...s.threads], activeId: 'new' }));
      }),
    );
    await userEvent.click(screen.getByRole('button', { name: 'Menu' }));
    await act(async () => land());
    await settle();
    await back();
    expect(screen.queryByRole('dialog', { name: 'Menu' })).toBeNull();
    expect(title()).toContain('Fresh');
    await back();
    expect(title()).toContain('First');
  });

  it('does not return to the last chat of this device once it was deleted', async () => {
    vi.spyOn(api, 'deleteThread').mockResolvedValue(undefined as never);
    useThreadsStore.setState({ threads: [listHere[0]], load: vi.fn().mockResolvedValue(undefined) } as never);
    useDevicesStore.setState({ lists: { me: [listHere[0]], pc: listPc } });
    render(<App />);
    act(() => useViewStore.getState().openDevice('me', 'chats'));
    await act(async () => useThreadsStore.getState().remove('a'));
    await settle();
    await back();
    expect(useThreadsStore.getState().activeId).toBeNull();
  });

  it('a preview left open in the sheet closes before the sheet', async () => {
    useFilesStore.setState({ preview: { space: 'public', path: 'a.txt', text: 'hi' } });
    render(<App />);
    await userEvent.click(screen.getByRole('button', { name: 'Files' }));
    await settle();
    await back();
    expect(screen.queryByRole('dialog', { name: 'a.txt' })).toBeNull();
    expect(screen.getByRole('button', { name: 'Close files' })).toBeInTheDocument();
  });

  it('a step to a device that stopped letting this one in is dropped at once', async () => {
    render(<App />);
    const start = window.history.state;
    await openChat('Pc older');
    await openChat('First');
    act(() => useDevicesStore.setState({ access: { pc: { private_files: false, agents: false } } } as never));
    await settle();
    // Only the first chat was left before it, and that one is shown again.
    expect(window.history.state).toEqual(start);
  });

  it('asks for the list of a device once when back returns to it', async () => {
    render(<App />);
    await openChat('Pc older');
    const load = vi.fn(() => new Promise<void>(() => {}));
    useThreadsStore.setState({ load } as never);
    await back();
    expect(load).toHaveBeenCalledTimes(1);
  });

  it('strict mode: steps left over from before a reload are dropped once, not twice', async () => {
    window.history.pushState({ octoBack: 1 }, '');
    window.history.pushState({ octoBack: 2 }, '');
    const go = vi.spyOn(window.history, 'go');
    render(<StrictMode><App /></StrictMode>);
    await settle();
    expect(go).toHaveBeenCalledTimes(1);
    expect(window.history.state).toBeNull();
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
