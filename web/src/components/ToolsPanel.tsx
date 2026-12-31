import { useThreadsStore } from '../stores/threads';
import type { Mode, Thread } from '../api/types';

/** The modules Octo brings and their actions. */
const MODULES = [{ key: 'products', name: 'Products', actions: ['find', 'add', 'change'] }];
const MODES: [Mode, string][] = [
  ['ask', 'Ask'],
  ['auto', 'Auto'],
  ['off', 'Off'],
];

/** What the model may do in this chat, action by action. */
export function ToolsPanel({ thread }: { thread: Thread }) {
  const setTools = useThreadsStore((s) => s.setTools);
  return (
    <section aria-label="Tools of this chat" className="flex flex-col gap-3 rounded-2xl border border-slate-200 bg-slate-50 p-4 text-sm">
      {MODULES.flatMap((m) =>
        m.actions.map((action) => {
          const mode = thread.tools?.[m.key]?.[action] ?? 'off';
          return (
            <div key={m.key + action} className="flex items-center gap-3">
              <span className="min-w-0 flex-1 truncate text-slate-800">
                <span className="text-indigo-500">{m.name}</span> {action}
              </span>
              <div role="group" aria-label={`${m.name} ${action}`} className="flex shrink-0 overflow-hidden rounded-xl border border-slate-200">
                {MODES.map(([value, label]) => (
                  <button
                    key={value}
                    type="button"
                    aria-pressed={mode === value}
                    onClick={() => mode !== value && void setTools(thread.id, { [m.key]: { [action]: value } })}
                    className={`h-9 px-3 text-[13px] max-md:h-11 ${mode === value ? 'bg-slate-200 text-slate-800' : 'text-slate-500 hover:text-slate-800'}`}
                  >
                    {label}
                  </button>
                ))}
              </div>
            </div>
          );
        }),
      )}
    </section>
  );
}
