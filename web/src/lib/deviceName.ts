export const MAX_NAME = 64;

/** Why `raw` cannot be a device name, or null when it can (the server trims and checks again). */
export function nameError(raw: string): string | null {
  const n = raw.trim();
  if (!n) return 'Enter a name';
  // eslint-disable-next-line no-control-regex
  if (/[\u0000-\u001f\u007f-\u009f]/.test(n)) return 'The name cannot contain control characters';
  if ([...n].length > MAX_NAME) return `At most ${MAX_NAME} characters`;
  return null;
}
