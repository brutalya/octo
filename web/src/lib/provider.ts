import type { ProviderKind, Thread } from '../api/types';

/** Reached over HTTP: a bare model, not an agent. */
export const isHttp = (k: ProviderKind) => k === 'ollama' || k === 'openrouter' || k === 'api';

/** Who answers in a chat, in a word or two. */
export const answers = (t: Pick<Thread, 'provider' | 'model'>): string => (t.provider === 'api' ? (t.model ?? 'API') : t.provider);
