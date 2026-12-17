import { describe, it, expect, vi, beforeEach, afterEach, type Mock } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { Recover } from './Recover';

const PHRASE = 'abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about';
let answer: () => Promise<Response>;
let f: ReturnType<typeof vi.fn>;
let joined: Mock<() => void>;

beforeEach(() => {
  answer = async () => new Response(null, { status: 204 });
  f = vi.fn(async (url: string) => (url === '/api/recovery/join' ? answer() : new Response('{}', { status: 404 })));
  vi.stubGlobal('fetch', f);
  joined = vi.fn<() => void>();
});
afterEach(() => vi.unstubAllGlobals());

const show = (relay = 'relay.example.com?key=abc') => render(<Recover relay={relay} onJoined={joined} />);
const word = (n: number) => screen.getByLabelText(`Word ${n}`);
const paste = (n: number, text: string) =>
  fireEvent.paste(word(n), { clipboardData: { getData: () => text } });
const go = () => screen.getByRole('button', { name: 'Get back in' });
const sent = () => f.mock.calls.filter((c) => c[0] === '/api/recovery/join');

describe('Recover', () => {
  it('twelve word boxes and the relay this device knew; nothing to send until all twelve are in', () => {
    show();
    for (let n = 1; n <= 12; n++) expect(word(n)).toHaveValue('');
    expect(screen.getByLabelText('Relay')).toHaveValue('relay.example.com?key=abc');
    expect(go()).toBeDisabled();
    expect(screen.getByText('This device joins with full access to Private and can manage devices.')).toBeInTheDocument();
  });

  it('all twelve words pasted into the first box fill every box', () => {
    show();
    paste(1, `  ${PHRASE.toUpperCase()}\n`);
    expect(word(1)).toHaveValue('abandon');
    expect(word(12)).toHaveValue('about');
    expect(go()).toBeEnabled();
  });

  it('a word that is not in the list is named, and nothing can be sent', async () => {
    show();
    paste(1, PHRASE.replace(/^((?:\S+ ){5})\S+/, '$1mangoo'));
    expect(screen.getByText('These are not 12 recovery words')).toBeInTheDocument();
    expect(screen.getByText('Word 6 is not in the word list.')).toBeInTheDocument();
    expect(go()).toBeDisabled();
    await userEvent.clear(word(6));
    await userEvent.type(word(6), 'abandon');
    expect(screen.queryByText('These are not 12 recovery words')).toBeNull();
  });

  it('sends the words and the relay, looks for a device while it waits, and is in when it answers', async () => {
    let done: (r: Response) => void = () => undefined;
    answer = () => new Promise<Response>((r) => (done = r));
    show();
    paste(1, PHRASE);
    await userEvent.click(go());
    expect(screen.getByText('Looking for a device of your network...')).toBeInTheDocument();
    expect(JSON.parse(sent()[0][1].body as string)).toEqual({ relay_url: 'wss://relay.example.com/relay?key=abc', words: PHRASE });
    done(new Response(null, { status: 204 }));
    await waitFor(() => expect(joined).toHaveBeenCalledTimes(1));
  });

  it('no device answered: says what to check, and the words stay', async () => {
    answer = async () => new Response(JSON.stringify({ error: 'No device of the network answered for this recovery phrase' }), { status: 404 });
    show();
    paste(1, PHRASE);
    await userEvent.click(go());
    expect(await screen.findByText('No device of this network answered')).toBeInTheDocument();
    expect(screen.getByText('Check the relay address, or turn on a device of the network (a store counts) and try again.')).toBeInTheDocument();
    expect(word(12)).toHaveValue('about');
    expect(go()).toBeEnabled();
    expect(joined).not.toHaveBeenCalled();
  });

  it('words the server does not take as a phrase: a word is wrong or out of order', async () => {
    answer = async () => new Response(JSON.stringify({ error: 'Those are not the words of a recovery phrase' }), { status: 400 });
    show();
    paste(1, PHRASE);
    await userEvent.click(go());
    expect(await screen.findByText('These are not 12 recovery words')).toBeInTheDocument();
    expect(screen.getByText('A word is wrong or out of order.')).toBeInTheDocument();
  });

  it('Cancel stops looking and goes back to the words, with no error', async () => {
    answer = () => new Promise<Response>(() => undefined);
    f.mockImplementation(async (_: string, init?: RequestInit) =>
      new Promise<Response>((_, reject) =>
        init?.signal?.addEventListener('abort', () => reject(new DOMException('aborted', 'AbortError'))),
      ),
    );
    show();
    paste(1, PHRASE);
    await userEvent.click(go());
    await userEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    expect(screen.queryByText('Looking for a device of your network...')).toBeNull();
    expect(go()).toBeEnabled();
    expect(screen.queryByRole('alert')).toBeNull();
    expect(joined).not.toHaveBeenCalled();
  });

  it('a relay that is not a relay address keeps the button off', async () => {
    show('');
    paste(1, PHRASE);
    expect(go()).toBeDisabled();
    await userEvent.type(screen.getByLabelText('Relay'), 'relay.example.com?key=abc');
    expect(go()).toBeEnabled();
  });
});
