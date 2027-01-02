import { screen, waitFor, within } from '@testing-library/react';
import decodeQR from 'qr/decode.js';

/** What a scanner reads from a drawn code: `scale` pixels a module. */
export function pixels(svg: Element, scale = 4) {
  const size = Number(svg.getAttribute('viewBox')?.split(' ')[2]) * scale;
  const data = new Uint8ClampedArray(size * size * 4).fill(255);
  for (const m of (svg.querySelector('path')?.getAttribute('d') ?? '').matchAll(/M(\d+) (\d+)/g)) {
    for (let y = 0; y < scale; y++) {
      for (let x = 0; x < scale; x++) {
        const at = ((Number(m[2]) * scale + y) * size + Number(m[1]) * scale + x) * 4;
        data.fill(0, at, at + 3);
      }
    }
  }
  return { width: size, height: size, data };
}

const QR = { name: 'QR code to add a device' };

/** The pairing code on the screen, read from its QR code; null when none is shown. */
export function shownCode(within_: HTMLElement = document.body): string | null {
  const svg = within(within_).queryByRole('img', QR);
  return svg && decodeQR(pixels(svg));
}

export async function findCode(code: string, options?: { timeout: number }) {
  await screen.findByRole('img', QR, options);
  await waitFor(() => {
    if (shownCode() !== code) throw new Error(`the code shown is ${shownCode()}`);
  }, options);
}
