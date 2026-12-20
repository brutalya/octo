import { useEffect, useRef, useState } from 'react';
import { Folder, Menu, Plus, ShieldCheck, Zap } from 'lucide-react';
import { useIsPhone, useVisualViewportHeight } from './lib/viewport';
import { Sidebar } from './components/Sidebar';
import { Feed } from './components/Feed';
import { FilesPanel } from './components/FilesPanel';
import { ThreadHeader } from './components/ThreadHeader';
import { NewThreadDialog } from './components/NewThreadDialog';
import { ChatInput } from './components/ChatInput';
import { NamePrompt } from './components/DeviceName';
import { useThreadsStore } from './stores/threads';
import { useChatStore } from './stores/chat';
import { useNodesStore } from './stores/nodes';
import { useDevicesStore } from './stores/devices';
import { useViewStore } from './stores/view';
import { DevicePage } from './components/DevicePage';
import { NODE_KEY } from './api/client';
import { useWakeOnResume } from './lib/wake';
import { deviceLink } from './lib/deviceLink';

export function App() {
  const activeId = useThreadsStore((s) => s.activeId);
  const active = useThreadsStore((s) => s.threads.find((t) => t.id === s.activeId));
  const space = active?.space;
  const noThreads = useThreadsStore((s) => s.threads.length === 0);
  const offline = useNodesStore((s) => s.nodes.some((n) => n.node_id === s.selectedId && !n.online));
  const remote = useNodesStore((s) => s.nodes.find((n) => n.node_id === s.selectedId && !n.is_self)?.name);
  const notice = useNodesStore((s) => s.notice);
  const streaming = useChatStore((s) => (activeId ? s.streaming[activeId] !== undefined : false));

  const page = useViewStore((s) => s.page);
  const pageNode = useNodesStore((s) => (page ? s.nodes.find((n) => n.node_id === page.device) : undefined));

  const phone = useIsPhone();
  const vvHeight = useVisualViewportHeight(phone);
  const [drawer, setDrawer] = useState(false);
  const [sheet, setSheet] = useState(false);
  /**
   * An open drawer stands on its own history entry, so back (Android's back button goes back in
   * the webview) closes it instead of leaving the app. Closing it any other way pops that entry.
   * Focus goes back to the drawer's button only when the drawer was dismissed (X or back), not
   * when a choice in it opened something else.
   */
  const toggle = useRef<HTMLButtonElement | null>(null);
  const menuBtn = useRef<HTMLButtonElement>(null);
  const filesBtn = useRef<HTMLButtonElement>(null);
  /** This app pushed the current drawer entry and has not seen it popped. */
  const pushed = useRef(false);
  /** A history.back() this app made to pop its entry is still on the way. */
  const selfPop = useRef(false);
  const openDrawer = (which: 'menu' | 'files') => {
    // While a pop of ours is pending, the new entry is pushed once it lands (onPop).
    if (!pushed.current) {
      window.history.pushState({ octoDrawer: which }, '');
      pushed.current = true;
    }
    toggle.current = which === 'menu' ? menuBtn.current : filesBtn.current;
    if (which === 'menu') setDrawer(true);
    else setSheet(true);
  };
  const closeDrawer = () => setDrawer(false);
  const dismiss = () => {
    setDrawer(false);
    setSheet(false);
    toggle.current?.focus();
  };
  const open = drawer || sheet;
  const openRef = useRef(open);
  useEffect(() => {
    openRef.current = open;
    if (!open && pushed.current && !selfPop.current) {
      selfPop.current = true;
      window.history.back();
    }
  }, [open]);
  useEffect(() => {
    const onPop = () => {
      if (selfPop.current) {
        selfPop.current = false;
        pushed.current = false;
        // Reopened while the pop was on the way: it gets its own entry now.
        if (openRef.current) {
          window.history.pushState({ octoDrawer: 'open' }, '');
          pushed.current = true;
        }
        return;
      }
      pushed.current = false;
      if (!openRef.current) return;
      setDrawer(false);
      setSheet(false);
      toggle.current?.focus();
    };
    window.addEventListener('popstate', onPop);
    return () => window.removeEventListener('popstate', onPop);
  }, []);
  // A page opened from inside the drawer (Settings > a device) is shown at once.
  const [shownPage, setShownPage] = useState(page);
  if (page !== shownPage) {
    setShownPage(page);
    if (page) setDrawer(false);
  }
  /** The remembered device being reopened on load, until its chats are in (or it is given up). */
  const [connecting, setConnecting] = useState<string | null>(() => {
    try {
      return localStorage.getItem(NODE_KEY);
    } catch {
      return null;
    }
  });
  const connectingName = useNodesStore((s) => s.nodes.find((n) => n.node_id === connecting)?.name);

  useEffect(() => {
    // This device's chats do not wait for the node list (unless another device opens first).
    let remoteFirst = false;
    try {
      remoteFirst = localStorage.getItem(NODE_KEY) !== null;
    } catch {
      // storage unavailable
    }
    if (!remoteFirst) {
      void useThreadsStore.getState().load();
      void useThreadsStore.getState().loadProviders();
    }
    /**
     * The remembered device was reopened and its chats have not loaded yet. The device list can
     * still call it online for a few seconds after it stopped: if its chats do not load twice (a
     * tunnel can drop one request while the device is up), or the list then says it is offline,
     * this device opens instead, as when it was known offline at once.
     */
    let restoring: string | null = null;
    let disposed = false;
    let retry: ReturnType<typeof setTimeout> | undefined;
    const restore = (id: string | null) => {
      restoring = id;
      if (!disposed) setConnecting(id);
    };
    const fallBack = () => {
      const id = restoring;
      restore(null);
      if (!disposed && id !== null && useNodesStore.getState().selectedId === id) useNodesStore.getState().select(null);
    };
    const unsubscribe = useNodesStore.subscribe((s) => {
      if (restoring === null) return;
      if (s.selectedId !== restoring) restore(null); // another device was chosen meanwhile
      else if (s.nodes.some((n) => n.node_id === restoring && !n.online)) fallBack();
    });
    void useNodesStore.getState().load().finally(() => {
      if (disposed) return;
      const selectedId = useNodesStore.getState().selectedId;
      if (selectedId === null) {
        restore(null);
        // The remembered device was offline or turned this one away: this device opens instead.
        if (remoteFirst) {
          void useThreadsStore.getState().load();
          void useThreadsStore.getState().loadProviders();
        }
        return;
      }
      // A stored remote device was restored: its data replaces the local list loaded above.
      useThreadsStore.setState({ threads: [], activeId: null, error: null });
      restore(selectedId);
      const attempt = (retries: number) => {
        void useThreadsStore.getState().load().then(() => {
          if (restoring === null || disposed) return;
          const { threads, error } = useThreadsStore.getState();
          if (useNodesStore.getState().selectedId !== restoring || threads.length > 0 || error === null) {
            restore(null);
          } else if (retries === 0) {
            fallBack();
          } else {
            // Ask the device list first: a device it now reports offline is left at once.
            retry = setTimeout(() => {
              void useNodesStore.getState().load().then(() => {
                if (restoring === null || disposed) return;
                void useThreadsStore.getState().loadProviders();
                attempt(retries - 1);
              });
            }, 1000);
          }
        });
      };
      attempt(1);
      void useThreadsStore.getState().loadProviders();
    });
    const poll = setInterval(() => void useNodesStore.getState().load(), 5000);
    return () => {
      disposed = true;
      clearTimeout(retry);
      unsubscribe();
      clearInterval(poll);
    };
  }, []);

  // Back in front (phone unlocked): check the link at once and refresh what is shown.
  useWakeOnResume(() => {
    // The open thread's stream may have died meanwhile; its run went on on the device (#113).
    const open = useThreadsStore.getState().activeId;
    if (open) void useChatStore.getState().resume(open);
    void useNodesStore.getState().load().then(() => {
      void useThreadsStore.getState().load();
      void useDevicesStore.getState().load();
    });
  });

  // The open device is back: fetch a reply it finished while it could not be reached.
  useEffect(
    () =>
      useNodesStore.subscribe((s, prev) => {
        const online = (st: typeof s) => st.nodes.find((n) => n.node_id === st.selectedId)?.online;
        const open = useThreadsStore.getState().activeId;
        if (open && s.selectedId === prev.selectedId && online(s) === true && online(prev) === false) {
          void useChatStore.getState().resume(open);
        }
      }),
    [],
  );

  useEffect(() => {
    if (activeId && !useChatStore.getState().streaming[activeId]) {
      void useChatStore.getState().load(activeId).catch(() => {});
      void useChatStore.getState().loadApprovals(activeId);
      // A run that goes on without this client's stream (reopened app) is followed to its end.
      void useChatStore.getState().resume(activeId);
    }
  }, [activeId]);

  const start = (
    <div className="flex flex-1 items-center justify-center">
      {connecting !== null ? (
        connectingName && <span className="text-sm text-slate-400">Connecting to {connectingName}</span>
      ) : noThreads && (
        <button
          onClick={() => useThreadsStore.getState().openMenu(true)}
          className="flex items-center gap-2 rounded-md border border-slate-200 bg-white px-3 py-2 text-sm text-slate-600 hover:border-slate-300 hover:text-slate-800"
        >
          <Plus size={16} />
          Start a thread
        </button>
      )}
    </div>
  );

  const chat = !activeId ? start : (
    <>
      <Feed key={`feed-${activeId}`} threadId={activeId} />
      <ChatInput
        key={`input-${activeId}`}
        space={space}
        thread={active ?? undefined}
        title={active?.title}
        streaming={streaming}
        disabled={offline}
        placeholder={active ? `Message ${active.provider}` : undefined}
        onSend={(text, att) => useChatStore.getState().send(activeId, text, att)}
        onStop={() => void useChatStore.getState().stop(activeId)}
      />
    </>
  );

  const body = (
    <>
      {notice && <div className="px-4 pt-2 text-xs text-slate-500">{notice}</div>}
      {page && pageNode ? <DevicePage n={pageNode} tab={page.tab} keeper={page.keeper} seq={page.seq} /> : chat}
    </>
  );
  // The device page replaces the open chat; the chat comes back when the page closes.
  const chatShown = !(page && pageNode);

  if (!phone) {
    return (
      <div className="flex h-full bg-slate-50 text-slate-800">
        <Sidebar />
        <div className="flex min-w-0 flex-1 flex-col">
          {active && chatShown && <ThreadHeader thread={active} />}
          <main className="flex min-h-0 flex-1 flex-col">{body}</main>
        </div>
        <FilesPanel />
        <NewThreadDialog />
        <NamePrompt />
      </div>
    );
  }

  const iconBtn = 'flex h-11 w-11 shrink-0 items-center justify-center rounded-md text-slate-500 hover:bg-slate-100 hover:text-slate-800';
  return (
    <div
      className="flex h-full flex-col bg-slate-50 text-slate-800"
      style={vvHeight ? { height: vvHeight } : undefined}
    >
      <header className="flex h-14 shrink-0 items-center gap-1 border-b border-slate-200 bg-white px-1">
        <button ref={menuBtn} aria-label="Menu" onClick={() => openDrawer('menu')} className={iconBtn}>
          <Menu size={20} />
        </button>
        <div className="flex min-w-0 flex-1 flex-col items-center leading-tight">
          <div className="max-w-full truncate text-sm font-semibold text-slate-800">
            {page && pageNode ? pageNode.name : active ? active.title || 'Untitled' : ''}
          </div>
          {page && pageNode && <div className="max-w-full truncate text-xs text-slate-400">{deviceLink(pageNode)}</div>}
          {!(page && pageNode) && (remote || active) && (
            <div className="flex max-w-full items-center gap-1.5 truncate text-xs text-slate-400">
              {remote && <span className={`h-1.5 w-1.5 shrink-0 rounded-full ${offline ? 'bg-slate-300' : 'bg-emerald-500'}`} />}
              {[remote && `on ${remote}`, active?.provider].filter(Boolean).join(' · ')}
            </div>
          )}
        </div>
        {active && chatShown && (
          <button
            aria-label={`Tool approval: ${active.approval === 'auto' ? 'Auto' : 'Ask'}`}
            onClick={() => void useThreadsStore.getState().setApproval(active.id, active.approval === 'auto' ? 'confirm' : 'auto')}
            className="flex h-11 shrink-0 items-center gap-1 rounded-lg px-2 text-xs text-slate-500 hover:bg-slate-100 hover:text-slate-800"
          >
            {active.approval === 'auto' ? <Zap size={14} /> : <ShieldCheck size={14} />}
            {active.approval === 'auto' ? 'Auto' : 'Ask'}
          </button>
        )}
        <button ref={filesBtn} aria-label="Files" onClick={() => openDrawer('files')} className={iconBtn}>
          <Folder size={20} />
        </button>
      </header>
      <main className="flex min-h-0 min-w-0 flex-1 flex-col pb-[env(safe-area-inset-bottom)]">{body}</main>
      {drawer && (
        <div role="dialog" aria-label="Menu" className="fixed inset-0 z-30 flex bg-white pb-[env(safe-area-inset-bottom)]">
          <Sidebar onNavigate={closeDrawer} onClose={dismiss} />
        </div>
      )}
      {sheet && <FilesPanel sheet onClose={dismiss} onNavigate={() => setSheet(false)} />}
      <NewThreadDialog />
      <NamePrompt />
    </div>
  );
}
