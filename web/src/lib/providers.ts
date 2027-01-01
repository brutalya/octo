import type { ProviderKind } from '../api/types';

export const PROVIDER_NAMES: Record<ProviderKind, string> = {
  claude: 'Claude Code',
  antigravity: 'Antigravity',
  ollama: 'Ollama',
  openrouter: 'OpenRouter',
  api: 'API',
};
