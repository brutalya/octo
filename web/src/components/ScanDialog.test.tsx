import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { render, screen, waitFor } from '@testing-library/react';
import userEvent from '@testing-library/user-event';
import { JoinForm } from './Pairing';
import { QrCode } from './QrCode';
import { pixels } from '../test/qr';

const CODE = `wss://relay.example.com/relay?key=${'k'.repeat(48)}#${'a'.repeat(52)}`;
const RELAY = 'wss://relay.example.com/relay?key=abc';
let stop: ReturnType<typeof vi.fn>;
let camera: ReturnType<typeof vi.fn>;
/** What the camera looks at; null: nothing. */
let sees: string | null;

function picture() {
  if (!sees) return { width: 100, height: 100, data: new Uint8ClampedArray(100 * 100 * 4).fill(255) };
  const { getByRole, unmount } = render(<QrCode text={sees} label="seen" />);
  const p = pixels(getByRole('img', { name: 'seen', hidden: true }));
  unmount();
  return p;
}

beforeEach(() => {
  sees = null;
  stop = vi.fn();
  camera = vi.fn(async () => ({ getTracks: () => [{ stop }] }));
  vi.stubGlobal('navigator', { ...navigator, mediaDevices: { getUserMedia: camera } });
  vi.stubGlobal('matchMedia', (q: string) => ({ matches: q === '(pointer: coarse)', addEventListener: () => {}, removeEventListener: () => {} }));
  // jsdom has no camera picture and no canvas; the decoder is the real one.
  vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue();
  vi.spyOn(HTMLVideoElement.prototype, 'videoWidth', 'get').mockReturnValue(640);
  vi.spyOn(HTMLVideoElement.prototype, 'videoHeight', 'get').mockReturnValue(480);
  vi.spyOn(HTMLCanvasElement.prototype, 'getContext').mockImplementation((() => ({ drawImage: () => {}, getImageData: picture })) as never);
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function form() {
  const onJoin = vi.fn(async () => true);
  const onRelayCode = vi.fn();
  render(<JoinForm onJoin={onJoin} onRelayCode={onRelayCode} />);
  return { onJoin, onRelayCode };
}
const scan = () => userEvent.click(screen.getByRole('button', { name: 'Scan QR code' }));

describe('Scan QR code', () => {
  it('joins with the code the camera sees and turns the camera off', async () => {
    const { onJoin } = form();
    await scan();
    expect(camera).toHaveBeenCalledWith({ video: { facingMode: 'environment' }, audio: false });
    expect(onJoin).not.toHaveBeenCalled();
    sees = CODE;
    await waitFor(() => expect(onJoin).toHaveBeenCalledWith(CODE), { timeout: 4000 });
    expect(onJoin).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole('dialog')).toBeNull();
    await waitFor(() => expect(stop).toHaveBeenCalled());
  });

  it('goes on past the code of something else', async () => {
    const { onJoin } = form();
    await scan();
    sees = 'https://example.com/menu';
    expect(await screen.findByText('This is not a code from Octo.', {}, { timeout: 4000 })).toBeInTheDocument();
    expect(onJoin).not.toHaveBeenCalled();
    sees = CODE;
    await waitFor(() => expect(onJoin).toHaveBeenCalledWith(CODE), { timeout: 4000 });
  });

  it('a relay code is not joined with: it offers to create a network', async () => {
    const { onJoin, onRelayCode } = form();
    await scan();
    sees = RELAY;
    await userEvent.click(await screen.findByRole('button', { name: 'Create a network with it' }, { timeout: 4000 }));
    expect(onRelayCode).toHaveBeenCalledWith(RELAY);
    expect(onJoin).not.toHaveBeenCalled();
  });

  it('says so when the camera is not allowed; the code can still be pasted', async () => {
    camera.mockRejectedValue(Object.assign(new Error('no'), { name: 'NotAllowedError' }));
    form();
    await scan();
    expect(await screen.findByRole('alert')).toHaveTextContent('Octo may not use the camera');
    await userEvent.click(screen.getByRole('button', { name: 'Close' }));
    expect(screen.getByLabelText('Code from the other device')).toBeInTheDocument();
  });

  it('closing before the camera is ready turns it off as well', async () => {
    let ready: (s: unknown) => void = () => {};
    camera.mockReturnValue(new Promise((r) => { ready = r; }));
    form();
    await scan();
    await userEvent.click(screen.getByRole('button', { name: 'Close' }));
    ready({ getTracks: () => [{ stop }] });
    await waitFor(() => expect(stop).toHaveBeenCalled());
  });

  it('is not offered with a mouse or without a camera API', () => {
    vi.stubGlobal('matchMedia', () => ({ matches: false }));
    form();
    expect(screen.queryByRole('button', { name: 'Scan QR code' })).toBeNull();
  });
});
