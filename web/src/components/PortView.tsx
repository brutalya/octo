import { useCallback, useRef, useState, type FormEvent } from 'react';
import { ChevronLeft, ExternalLink as OpenIcon, RotateCw } from 'lucide-react';
import { ExternalLink, inApp } from './ExternalLink';
import { SecretDialog } from './SecretDialog';
import { Spinner } from './Spinner';
import { SshForm } from './SshForm';
import { btn } from '../lib/cardStyles';
import { frameBack, frameMoved, frameStarted, useCanGoBack } from '../lib/frames';
import { useSshStore, type SshDevice } from '../stores/ssh';
import { usePortsStore, type PortTab } from '../stores/ports';

const store = usePortsStore.getState;
let views = 0;
const icon = 'flex h-8 w-8 shrink-0 items-center justify-center rounded-lg text-slate-700 hover:bg-slate-100 disabled:text-slate-300 disabled:hover:bg-transparent max-md:h-11 max-md:w-11';

/** What the page may do. It must not replace Octo itself: top navigation is left out. */
const SANDBOX = 'allow-scripts allow-same-origin allow-forms allow-modals allow-downloads';
/** The Android app has one window: a new one a page asks for could take the place of Octo. */
const sandbox = () => (inApp() && /android/i.test(navigator.userAgent) ? SANDBOX : `${SANDBOX} allow-popups allow-popups-to-escape-sandbox`);

/** The page of a web port of the server `d`. A hidden one stays loaded. */
export function PortView({ tab, d, hidden }: { tab: PortTab; d: SshDevice; hidden: boolean }) {
  const { key, port, state, token } = tab;
  const [path, setPath] = useState('/');
  /** What the address shows; null once the page went elsewhere by itself: Octo cannot see where. */
  const [typed, setTyped] = useState<string | null>('/');
  const [visit, setVisit] = useState(0);
  const [editing, setEditing] = useState(false);
  const [view] = useState(() => ++views);
  /** The next load is the first of this frame. */
  const first = useRef(true);
  const born = useCallback((el: HTMLIFrameElement | null) => {
    if (el) first.current = true;
  }, []);

  const load = `${state.kind === 'open' ? state.load : 0}-${visit}`;
  const frame = `${view}-${load}`;
  const canGoBack = useCanGoBack(frame);
  const [shown, setShown] = useState(load);
  if (shown !== load) {
    // A new frame: it starts over at `path`.
    setShown(load);
    setTyped(path);
  }
  const go = (e: FormEvent) => {
    e.preventDefault();
    const to = `/${(typed ?? '').trim().replace(/^\/+/, '')}`;
    setPath(to);
    setTyped(to);
    // The node's page is signed in to anew with every load.
    if (token) void store().connect(key);
    else setVisit((v) => v + 1);
  };
  const loaded = () => {
    if (first.current) {
      first.current = false;
      frameStarted();
      return;
    }
    frameMoved(frame);
    setTyped(null);
  };
  const base = state.kind === 'open' ? `http://${window.location.hostname === 'localhost' ? 'localhost' : '127.0.0.1'}:${state.local}` : null;

  const to = path + (token && !path.includes('#') ? `#token=${token}` : '');

  return (
    <div role="tabpanel" aria-label={`:${port}`} hidden={hidden} className={hidden ? 'hidden' : 'flex min-h-0 flex-1 flex-col'}>
      <div className="flex shrink-0 items-center gap-1.5 border-b border-slate-200 bg-white px-3 py-1.5 max-md:px-1">
        <button
          aria-label="Back"
          disabled={!canGoBack}
          onClick={frameBack}
          className={icon}
        >
          <ChevronLeft size={16} />
        </button>
        <button aria-label="Reload" disabled={state.kind === 'connecting'} onClick={() => void store().connect(key)} className={icon}>
          <RotateCw size={15} />
        </button>
        <form onSubmit={go} className="flex h-9 min-w-0 flex-1 items-center gap-1 rounded-lg border border-slate-200 bg-slate-50 px-2.5 font-mono text-xs focus-within:border-indigo-500 max-md:h-11">
          <span className="shrink-0 text-slate-800">127.0.0.1:{port}</span>
          <input
            aria-label="Path"
            value={typed ?? ''}
            onChange={(e) => setTyped(e.target.value)}
            autoCapitalize="none"
            autoCorrect="off"
            spellCheck={false}
            className="h-full min-w-0 flex-1 bg-transparent text-slate-500 outline-none"
          />
          <span className="shrink-0 font-sans text-slate-400 max-md:hidden">through SSH</span>
        </form>
        {/* A token would stay in the browser's history. */}
        {base && !token && (
          <ExternalLink href={base + path} aria-label="Open in browser" className={`${btn} gap-1.5 max-md:w-11 max-md:px-0`}>
            <OpenIcon size={14} />
            <span className="max-md:hidden">Open in browser</span>
          </ExternalLink>
        )}
      </div>
      {state.kind === 'open' && state.embeds && (
        <iframe
          key={load}
          ref={born}
          title={`Port ${port} of ${d.host.name}`}
          src={`${base}${to}`}
          sandbox={sandbox()}
          onLoad={loaded}
          className="min-h-0 w-full flex-1 border-0 bg-white [color-scheme:light]"
        />
      )}
      {(state.kind !== 'open' || !state.embeds) && (
        <div className="flex flex-1 flex-col items-center justify-center gap-3 px-6 text-center text-sm text-slate-500">
          {state.kind === 'open' && <span role="status">This page does not allow being shown in a tab. Open it in the browser.</span>}
          {(state.kind === 'connecting' || state.kind === 'secret') && (
            <span role="status" className="flex items-center gap-2"><Spinner />Connecting to {d.host.name}</span>
          )}
          {state.kind === 'failed' && (
            <>
              <span role="status" className="text-red-500">{state.problem}</span>
              <span className="flex gap-2">
                {state.access && <button onClick={() => setEditing(true)} className={btn}>Edit SSH access</button>}
                <button onClick={() => void store().connect(key)} className={btn}>Try again</button>
              </span>
            </>
          )}
        </div>
      )}
      {!hidden && state.kind === 'secret' && (
        <SecretDialog
          key={`${state.what}-${String(state.wrong)}`}
          asked={state}
          d={d}
          onSubmit={(v) => void store().connect(key, v)}
          onClose={() => store().dismiss(key)}
        />
      )}
      {editing && (
        <SshForm
          title={`SSH access to ${d.host.name}`}
          edit={d}
          onClose={() => {
            setEditing(false);
            void useSshStore.getState().loadFrom(d.from);
          }}
          onSaved={() => {
            setEditing(false);
            void store().connect(key);
          }}
        />
      )}
    </div>
  );
}
