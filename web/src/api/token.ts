/**
 * A node on a server is opened through SSH as `http://127.0.0.1:<port>/#token=<token>`. The part
 * after `#` never leaves the browser. It stays in the address, so that a reload still has it.
 */
export function takeToken(): void {
  const w = window as { __OCTO_TOKEN__?: string };
  const token = /^#token=([A-Za-z0-9]+)$/.exec(window.location.hash)?.[1];
  if (token) w.__OCTO_TOKEN__ ??= token;
}
