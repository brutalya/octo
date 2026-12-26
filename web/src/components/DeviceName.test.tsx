import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { NamePrompt } from './DeviceName';
import { nameError } from '../lib/deviceName';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const base = { ollama_url: '', openrouter_api_key: null, history_char_budget: 1, relay_url: null, network_name: null, public_sync: false, private_sync: false, suggested_name: 'devbox' };
let node_name: string | null;
let f: ReturnType<typeof vi.fn>;
const patches = () =>
  f.mock.calls.filter((c) => c[0] === '/api/settings' && (c[1] as RequestInit | undefined)?.method === 'PATCH');
const sent = () => JSON.parse((patches()[0][1] as RequestInit).body as string) as unknown;

beforeEach(() => {
  node_name = null;
  f = vi.fn(async (url: string, init?: RequestInit) => {
    if (url === '/api/settings' && init?.method === 'PATCH') {
      const b = JSON.parse(init.body as string) as { node_name: string };
      node_name = b.node_name;
      return json({ ...base, node_name });
    }
    if (url === '/api/settings') return json({ ...base, node_name });
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

describe('nameError', () => {
  it('accepts 1-64 chars without control characters', () => {
    expect(nameError('Laptop')).toBeNull();
    expect(nameError('a'.repeat(64))).toBeNull();
    expect(nameError('')).not.toBeNull();
    expect(nameError('   ')).not.toBeNull();
    expect(nameError('a'.repeat(65))).not.toBeNull();
    expect(nameError('a\nb')).not.toBeNull();
    expect(nameError('a\u0000b')).not.toBeNull();
  });
});

describe('NamePrompt', () => {
  it('asks for a name, prefilled with the suggestion, when none was chosen', async () => {
    render(<NamePrompt />);
    expect(await screen.findByLabelText('Device name')).toHaveValue('devbox');
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('stays hidden when the device already has a name', async () => {
    node_name = 'Home';
    render(<NamePrompt />);
    await vi.waitFor(() => expect(f).toHaveBeenCalled());
    await new Promise((r) => setTimeout(r, 20));
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('saves the suggestion as is with Save and goes away', async () => {
    render(<NamePrompt />);
    await userEvent.click(await screen.findByRole('button', { name: 'Save' }));
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(sent()).toEqual({ node_name: 'devbox' });
  });

  it('Enter submits the edited name, trimmed', async () => {
    render(<NamePrompt />);
    const field = await screen.findByLabelText('Device name');
    await userEvent.clear(field);
    await userEvent.type(field, '  Tablet {Enter}');
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
    expect(sent()).toEqual({ node_name: 'Tablet' });
  });

  it('refuses an empty or too long name with a message and sends nothing', async () => {
    render(<NamePrompt />);
    const field = await screen.findByLabelText('Device name');
    await userEvent.clear(field);
    await userEvent.type(field, '{Enter}');
    expect(screen.getByRole('alert')).toHaveTextContent('Enter a name');
    await userEvent.type(field, 'x'.repeat(65));
    expect(screen.getByRole('alert')).toHaveTextContent('64');
    expect(screen.getByRole('button', { name: 'Save' })).toBeDisabled();
    expect(patches()).toHaveLength(0);
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });

  it('shows the error and stays open when saving fails', async () => {
    f.mockImplementation(async (_url: string, init?: RequestInit) =>
      init?.method === 'PATCH' ? json({ error: 'nope' }, 400) : json({ ...base, node_name: null }));
    render(<NamePrompt />);
    await userEvent.click(await screen.findByRole('button', { name: 'Save' }));
    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
});
