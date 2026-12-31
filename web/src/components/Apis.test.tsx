import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { SettingsModal } from './SettingsModal';

const home = { id: 'a1', name: 'Home', url: 'http://127.0.0.1:11434/v1', key: 'sk-...1234', model: 'qwen3', is_local: true };
const base = { ollama_url: 'http://127.0.0.1:11434', openrouter_api_key: null, history_char_budget: 24000, node_name: 'Home', suggested_name: 'devbox' };
const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });

let apis: (typeof home)[];
let sent: { url: string; method?: string; body?: unknown }[];
let checked: () => Response;

beforeEach(() => {
  apis = [home];
  sent = [];
  checked = () => json([{ id: 'qwen3' }, { id: 'llama' }]);
  vi.stubGlobal('fetch', vi.fn(async (url: string, init?: RequestInit) => {
    if (url.startsWith('/api/settings/apis')) {
      sent.push({ url, method: init?.method, body: init?.body ? JSON.parse(init.body as string) : undefined });
      if (url.endsWith('/check')) return checked();
      apis = init?.method === 'DELETE' ? [] : [...apis, { ...home, id: 'n', name: 'New one', is_local: false }];
      return json({ ...base, apis });
    }
    if (url === '/api/settings') return json({ ...base, apis });
    if (url === '/api/network') return json({ joined: false, name: null, relay_host: null, devices: 1 });
    return json({}, 404);
  }));
});
afterEach(() => vi.unstubAllGlobals());

const field = (name: string) => screen.getByLabelText(name, { selector: 'form input' });
const button = (name: string | RegExp) => screen.getByRole('button', { name });

describe('APIs in Settings', () => {
  it('lists an API with where it may be used', async () => {
    render(<SettingsModal onClose={() => {}} />);
    expect(await screen.findByRole('button', { name: /Home.*qwen3.*Public, Private/ })).toBeInTheDocument();
  });

  it('adds one', async () => {
    render(<SettingsModal onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: 'Add an API' }));
    expect(button('Save')).toBeDisabled();
    await userEvent.type(field('Name'), 'New one');
    await userEvent.type(field('Address'), 'https://api.example.com/v1');
    await userEvent.type(field('Key'), 'sk-1');
    await userEvent.type(field('Model'), 'big');
    await userEvent.click(button('Save'));
    expect(await screen.findByRole('button', { name: /New one/ })).toBeInTheDocument();
    expect(sent).toEqual([{ url: '/api/settings/apis', method: 'POST', body: { name: 'New one', url: 'https://api.example.com/v1', key: 'sk-1', model: 'big' } }]);
    expect(screen.queryByRole('form')).toBeNull();
  });

  it('tests without saving, and an untouched key is not sent', async () => {
    render(<SettingsModal onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: /Home/ }));
    expect(field('Key')).toHaveValue('');
    await userEvent.click(button('Test'));
    expect(await screen.findByText('2 models')).toBeInTheDocument();
    expect(sent[0].url).toBe('/api/settings/apis/check');
    expect(sent[0].body).toEqual({ id: 'a1', name: 'Home', url: home.url, model: 'qwen3' });
    checked = () => json({ error: 'bad key' }, 502);
    await userEvent.click(button('Test'));
    expect(await screen.findByRole('alert')).toHaveTextContent('bad key');
  });

  it('removes one after a second click', async () => {
    render(<SettingsModal onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: /Home/ }));
    await userEvent.click(button('Remove'));
    expect(sent).toEqual([]);
    await userEvent.click(button('Remove for good'));
    await screen.findByRole('button', { name: 'Add an API' });
    expect(sent).toEqual([{ url: '/api/settings/apis/a1', method: 'DELETE', body: undefined }]);
    expect(screen.queryByRole('button', { name: /Home/ })).toBeNull();
  });
});
