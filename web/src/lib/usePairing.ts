import { useEffect, useRef, useState } from 'react';
import { api } from '../api/client';
import { useNodesStore } from '../stores/nodes';
import { errMsg } from './format';
import type { PairingPending } from '../api/types';

type Mode =
  | { kind: 'idle' }
  | { kind: 'invite'; code: string; expires: number }
  | { kind: 'joining' }
  /** This side decided; waiting for the other device to finish. */
  | { kind: 'finishing' };

interface Options {
  setError: (e: string | null) => void;
  /** A join started before is still running: its outcome belongs on the join form. */
  onJoining?: () => void;
  /** The pairing ended; `error` says why it failed. */
  onEnd: (error: string | null) => void;
}

/** This device's pairing, one it started before (elsewhere in the UI) included. */
export function usePairing({ setError, onJoining = () => {}, onEnd }: Options) {
  const [mode, setMode] = useState<Mode>({ kind: 'idle' });
  /** False until a pairing that already runs would be known. */
  const [known, setKnown] = useState(false);
  /** A code is being asked for. */
  const [asking, setAsking] = useState(false);
  /** A code was asked for or a pairing ran while this is shown. */
  const [tried, setTried] = useState(false);
  const [pending, setPending] = useState<PairingPending | null>(null);
  const [left, setLeft] = useState(0);
  const [trustPrivate, setTrustPrivate] = useState(false);
  const [allowAgents, setAllowAgents] = useState(false);
  const seen = useRef(false);
  // The effects below outlive a render: they call what the last one passed.
  const latest = useRef({ setError, onJoining, onEnd });
  useEffect(() => {
    latest.current = { setError, onJoining, onEnd };
  });

  useEffect(() => {
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    // The page or dialog may have been closed while pairing: show the running invite or join again.
    const resume = async () => {
      const st = await api.pairingState().catch(() => null);
      if (stopped) return;
      if (st?.stage === 'inviting' && !st.invite) {
        // Its code is still being made.
        timer = setTimeout(() => void resume(), 500);
        return;
      }
      setKnown(true);
      if (!st) return;
      if (st.stage !== 'idle') setTried(true);
      if (st.invite && (st.stage === 'inviting' || st.stage === 'confirm')) {
        setLeft(st.invite.expires_at * 1000 - Date.now());
        setMode({ kind: 'invite', code: st.invite.code, expires: st.invite.expires_at });
      } else if (st.stage === 'finishing') {
        setMode({ kind: 'finishing' });
        latest.current.onJoining();
      } else if (st.stage !== 'idle') {
        setMode({ kind: 'joining' });
        latest.current.onJoining();
      } else if (st.error) {
        latest.current.setError(st.error);
      }
    };
    void resume();
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, []);

  const active = mode.kind !== 'idle';
  const finishing = mode.kind === 'finishing';
  const expires = mode.kind === 'invite' ? mode.expires : 0;

  /** Forgets the pairing, and what was going to be allowed: the next one may be another device. */
  const reset = () => {
    setPending(null);
    setTrustPrivate(false);
    setAllowAgents(false);
    setMode({ kind: 'idle' });
  };

  useEffect(() => {
    if (!active) return;
    let stopped = false;
    let timer: ReturnType<typeof setTimeout>;
    seen.current = false;
    const tick = async () => {
      if (expires) {
        const ms = expires * 1000 - Date.now();
        setLeft(ms);
        if (ms <= 0 && !seen.current) {
          setMode({ kind: 'idle' });
          return;
        }
      }
      const p = finishing ? null : await api.pairingPending().catch(() => undefined);
      if (stopped) return;
      if (p) {
        seen.current = true;
        setPending(p);
      } else if (p === null) {
        // No numbers (any more): the pairing ended here or this side is finishing it.
        const st = await api.pairingState().catch(() => null);
        if (stopped) return;
        const ended = st?.stage === 'idle' && (seen.current || finishing || st.error);
        if (ended) {
          seen.current = false;
          reset();
          latest.current.setError(st.error);
          void useNodesStore.getState().load();
          latest.current.onEnd(st.error);
          return;
        }
        if (st?.stage === 'finishing' && seen.current) {
          setPending(null);
          setMode({ kind: 'finishing' });
          return;
        }
      }
      timer = setTimeout(() => void tick(), 1000);
    };
    timer = setTimeout(() => void tick(), 1000);
    return () => {
      stopped = true;
      clearTimeout(timer);
    };
  }, [active, expires, finishing]);

  const invite = async () => {
    setAsking(true);
    setError(null);
    try {
      const i = await api.pairingInvite();
      setLeft(i.expires_at * 1000 - Date.now());
      setMode({ kind: 'invite', code: i.code, expires: i.expires_at });
      setError(null);
    } catch (e) {
      setError(errMsg(e));
    } finally {
      setAsking(false);
      setTried(true);
    }
  };

  const join = async (c: string, name: string) => {
    try {
      await api.pairingJoin(c.trim(), name);
      setMode({ kind: 'joining' });
      setError(null);
      return true;
    } catch (e) {
      setError(errMsg(e));
      return false;
    }
  };

  const cancel = async () => {
    try {
      await api.pairingCancel();
    } catch (e) {
      // The code may still be valid: keep showing it.
      setError(errMsg(e));
      return false;
    }
    setError(null);
    reset();
    return true;
  };

  const answer = async (ok: boolean) => {
    try {
      await (ok ? api.pairingConfirm(trustPrivate, allowAgents) : api.pairingReject());
    } catch (e) {
      // Not answered: the numbers stay.
      setError(errMsg(e));
      return;
    }
    setError(null);
    setPending(null);
    setTrustPrivate(false);
    setAllowAgents(false);
    // The outcome (a new device or why it failed) comes when the other side is done.
    setMode({ kind: 'finishing' });
  };

  return { mode, active, known, asking, tried, pending, left, trustPrivate, setTrustPrivate, allowAgents, setAllowAgents, invite, join, cancel, answer, reset };
}

export type Pairing = ReturnType<typeof usePairing>;
