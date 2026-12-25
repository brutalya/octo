/** How much of a file tells whether it is text. */
export const HEAD_BYTES = 8192;

/** Documents that may begin like text but are not for reading as such. */
const DOCUMENT_RE = /\.(pdf|rtf|ps|eps)$/i;

/** True when a file that begins with `head` (its first `HEAD_BYTES`) cannot be shown as text. */
export function isBinary(path: string, head: Uint8Array): boolean {
  if (DOCUMENT_RE.test(path)) return true;
  if (head.includes(0)) return true;
  try {
    // `stream`: a character cut at the end of `head` is not an error
    new TextDecoder('utf-8', { fatal: true }).decode(head, { stream: true });
    return false;
  } catch {
    return true;
  }
}
