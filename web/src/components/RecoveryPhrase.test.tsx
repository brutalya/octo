import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { RecoveryPhrase } from './RecoveryPhrase';
import type { NodeInfo } from '../api/types';

const json = (v: unknown, status = 200) => new Response(JSON.stringify(v), { status });
const WORDS = 'abandon orbit canvas silver ladder mango frost pilot velvet harbor quiet ember'.split(' ');
const NEXT = 'zoo year wolf vivid usual trial sun river query pupil open noble'.split(' ');
const nodes: NodeInfo[] = [
  { node_id: 'me', name: 'Home', is_self: true, online: true, trust: null, agents: null },
  { node_id: 'pc', name: 'Pc', is_self: false, online: true, trust: 'full', agents: true, private: 'full' },
];
const MADE = new Date(2026, 11, 16, 12).getTime();
let key: unknown;
let made: unknown;
let saveStatus: number;
let drafts: string[][];
let f: ReturnType<typeof vi.fn>;
const calls = (m: string, u: string) =>
  f.mock.calls.filter((c) => c[0] === u && ((c[1] as RequestInit | undefined)?.method ?? 'GET') === m);
const body = (c: unknown[]) => JSON.parse((c[1] as RequestInit).body as string);

beforeEach(() => {
  key = null;
  made = undefined;
  saveStatus = 200;
  drafts = [WORDS, NEXT];
  f = vi.fn(async (url: string) => {
    if (url === '/api/recovery') return json({ key, made: made === undefined ? (key ? { by: (key as { by: string }).by, ts: MADE } : null) : made, recovery: null, listens: false });
    if (url === '/api/recovery/phrase/draft') return json({ words: drafts.shift() });
    if (url === '/api/recovery/phrase' || url === '/api/recovery/phrase/replace') {
      if (saveStatus !== 200) return json({ error: 'These are not the words shown last: create the phrase again' }, saveStatus);
      key = { id: 'k1', by: 'me', ts: MADE };
      return json({ id: 'k1' });
    }
    return json({}, 404);
  });
  vi.stubGlobal('fetch', f);
});
afterEach(() => vi.unstubAllGlobals());

/** Types the words the check asks for (`Word N`), from `words`. */
async function typeChecked(words: string[], wrong?: number) {
  const inputs = screen.getAllByRole('textbox', { name: /^Word \d+$/ });
  expect(inputs).toHaveLength(3);
  for (const [i, input] of inputs.entries()) {
    const n = Number((input.getAttribute('aria-label') ?? '').slice(5));
    await userEvent.type(input, i === wrong ? 'quit' : words[n - 1]);
  }
}

describe('RecoveryPhrase', () => {
  it('creates the phrase in two steps: nothing is saved before the check', async () => {
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    expect(await screen.findByText('12 words that get you back in if every device is lost.')).toBeInTheDocument();
    await userEvent.click(screen.getByRole('button', { name: 'Create...' }));
    expect(await screen.findByText('Write these words down')).toBeInTheDocument();
    const list = screen.getByRole('list', { name: 'Recovery phrase' });
    expect(list.querySelectorAll('li')).toHaveLength(12);
    expect(list).toHaveTextContent('1abandon');
    expect(list).toHaveTextContent('12ember');
    await userEvent.click(screen.getByRole('button', { name: 'I wrote them down' }));
    expect(screen.queryByText('abandon')).not.toBeInTheDocument();
    expect(calls('POST', '/api/recovery/phrase')).toHaveLength(0);
    const save = screen.getByRole('button', { name: 'Save phrase' });
    expect(save).toBeDisabled();
    await typeChecked(WORDS);
    expect(save).toBeEnabled();
    await userEvent.click(save);
    expect(body(calls('POST', '/api/recovery/phrase')[0])).toEqual({ words: WORDS.join(' ') });
    expect(await screen.findByText('Made 16 Dec on Home. Gets you back in if every device is lost.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Replace...' })).toBeInTheDocument();
  });

  it('a wrong word is named and keeps Save off; the words can be shown again', async () => {
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    await userEvent.click(await screen.findByRole('button', { name: 'Create...' }));
    await userEvent.click(await screen.findByRole('button', { name: 'I wrote them down' }));
    await typeChecked(WORDS, 2);
    const third = screen.getAllByRole('textbox', { name: /^Word \d+$/ })[2].getAttribute('aria-label');
    expect(screen.getByText(`${third} does not match.`)).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save phrase' })).toBeDisabled();
    await userEvent.click(screen.getByRole('button', { name: 'Show words again' }));
    expect(screen.getByRole('list', { name: 'Recovery phrase' })).toHaveTextContent('1abandon');
    // The same words, not new ones.
    expect(calls('POST', '/api/recovery/phrase/draft')).toHaveLength(1);
  });

  it('cancel drops the words and saves nothing', async () => {
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    await userEvent.click(await screen.findByRole('button', { name: 'Create...' }));
    await screen.findByText('Write these words down');
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByText('Write these words down')).not.toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Create...' })).toBeInTheDocument();
    expect(calls('POST', '/api/recovery/phrase')).toHaveLength(0);
  });

  it('copy puts the words on the clipboard', async () => {
    const writeText = vi.fn(async () => undefined);
    vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    await userEvent.click(await screen.findByRole('button', { name: 'Create...' }));
    await userEvent.click(await screen.findByRole('button', { name: 'Copy' }));
    expect(writeText).toHaveBeenCalledWith(WORDS.join(' '));
  });

  it('says which device made the phrase', async () => {
    key = { id: 'k0', by: 'pc', ts: MADE };
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    expect(await screen.findByText('Made 16 Dec on Pc. Gets you back in if every device is lost.')).toBeInTheDocument();
  });

  it('a phrase made elsewhere whose key has not come yet: no Create, no Replace', async () => {
    made = { by: 'pc', ts: MADE };
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    expect(await screen.findByText('Made 16 Dec on Pc. Gets you back in if every device is lost.')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Create...' })).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Replace...' })).not.toBeInTheDocument();
  });

  it('a second click while the words are on their way asks for them once', async () => {
    let release: () => void = () => undefined;
    const slow = new Promise<void>((r) => (release = r));
    const inner = f.getMockImplementation() as (u: string) => Promise<Response>;
    f.mockImplementation(async (u: string) => {
      if (u === '/api/recovery/phrase/draft') await slow;
      return inner(u);
    });
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    const create = await screen.findByRole('button', { name: 'Create...' });
    await userEvent.click(create);
    await userEvent.click(create);
    release();
    expect(await screen.findByText('Write these words down')).toBeInTheDocument();
    expect(calls('POST', '/api/recovery/phrase/draft')).toHaveLength(1);
  });

  it('replace asks first, then goes the same two steps', async () => {
    key = { id: 'k0', by: 'pc', ts: MADE };
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    await userEvent.click(await screen.findByRole('button', { name: 'Replace...' }));
    screen.getByRole('alertdialog', { name: 'Replace the recovery phrase?' });
    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
    await userEvent.keyboard('{Enter}');
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
    expect(calls('POST', '/api/recovery/phrase/draft')).toHaveLength(0);
    await userEvent.click(screen.getByRole('button', { name: 'Replace...' }));
    await userEvent.click(screen.getByRole('button', { name: 'Replace' }));
    await userEvent.click(await screen.findByRole('button', { name: 'I wrote them down' }));
    await typeChecked(WORDS);
    await userEvent.click(screen.getByRole('button', { name: 'Save phrase' }));
    expect(body(calls('POST', '/api/recovery/phrase/replace')[0])).toEqual({ words: WORDS.join(' ') });
    expect(calls('POST', '/api/recovery/phrase')).toHaveLength(0);
    expect(await screen.findByText(/^Made 16 Dec on Home\./)).toBeInTheDocument();
  });

  it('a refused save says why and keeps the check open', async () => {
    saveStatus = 409;
    render(<RecoveryPhrase nodes={nodes} selfName="Home" />);
    await userEvent.click(await screen.findByRole('button', { name: 'Create...' }));
    await userEvent.click(await screen.findByRole('button', { name: 'I wrote them down' }));
    await typeChecked(WORDS);
    await userEvent.click(screen.getByRole('button', { name: 'Save phrase' }));
    expect(await screen.findByText('These are not the words shown last: create the phrase again')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Save phrase' })).toBeInTheDocument();
  });
});
