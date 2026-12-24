import type { SshAuth } from './SshAuth';

/** How a server is signed in to, as sent: a password is saved only when it is given on add or change. */
export type SshAuthInput = Extract<SshAuth, { kind: 'key' }> | { kind: 'password'; password?: string };

export interface SshServer {
  user: string;
  host: string;
  port: number;
  auth: SshAuthInput;
}
