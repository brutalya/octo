import { useEffect, useRef, useState } from 'react';
import { api } from '../api/client';
import { errMsg } from './format';
import type { Address } from './sshAddress';
import type { SshAuthInput, SshCheck, SshHost } from '../api/types';

/** A server as the form has it. */
export interface Draft {
  address: Address;
  kind: 'key' | 'password';
  path: string;
  password: string;
}

/** What the user is asked, or told, before the server is added. */
export type Step =
  | { kind: 'form'; problem?: string }
  | { kind: 'trust'; fingerprint: string }
  | { kind: 'changed'; trusted: string; fingerprint: string }
  | { kind: 'password' }
  | { kind: 'passphrase'; wrong: boolean }
  | { kind: 'ok'; found: Extract<SshCheck, { state: 'ok' }> };

const sameServer = (a: Address, h: SshHost) => a.host === h.host && a.port === h.port;

/** Whether `d` signs in as the saved host does, so that its saved password can be used. */
export const asSaved = (d: Draft, h: SshHost) => sameServer(d.address, h) && d.address.user === h.user
  && (d.kind === 'key' ? h.auth.kind === 'key' && h.auth.path === d.path.trim() : h.auth.kind === 'password' && d.password === '');

/**
 * Connects as the form says, from `via` (`undefined`: that device is gone, so nothing is sent),
 * asking what is missing. Only a new key for an unchanged entry is saved by it.
 */
export function useSshCheck(via: string | null | undefined, saved: SshHost | null) {
  const [step, setStep] = useState<Step>({ kind: 'form' });
  const [busy, setBusy] = useState(false);
  /** The key the user confirmed here for the server of the last check. */
  const [hostKey, setHostKey] = useState<string | null>(null);
  /** The key its entry has now. */
  const [storedKey, setStoredKey] = useState(saved?.host_key ?? null);
  /** Grows with every check and reset: an answer to an older one is dropped. */
  const run = useRef(0);
  useEffect(() => () => {
    run.current += 1;
  }, []);

  /** The form changed: what was found is not about it any more. The confirmed key stays for the same server. */
  const reset = (server: 'same' | 'other') => {
    run.current += 1;
    setBusy(false);
    if (server === 'other') setHostKey(null);
    setStep({ kind: 'form' });
  };

  const check = async (d: Draft, opts: { trust?: string; passphrase?: string } = {}) => {
    if (via === undefined) return;
    const mine = ++run.current;
    const confirmed = opts.trust ?? hostKey;
    const key = confirmed ?? (saved && sameServer(d.address, saved) ? storedKey : null);
    setBusy(true);
    let next: Step;
    try {
      // Signed in to as saved: the device that has the entry (and its password) tries it as it is.
      const own = saved !== null && asSaved(d, saved) ? saved : null;
      if (own && key !== null && key !== storedKey) {
        await api.sshTrust(via, own.id, key, storedKey ?? undefined);
        setStoredKey(key);
        if (run.current !== mine) return;
      }
      const auth: SshAuthInput = d.kind === 'key' ? { kind: 'key', path: d.path.trim() } : { kind: 'password', password: d.password || undefined };
      const r = own
        ? await api.sshCheckHost(via, own.id, opts.passphrase)
        : await api.sshCheck(via, { ...d.address, auth, host_key: key, secret: opts.passphrase });
      next = stepOf(r);
    } catch (e) {
      next = { kind: 'form', problem: errMsg(e) };
    }
    if (run.current !== mine) return;
    setHostKey(confirmed);
    setStep(next);
    setBusy(false);
  };

  const back = () => {
    run.current += 1;
    setBusy(false);
    setStep({ kind: 'form' });
  };

  return { step, busy, hostKey, check, reset, back };
}

function stepOf(r: SshCheck): Step {
  switch (r.state) {
    case 'ok':
      return { kind: 'ok', found: r };
    case 'unknown_key':
      return { kind: 'trust', fingerprint: r.fingerprint };
    case 'changed_key':
      return { kind: 'changed', trusted: r.trusted, fingerprint: r.fingerprint };
    case 'needs_password':
      return { kind: 'password' };
    case 'needs_passphrase':
      return { kind: 'passphrase', wrong: r.wrong };
    case 'key_unreadable':
      return { kind: 'form', problem: 'The key file is missing or is not a private key' };
    case 'auth_failed':
      return { kind: 'form', problem: 'The server did not accept this sign-in' };
    case 'unreachable':
      return { kind: 'form', problem: r.error };
  }
}
