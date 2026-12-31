import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { SettingsModal } from './SettingsModal';
import { useThreadsStore } from '../stores/threads';
import { setNodeBase } from '../api/client';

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
    if (url === '/api/providers') {
      return json(apis.map((a) => ({ kind: 'api', installed: true, version: null, is_local: a.is_local, connection: { id: a.id, name: a.name, model: a.model } })));
    }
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

  it('a saved or removed API is at once in or out of the assistants for a new chat', async () => {
    useThreadsStore.setState({ providers: [] });
    const names = () => useThreadsStore.getState().providers.map((p) => p.connection?.name);
    render(<SettingsModal onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: /Home/ }));
    await userEvent.click(button('Save'));
    await waitFor(() => expect(names()).toEqual(['Home', 'New one']));
    await userEvent.click(button(/Home/));
    await userEvent.click(button('Remove'));
    await userEvent.click(button('Remove for good'));
    await waitFor(() => expect(names()).toEqual([]));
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

  it('a key typed and cleared again is untouched', async () => {
    render(<SettingsModal onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: /Home/ }));
    await userEvent.type(field('Key'), 'x');
    await userEvent.clear(field('Key'));
    await userEvent.click(button('Save'));
    expect(sent[0].body).not.toHaveProperty('key');
  });

  it('another address needs the key again, and the form shows it', async () => {
    render(<SettingsModal onClose={() => {}} />);
    await userEvent.click(await screen.findByRole('button', { name: /Home/ }));
    expect(field('Key')).toHaveAttribute('placeholder', 'sk-...1234');
    await userEvent.type(field('Address'), '/');
    expect(field('Key')).toHaveAttribute('placeholder', 'sk-...1234');
    await userEvent.type(field('Address'), 'x');
    expect(field('Key')).toHaveAttribute('placeholder', 'Enter the key again');
  });

  it('stays on this device while another one is open', async () => {
    setNodeBase('other');
    try {
      render(<SettingsModal onClose={() => {}} />);
      await userEvent.click(await screen.findByRole('button', { name: /Home/ }));
      await userEvent.click(button('Test'));
      await screen.findByText('2 models');
      await userEvent.click(button('Save'));
      await userEvent.click(await screen.findByRole('button', { name: /Home/ }));
      await userEvent.click(button('Remove'));
      await userEvent.click(button('Remove for good'));
      await waitFor(() => expect(sent.map((x) => x.url)).toEqual(['/api/settings/apis/check', '/api/settings/apis', '/api/settings/apis/a1']));
    } finally {
      setNodeBase(null);
    }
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
