import type { SshCheck } from '../api/types';

/** Why there is no connection to a server. */
export type NotSignedIn =
  | { kind: 'secret'; what: 'password' | 'passphrase'; wrong: boolean }
  /** `access`: how the server is signed in to has to change first. */
  | { kind: 'failed'; problem: string; access: boolean };

/** `password`: one was given for this once. `other`: what is wrong when the sign-in is not. */
export function failure(c: SshCheck, password: boolean, other: string): NotSignedIn {
  const failed = (problem: string, access = true): NotSignedIn => ({ kind: 'failed', problem, access });
  switch (c.state) {
    case 'needs_password':
      return { kind: 'secret', what: 'password', wrong: false };
    case 'needs_passphrase':
      return { kind: 'secret', what: 'passphrase', wrong: c.wrong };
    case 'auth_failed':
      return password ? { kind: 'secret', what: 'password', wrong: true } : failed('The server did not accept this sign-in');
    case 'unknown_key':
      return failed('The key of this server is not confirmed yet');
    case 'changed_key':
      return failed('The server has a different key than the one saved');
    case 'key_unreadable':
      return failed('The key file is missing or is not a private key');
    case 'unreachable':
      return failed(c.error, false);
    case 'ok':
      return failed(other, false);
  }
}
