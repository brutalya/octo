import decodeQR from 'qr/decode.js';

/** Whether "Scan" is offered: a phone or tablet whose page may use the camera. */
export function canScan(): boolean {
  return typeof navigator.mediaDevices?.getUserMedia === 'function'
    && typeof window.matchMedia === 'function'
    && window.matchMedia('(pointer: coarse)').matches;
}

/** Longest side of the picture that is searched: enough for a code that fills the frame. */
const SIDE = 800;

/** The text of a QR code in the picture the camera shows now; null when there is none. */
export function readFrame(video: HTMLVideoElement, canvas: HTMLCanvasElement): string | null {
  const { videoWidth: w, videoHeight: h } = video;
  const context = canvas.getContext('2d', { willReadFrequently: true });
  if (!w || !h || !context) return null;
  const scale = Math.min(1, SIDE / Math.max(w, h));
  canvas.width = Math.round(w * scale);
  canvas.height = Math.round(h * scale);
  context.drawImage(video, 0, 0, canvas.width, canvas.height);
  try {
    return decodeQR(context.getImageData(0, 0, canvas.width, canvas.height));
  } catch {
    return null; // no code in this picture
  }
}
