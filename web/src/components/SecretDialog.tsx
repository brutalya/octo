import { useState, type FormEvent } from 'react';
import { Dialog } from './Dialog';
import { btn, input, primary } from '../lib/styles';
import type { NotSignedIn } from '../lib/sshFailure';
import type { SshDevice } from '../stores/ssh';

/** Asks for the password or passphrase of a server, for this connection only. */
export function SecretDialog({ asked, d, onSubmit, onClose }: {
  asked: Extract<NotSignedIn, { kind: 'secret' }>;
  d: SshDevice;
  onSubmit: (value: string) => void;
  onClose: () => void;
}) {
  const [value, setValue] = useState('');
  const phrase = asked.what === 'passphrase';
  const submit = (e: FormEvent) => {
    e.preventDefault();
    if (value) onSubmit(value);
  };
  return (
    <Dialog title={phrase ? 'Passphrase for the key' : `Password for ${d.host.user}@${d.host.name}`} onClose={onClose}>
      <form onSubmit={submit} className="flex flex-col gap-4">
        <label className="flex min-w-0 flex-col gap-1.5">
          <span className="text-xs text-slate-500">{phrase ? 'Passphrase' : 'Password'}</span>
          <input
            type="password"
            autoFocus
            autoComplete="off"
            value={value}
            onChange={(e) => setValue(e.target.value)}
            className={`${input} max-md:h-12 max-md:text-base`}
          />
        </label>
        {asked.wrong && (
          <p role="alert" className="text-sm text-red-500">
            {phrase ? 'This passphrase does not open the key' : 'The server did not accept this password'}
          </p>
        )}
        <div className="flex justify-end gap-2">
          <button type="button" onClick={onClose} className={`${btn} max-md:h-12`}>Cancel</button>
          <button type="submit" disabled={value === ''} className={`${primary} max-md:h-12`}>Connect</button>
        </div>
      </form>
    </Dialog>
  );
}
