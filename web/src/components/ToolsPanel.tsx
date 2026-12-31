import { useState } from 'react';
import { useThreadsStore } from '../stores/threads';
import type { Mode, Thread } from '../api/types';

/** The modules Octo brings and their actions, each with the mode it has unless another is set. */
const MODULES: { key: string; name: string; actions: [string, Mode][] }[] = [
  { key: 'products', name: 'Products', actions: [['find', 'auto'], ['add', 'ask'], ['change', 'ask']] },
];
const MODES: [Mode, string][] = [
  ['ask', 'Ask'],
  ['auto', 'Auto'],
  ['off', 'Off'],
];

/** What the model may do in this chat, action by action. */
export function ToolsPanel({ thread }: { thread: Thread }) {
  const setTools = useThreadsStore((s) => s.setTools);
  // each change sends all modes of its module, so one has to be stored before the next
  const [saving, setSaving] = useState(false);
  const tools = thread.tools ?? {};

  const pick = async (m: (typeof MODULES)[number], action: string, mode: Mode) => {
    const modes: Record<string, Mode> = Object.fromEntries(m.actions.map(([a, usual]) => [a, modeOf(m.key, a, usual)]));
    modes[action] = mode;
    // a module with nothing left is not named at all
    const used = Object.values(modes).some((x) => x !== 'off');
    const others = Object.entries(tools).filter(([key]) => key !== m.key);
    const next = Object.fromEntries(used ? [...others, [m.key, modes]] : others);
    setSaving(true);
    await setTools(thread.id, next);
    setSaving(false);
  };
  const modeOf = (key: string, action: string, usual: Mode): Mode => (tools[key] ? (tools[key][action] ?? usual) : 'off');

  return (
    <section aria-label="Tools of this chat" className="flex flex-col gap-3 rounded-2xl border border-slate-200 bg-slate-50 p-4 text-sm">
      {MODULES.flatMap((m) =>
        m.actions.map(([action, usual]) => {
          const mode = modeOf(m.key, action, usual);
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
                    disabled={saving}
                    aria-pressed={mode === value}
                    onClick={() => mode !== value && void pick(m, action, value)}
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
