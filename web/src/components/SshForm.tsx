import { useEffect, useRef, useState, type FormEvent, type ReactNode } from 'react';
import { api } from '../api/client';
import { Dialog } from './Dialog';
import { KeyFile } from './KeyFile';
import { Segmented } from './Segmented';
import { errMsg } from '../lib/format';
import { formatAddress, parseAddress } from '../lib/sshAddress';
import { btn as smallBtn, input as smallInput, primary as smallPrimary } from '../lib/styles';
import { asSaved, useSshCheck, type Draft, type Step } from '../lib/useSshCheck';
import { useDevicesStore } from '../stores/devices';
import { useNodesStore } from '../stores/nodes';
import { connectors, useSshStore, viaOf, type SshDevice } from '../stores/ssh';
import type { NodeInfo, SshHost, SshKeyFile, SshSuggestion } from '../api/types';

const input = `${smallInput} max-md:h-12 max-md:text-base`;
const btn = `${smallBtn} max-md:h-12`;
const primary = `${smallPrimary} max-md:h-12`;
const label = 'text-xs text-slate-500';

function Field({ name, children }: { name: string; children: ReactNode }) {
  return (
    <label className="flex min-w-0 flex-col gap-1.5">
      <span className={label}>{name}</span>
      {children}
    </label>
  );
}

function Remember({ on, where, onChange }: { on: boolean; where: string; onChange: (on: boolean) => void }) {
  return (
    <label className="flex w-fit cursor-pointer items-center gap-2 text-sm text-slate-700 max-md:min-h-11">
      <input type="checkbox" checked={on} onChange={(e) => onChange(e.target.checked)} className="h-4 w-4 accent-indigo-500 max-md:h-5 max-md:w-5" />
      Remember on {where}
    </label>
  );
}

const SYSTEM: Record<string, string> = { Darwin: 'macOS' };

interface Props {
  title: string;
  /** Above the form, e.g. the choice between Relay and SSH. */
  top?: ReactNode;
  /** The network device the server is. */
  device?: NodeInfo;
  /** The server to change; absent when one is added. */
  edit?: SshDevice;
  onClose: () => void;
  onSaved: (from: NodeInfo, host: SshHost) => void;
}

/** Adds or changes a server: address and sign-in, a connection to try them, then save. */
export function SshForm({ title, top, device, edit, onClose, onSaved }: Props) {
  const nodes = useNodesStore((s) => s.nodes);
  const access = useDevicesStore((s) => s.access);
  const from = edit ? [edit.from] : connectors(nodes, access).filter((n) => n.node_id !== device?.node_id).sort((a, b) => Number(b.is_self) - Number(a.is_self));
  const [picked, setPicked] = useState<string | null>(null);
  // A picked device that went offline is not replaced by another: the password was meant for it.
  const node = picked === null ? from[0] : from.find((n) => n.node_id === picked);
  const via = node && viaOf(node);
  const where = !node || node.is_self ? 'this device' : node.name;
  const saved = edit?.host ?? null;

  const [name, setName] = useState(saved?.name ?? device?.name ?? '');
  const [address, setAddress] = useState(saved ? formatAddress(saved) : '');
  /** `null`: not chosen yet, so it follows the keys found. */
  const [chosenKind, setKind] = useState<'key' | 'password' | null>(saved?.auth.kind ?? null);
  const [chosenPath, setPath] = useState<string | null>(saved?.auth.kind === 'key' ? saved.auth.path : null);
  const [password, setPassword] = useState('');
  const [passphrase, setPassphrase] = useState('');
  const [remember, setRemember] = useState(saved?.auth.kind === 'password' ? saved.auth.saved : true);
  const [config, setConfig] = useState<{ of: string; list: SshSuggestion[] } | null>(null);
  const [keyFiles, setKeyFiles] = useState<{ of: string; keys: SshKeyFile[] } | null>(null);
  const [canPick, setCanPick] = useState(false);
  const [listing, setListing] = useState(false);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const { step: asked, busy, hostKey, check, reset, back } = useSshCheck(via, saved);
  // Without the device that connects there is nothing to answer to.
  const step: Step = node ? asked : { kind: 'form' };

  const known = node?.node_id;
  const editing = saved !== null;
  useEffect(() => {
    if (editing || known === undefined || via === undefined) return;
    let live = true;
    api.sshSuggestions(via).then((list) => live && setConfig({ of: known, list })).catch(() => {});
    return () => {
      live = false;
    };
  }, [via, known, editing]);

  useEffect(() => {
    if (known === undefined || via === undefined) return;
    let live = true;
    api.sshKeys(via).then((keys) => live && setKeyFiles({ of: known, keys })).catch(() => {});
    return () => {
      live = false;
    };
  }, [via, known]);
  useEffect(() => {
    let live = true;
    api.filesView().then((v) => live && setCanPick(v.can_pick_key)).catch(() => {});
    return () => {
      live = false;
    };
  }, []);

  // Not those of the device picked before: its keys are not here.
  const keys = keyFiles && keyFiles.of === known ? keyFiles.keys : [];
  const kind = chosenKind ?? (keys.length > 0 ? 'key' : 'password');
  const path = chosenPath ?? keys[0]?.path ?? '';
  const suggested = config && config.of === known ? config.list : [];

  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);

  const parsed = parseAddress(address);
  const draft: Draft | null = parsed && { address: parsed, kind, path, password };
  const complete = draft !== null && (kind === 'password' || path.trim() !== '');
  const forgets = saved?.auth.kind === 'password' && saved.auth.saved && !remember;
  /** Only the name (or forgetting the password) is new: there is nothing to try. */
  const untouched = saved !== null && draft !== null && step.kind === 'form' && asSaved(draft, saved);
  const dirty = saved !== null && name.trim() !== '' && (name.trim() !== saved.name || forgets);

  /** Grows with every change and check: a file picked for the form as it was before is dropped. */
  const changes = useRef(0);
  const edited = <T,>(set: (v: T) => void, server: 'same' | 'other' = 'same') => (v: T) => {
    changes.current += 1;
    set(v);
    setPassphrase('');
    setError(null);
    reset(server);
  };
  const fill = (s: SshSuggestion) => {
    changes.current += 1;
    setPassphrase('');
    setName(s.name);
    setAddress(formatAddress({ user: s.user ?? '', host: s.host, port: s.port }));
    // Without a key of its own, the default one, as `ssh` does.
    // One that is set but cannot be used is not replaced: the path is left to type.
    setKind(s.key || s.other_key ? 'key' : null);
    setPath(s.other_key && !s.key ? '' : s.key);
    setListing(false);
    setPassword('');
    setError(null);
    reset('other');
  };

  const pickKey = async () => {
    const of = changes.current;
    try {
      const { path: file } = await api.pickKey();
      if (file === null || !mounted.current || changes.current !== of) return;
      setListing(false);
      edited(setPath)(file);
    } catch (e) {
      if (mounted.current) setError(errMsg(e));
    }
  };

  const save = async () => {
    if (!draft || !node || via === undefined) return;
    setSaving(true);
    setError(null);
    try {
      const secret = remember && password ? password : undefined;
      let host: SshHost;
      if (saved) {
        const auth = kind === 'key'
          ? { kind, path: path.trim() }
          : saved.auth.kind !== 'password' || password || forgets ? { kind, password: secret } : undefined;
        host = await api.sshPatch(via, saved.id, { name: name.trim(), ...draft.address, auth });
        if (hostKey && host.host_key !== hostKey) {
          host = await api.sshTrust(via, saved.id, hostKey, host.host_key ?? undefined);
        }
      } else {
        host = await api.sshAdd(via, {
          name: name.trim(),
          ...draft.address,
          auth: kind === 'key' ? { kind, path: path.trim() } : { kind, password: secret },
          host_key: hostKey,
          device_id: device?.node_id ?? null,
        });
      }
      await useSshStore.getState().loadFrom(node);
      // Closed meanwhile: the user is elsewhere.
      if (mounted.current) onSaved(node, host);
    } catch (e) {
      setError(errMsg(e));
      setSaving(false);
    }
  };

  const server = name.trim() || parsed?.host || '';
  const submitSecret = (e: FormEvent) => {
    e.preventDefault();
    if (draft) void check(draft, step.kind === 'passphrase' ? { passphrase } : {});
  };
  const submitForm = (e: FormEvent) => {
    e.preventDefault();
    if (!draft || !complete || !node || busy || saving) return;
    // Keys that arrive from now on change nothing.
    changes.current += 1;
    setKind(kind);
    if (kind === 'key') setPath(path);
    setListing(false);
    if (step.kind === 'ok' || (untouched && dirty)) void save();
    else void check(draft);
  };

  if (step.kind === 'trust' && draft) {
    return (
      <Dialog title={`First connection to ${server}`} onClose={onClose}>
        <p className="text-sm text-slate-600">Check that this key matches the one your hosting panel or the server shows.</p>
        <code className="select-all break-all rounded-lg border border-slate-200 bg-slate-50 p-3 font-mono text-xs text-slate-800">{step.fingerprint}</code>
        <div className="flex justify-end gap-2">
          <button onClick={back} className={btn}>Cancel</button>
          {/* Keyed: a second press meant for this one must not reach the other question. */}
          <button key="trust" disabled={busy} onClick={() => void check(draft, { trust: step.fingerprint })} className={primary}>
            Trust and connect
          </button>
        </div>
      </Dialog>
    );
  }
  if (step.kind === 'changed' && draft) {
    return (
      <Dialog danger title={`${server} has a different key`} onClose={onClose}>
        <p className="text-sm text-slate-600">
          The server answered with a key that does not match the one saved. This happens after a reinstall, or when someone is in the middle. Octo did not connect.
        </p>
        <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 text-xs">
          {([['Saved', step.trusted], ['Now', step.fingerprint]] as const).map(([k, v]) => (
            <div key={k} className="contents">
              <dt className="text-slate-500">{k}</dt>
              <dd title={v} className="select-all break-all font-mono text-slate-800">{v}</dd>
            </div>
          ))}
        </dl>
        <div className="flex justify-end gap-2">
          <button onClick={back} className={btn}>Close</button>
          <button key="trust-new" disabled={busy} onClick={() => void check(draft, { trust: step.fingerprint })} className={btn}>
            Trust the new key
          </button>
        </div>
      </Dialog>
    );
  }
  if ((step.kind === 'password' || step.kind === 'passphrase') && draft) {
    const phrase = step.kind === 'passphrase';
    const value = phrase ? passphrase : password;
    return (
      <Dialog title={phrase ? 'Passphrase for the key' : `Password for ${draft.address.user}@${server}`} onClose={onClose}>
        <form onSubmit={submitSecret} className="flex flex-col gap-4">
          <Field name={phrase ? 'Passphrase' : 'Password'}>
            <input
              type="password"
              autoFocus
              autoComplete="off"
              value={value}
              onChange={(e) => (phrase ? setPassphrase : setPassword)(e.target.value)}
              className={input}
            />
          </Field>
          {phrase && step.wrong && <p role="alert" className="text-sm text-red-500">This passphrase does not open the key</p>}
          {!phrase && <Remember on={remember} where={where} onChange={setRemember} />}
          <div className="flex justify-end gap-2">
            <button type="button" onClick={back} className={btn}>Cancel</button>
            <button type="submit" disabled={busy || value === ''} className={primary}>Connect</button>
          </div>
        </form>
      </Dialog>
    );
  }

  const found = step.kind === 'ok' ? step.found : null;
  const problem = error ?? (step.kind === 'form' ? step.problem : undefined);
  return (
    <Dialog title={title} onClose={onClose} onEscape={listing && kind === 'key' && keys.length > 0 ? () => setListing(false) : onClose}>
      {top}
      <form
        onSubmit={submitForm}
        className="flex flex-col gap-4"
      >
        {suggested.length > 0 && (
          <div className="flex flex-col gap-1.5">
            <span className={label}>From ~/.ssh/config</span>
            <div role="group" aria-label="From ~/.ssh/config" className="flex max-h-28 flex-wrap gap-1.5 overflow-y-auto">
              {suggested.map((s) => (
                <button
                  key={s.name}
                  type="button"
                  aria-pressed={name === s.name}
                  onClick={() => fill(s)}
                  className={`h-8 max-w-full truncate rounded-full border px-3 text-xs max-md:h-11 max-md:text-sm ${
                    name === s.name ? 'border-indigo-500 text-indigo-500' : 'border-slate-300 text-slate-600 hover:bg-slate-100'
                  }`}
                >
                  {s.name}
                </button>
              ))}
            </div>
          </div>
        )}
        <div className="grid grid-cols-[2fr_3fr] gap-3 max-md:grid-cols-1">
          <Field name="Name">
            <input value={name} maxLength={64} autoComplete="off" placeholder={parsed?.host} onChange={(e) => setName(e.target.value)} className={input} />
          </Field>
          <Field name="Address">
            <input
              value={address}
              autoComplete="off"
              autoCapitalize="none"
              spellCheck={false}
              placeholder="user@host"
              onChange={(e) => edited(setAddress, 'other')(e.target.value)}
              className={`${input} font-mono`}
            />
          </Field>
        </div>
        <div className="flex flex-col gap-1.5">
          <span className={label}>Sign in with</span>
          <Segmented
            label="Sign in with"
            value={kind}
            options={[{ value: 'key', label: 'Key' }, { value: 'password', label: 'Password' }]}
            onChange={edited(setKind)}
          />
          {kind === 'key' ? (
            <KeyFile
              value={path}
              keys={keys}
              open={listing}
              onOpen={setListing}
              onChange={edited(setPath)}
              onPick={canPick && node?.is_self ? pickKey : undefined}
            />
          ) : (
            <>
              <input
                aria-label="Password"
                type="password"
                autoComplete="off"
                value={password}
                onFocus={() => setKind('password')}
                placeholder={saved?.auth.kind === 'password' && saved.auth.saved ? 'Saved' : undefined}
                onChange={(e) => edited(setPassword)(e.target.value)}
                className={input}
              />
              <Remember on={remember} where={where} onChange={setRemember} />
            </>
          )}
        </div>
        {(from.length > 1 || !node) && (
          <Field name="Connect from">
            <select value={node?.node_id ?? ''} onChange={(e) => {
              edited(setPicked, 'other')(e.target.value);
              // A key file of the other device.
              if (!saved) setPath(null);
              setListing(false);
            }} className={input}>
              {!node && <option value="" />}
              {from.map((n) => (
                <option key={n.node_id} value={n.node_id}>
                  {n.name}{n.is_self ? ' (this device)' : ''}
                </option>
              ))}
            </select>
          </Field>
        )}
        {found && (
          <div role="status" className="flex flex-col gap-1 rounded-lg border border-slate-200 bg-slate-50 p-3 text-sm">
            <span className="text-slate-800">{[SYSTEM[found.os] ?? found.os, found.arch].filter(Boolean).join(' · ') || 'Connected'}</span>
            <span className="text-slate-500">
              {!found.octo_installed ? 'Octo is not installed' : found.octo_running === false ? 'Octo is installed, not running' : found.octo_running ? 'Octo is running' : 'Octo is installed'}
            </span>
          </div>
        )}
        {problem && <p role="alert" className="break-words text-sm text-red-500">{problem}</p>}
        <div className="flex justify-end gap-2">
          <button type="submit" disabled={!complete || !node || busy || saving} className={primary}>
            {busy ? 'Connecting' : found || (untouched && dirty) ? (editing ? 'Save' : device ? 'Add SSH access' : 'Add as SSH only') : 'Check'}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
