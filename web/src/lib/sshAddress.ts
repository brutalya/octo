export interface Address {
  user: string;
  host: string;
  port: number;
}

/** `user@host[:port]`, IPv6 with or without brackets; null when it is not one. */
export function parseAddress(text: string): Address | null {
  const s = text.trim();
  const at = s.lastIndexOf('@');
  if (at < 1 || /\s/.test(s)) return null;
  const user = s.slice(0, at);
  const rest = s.slice(at + 1);
  const bracketed = /^\[([^\]]+)\](?::(\d+))?$/.exec(rest);
  // More than one colon and no brackets: an IPv6 address, which leaves no room for a port.
  const bare = /^[^:[\]]+:[^:[\]]*:[^[\]]*$|^::[^[\]]*$/.test(rest) ? [rest, rest, undefined] : /^([^:[\]]+)(?::(\d+))?$/.exec(rest);
  const m = bracketed ?? bare;
  if (!m?.[1]) return null;
  const port = m[2] === undefined ? 22 : Number(m[2]);
  return port >= 1 && port <= 65535 ? { user, host: m[1], port } : null;
}

export function formatAddress({ user, host, port }: Address): string {
  if (port === 22) return `${user}@${host}`;
  return `${user}@${host.includes(':') ? `[${host}]` : host}:${port}`;
}

/** A fingerprint short enough for a row; both ends stay readable. */
export function shortKey(fingerprint: string): string {
  const [kind, key = ''] = fingerprint.split(/:(.*)/s);
  return key.length > 12 ? `${kind}:${key.slice(0, 4)}…${key.slice(-4)}` : fingerprint;
}
