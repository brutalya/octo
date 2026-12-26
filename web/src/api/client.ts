import { readAgentEvents, readTerminalEvents, type TerminalEvent } from './sse';
import type {
  ContextBreakdown, DeletedFile, FilesRootCheck, FileVersion, PublicList, PublicStorageView, RemovedCopies, FilesView, MoveStatus, PickedFolder,
  AccessView, AgentEvent, Approval, AttachmentRef, Effort, FileEntry, Message, ModelInfo, NetworkView, NodeInfo, PairingInvite, PairingPending, PairingState, RelayCheck, RelayStatus, PendingApproval, ProviderKind, ProviderStatus,
  SessionSummary, SettingsView, SettingsPatch, Space, StorageView, Thread,
  PortList, PortOpen, Window as PinnedWindow, SshCheck, SshHost, SshServer, SshKeyFile, SshSuggestion, TerminalInfo, TerminalOpen,
} from './types';
import type { ShareDetails, ShareFile, ShareUnit, Ver } from './shares';
import type { FetchRequest, TransferView } from './transfers';

/** One vault a store keeps, as its index says (`ts` in ms). */
export type RecoveryKey = { id: string; by: string; ts: number };
export type PhraseMade = { by: string; ts: number };
export type RestoreStatus = {
  keeper: string;
  owner: string;
  state: 'running' | 'done' | 'cancelled' | 'failed';
  files: number;
  bytes: number;
  files_done: number;
  bytes_done: number;
  restored: number;
  skipped: number;
  failed: number;
  error: string | null;
  status: number | null;
};
export type VaultSummary = { owner: string; name: string | null; ts: number; files: number; bytes: number; digest: string };

/** Names this window among the readers of a terminal. */
const READER = Array.from(crypto.getRandomValues(new Uint8Array(8)), (b) => b.toString(16).padStart(2, '0')).join('');

export interface TerminalSize { cols: number; rows: number }

const LOCAL = '/api';
let base = LOCAL;
let generation = 0;
let current: string | null = null;

/** Re-target data calls to a remote node; null = this node. */
export function setNodeBase(nodeId: string | null): void {
  const next = baseOf(nodeId);
  if (next === base) return;
  base = next;
  current = nodeId;
  generation++;
}

/** localStorage key of the selected remote device. */
export const NODE_KEY = 'octo.node';

/** The remote node the data calls go to (null = this node). */
export const currentNodeId = (): string | null => current;

/** Bumps on every node switch; loads drop results whose captured value is stale. */
export const nodeGeneration = (): number => generation;

/** An HTTP error response: the server refused the request (for a send: nothing was stored). */
export class ApiError extends Error {
  constructor(public status: number, message: string) {
    super(message);
  }
}

function errorMessage(text: string, status: number): string {
  let msg = text;
  try {
    const j: unknown = JSON.parse(text);
    if (typeof j === 'object' && j !== null && typeof (j as { error?: unknown }).error === 'string') {
      msg = (j as { error: string }).error;
    }
  } catch {
    // plain text body
  }
  return (msg || `HTTP ${status}`).slice(0, 300);
}

/** Base for a device's data calls: this device (null) or a member, through the tunnel. */
const baseOf = (nodeId: string | null): string =>
  nodeId ? `${LOCAL}/nodes/${encodeURIComponent(nodeId)}` : LOCAL;

/** Reads the beginning of an answer and drops the rest. */
async function head(res: Response, n: number): Promise<Uint8Array> {
  const reader = res.body?.getReader();
  const parts: number[] = [];
  while (reader && parts.length < n) {
    const { done, value } = await reader.read();
    if (done) break;
    parts.push(...value.subarray(0, n - parts.length));
  }
  await reader?.cancel();
  return Uint8Array.from(parts);
}

async function request(path: string, init?: RequestInit, local = false): Promise<Response> {
  return requestAt(local ? LOCAL : base, path, init);
}

async function requestAt(prefix: string, path: string, init?: RequestInit): Promise<Response> {
  const token = (window as { __OCTO_TOKEN__?: string }).__OCTO_TOKEN__;
  if (token) {
    const headers = new Headers(init?.headers);
    headers.set('authorization', `Bearer ${token}`);
    init = { ...init, headers };
  }
  const res = await fetch(prefix + path, init);
  if (!res.ok) {
    const text = await res.text().catch(() => '');
    throw new ApiError(res.status, errorMessage(text, res.status));
  }
  return res;
}

/** Bytes sent so far and the total (0 = unknown). */
export type OnProgress = (done: number, total: number) => void;

/** A POST that reports upload progress (fetch cannot); same auth and errors as `requestAt`. */
function postWithProgress(url: string, body: FormData, onProgress: OnProgress, signal?: AbortSignal): Promise<unknown> {
  return new Promise((resolve, reject) => {
    const x = new XMLHttpRequest();
    x.open('POST', url);
    const token = (window as { __OCTO_TOKEN__?: string }).__OCTO_TOKEN__;
    if (token) x.setRequestHeader('authorization', `Bearer ${token}`);
    x.upload.onprogress = (e) => onProgress(e.loaded, e.lengthComputable ? e.total : 0);
    x.onload = () => {
      if (x.status < 200 || x.status >= 300) return reject(new ApiError(x.status, errorMessage(x.responseText, x.status)));
      try {
        resolve(JSON.parse(x.responseText));
      } catch {
        reject(new Error('Bad answer from the server'));
      }
    };
    x.onerror = () => reject(new Error('Upload failed'));
    x.onabort = () => reject(new DOMException('Upload cancelled', 'AbortError'));
    if (signal?.aborted) return reject(new DOMException('Upload cancelled', 'AbortError'));
    signal?.addEventListener('abort', () => x.abort(), { once: true });
    x.send(body);
  });
}

/** Abort init for a request that must not hang forever (dead connection after resume). */
function withTimeout(ms: number): { init: RequestInit; done: () => void } {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(new Error('Request timed out')), ms);
  return { init: { signal: ctl.signal }, done: () => clearTimeout(timer) };
}

const SETTINGS_TIMEOUT_MS = 10_000;
/** A run-state check on a link that died in the background must fail, not hang. */
const RUN_STATE_TIMEOUT_MS = 8_000;

/** Pins as the device has them, and the tag of that list. */
export interface TaggedPins {
  pins: PinnedWindow[];
  tag: string | null;
}

const jsonInit = (method: string, body: unknown): RequestInit => ({
  method,
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify(body),
});

export const api = {
  providers: async (): Promise<ProviderStatus[]> => (await request('/providers')).json(),
  threads: async (): Promise<Thread[]> => (await request('/threads')).json(),
  /** Assistants installed on a given device (null = this one), whatever device is open. */
  providersOn: async (nodeId: string | null): Promise<ProviderStatus[]> =>
    (await requestAt(baseOf(nodeId), '/providers')).json(),
  importSessionsOn: async (nodeId: string | null, kind: ProviderKind, q: string): Promise<SessionSummary[]> =>
    (await requestAt(baseOf(nodeId), `/import/${kind}/sessions?q=${encodeURIComponent(q)}`)).json(),
  /** What this device may do on a member (asked through the tunnel). */
  accessOn: async (nodeId: string): Promise<AccessView> => (await requestAt(baseOf(nodeId), '/access')).json(),
  /** Threads of a given device (null = this one), whatever device is open. */
  threadsOn: async (nodeId: string | null): Promise<Thread[]> =>
    (await requestAt(baseOf(nodeId), '/threads')).json(),
  deleteThreadOn: async (nodeId: string | null, id: string): Promise<void> => {
    await requestAt(baseOf(nodeId), `/threads/${id}`, { method: 'DELETE' });
  },
  createThread: async (provider: ProviderKind, space: Space, approval: Approval, model?: string): Promise<Thread> =>
    (await request('/threads', jsonInit('POST', { provider, space, approval, model }))).json(),
  importSessions: async (kind: ProviderKind, q: string): Promise<SessionSummary[]> =>
    (await request(`/import/${kind}/sessions?q=${encodeURIComponent(q)}`)).json(),
  importSession: async (kind: ProviderKind, externalId: string): Promise<Thread> =>
    (await request(`/import/${kind}`, jsonInit('POST', { external_id: externalId }))).json(),
  models: async (kind: ProviderKind): Promise<ModelInfo[]> => (await request(`/providers/${kind}/models`)).json(),
  settings: async (): Promise<SettingsView> => {
    const t = withTimeout(SETTINGS_TIMEOUT_MS);
    try {
      return await (await request('/settings', t.init, true)).json();
    } finally {
      t.done();
    }
  },
  patchSettings: async (patch: SettingsPatch): Promise<SettingsView> =>
    (await request('/settings', jsonInit('PATCH', patch), true)).json(),
  /** Windows pinned in this device's UI (local only, like settings). */
  /** The pinned windows and their tag (`ETag`), to send back on the next save. */
  pins: async (): Promise<TaggedPins> => {
    const r = await request('/windows/pins', undefined, true);
    return { pins: (await r.json()) as PinnedWindow[], tag: r.headers.get('etag') };
  },
  /** Replaces the pinned windows; with `tag`, only if they did not change since (else 409). */
  setPins: async (pins: PinnedWindow[], tag: string | null = null): Promise<TaggedPins> => {
    const init = jsonInit('PUT', pins);
    if (tag) init.headers = { ...(init.headers as Record<string, string>), 'if-match': tag };
    const r = await request('/windows/pins', init, true);
    return { pins: (await r.json()) as PinnedWindow[], tag: r.headers.get('etag') };
  },
  /** Where this device keeps Public files (local only, like settings). */
  filesView: async (): Promise<FilesView> => (await request('/settings/files', undefined, true)).json(),
  pickFolder: async (): Promise<PickedFolder> =>
    (await request('/settings/files/pick', { method: 'POST' }, true)).json(),
  /** Opens a file of this device in another app; `choose` asks which one every time. */
  openWith: async (file: { space: Space; path: string; share?: { id: string; fid: string } }, choose: boolean): Promise<void> => {
    await request('/settings/files/open-with', jsonInit('POST', { ...file, choose }), true);
  },
  openPublicFolder: async (): Promise<void> => {
    await request('/settings/files/open', { method: 'POST' }, true);
  },
  checkFilesRoot: async (path: string): Promise<FilesRootCheck> =>
    (await request('/settings/files/check', jsonInit('POST', { path }), true)).json(),
  setFilesRoot: async (path: string, move: boolean): Promise<MoveStatus> =>
    (await request('/settings/files/root', jsonInit('POST', { path, move }), true)).json(),
  nodes: async (): Promise<NodeInfo[]> => {
    const n: unknown = await (await request('/nodes', undefined, true)).json();
    return Array.isArray(n) ? (n as NodeInfo[]) : [];
  },
  /** SSH servers of a device (`null`: this one), whatever device is open. */
  sshHosts: async (via: string | null): Promise<SshHost[]> => (await requestAt(baseOf(via), '/ssh/hosts')).json(),
  sshSuggestions: async (via: string | null): Promise<SshSuggestion[]> =>
    (await requestAt(baseOf(via), '/ssh/suggestions')).json(),
  /** Private keys in `~/.ssh` of a device, the default first. */
  sshKeys: async (via: string | null): Promise<SshKeyFile[]> => (await requestAt(baseOf(via), '/ssh/keys')).json(),
  /** The native file dialog of this device, for a key file. */
  pickKey: async (): Promise<PickedFolder> =>
    (await request('/settings/files/pick-key', { method: 'POST' }, true)).json(),
  /** Connects once with what the form has; nothing is kept. */
  sshCheck: async (via: string | null, server: SshServer & { host_key: string | null; secret?: string }): Promise<SshCheck> =>
    (await requestAt(baseOf(via), '/ssh/check', jsonInit('POST', server))).json(),
  /** Connects once to a saved server; `secret`: the password or key passphrase, for this once. */
  sshCheckHost: async (via: string | null, id: string, secret?: string): Promise<SshCheck> =>
    (await requestAt(baseOf(via), `/ssh/hosts/${encodeURIComponent(id)}/check`, jsonInit('POST', { secret }))).json(),
  sshAdd: async (via: string | null, server: SshServer & { name: string; host_key: string | null; device_id: string | null }): Promise<SshHost> =>
    (await requestAt(baseOf(via), '/ssh/hosts', jsonInit('POST', server))).json(),
  sshPatch: async (via: string | null, id: string, patch: Partial<SshServer> & { name?: string }): Promise<SshHost> =>
    (await requestAt(baseOf(via), `/ssh/hosts/${encodeURIComponent(id)}`, jsonInit('PATCH', patch))).json(),
  /** `replaces`: the trusted key the new one takes the place of. */
  sshTrust: async (via: string | null, id: string, fingerprint: string, replaces?: string): Promise<SshHost> =>
    (await requestAt(baseOf(via), `/ssh/hosts/${encodeURIComponent(id)}/trust-key`, jsonInit('POST', { fingerprint, replaces }))).json(),
  sshRemove: async (via: string | null, id: string): Promise<void> => {
    await requestAt(baseOf(via), `/ssh/hosts/${encodeURIComponent(id)}`, { method: 'DELETE' });
  },
  /** The ports a server listens on; `secret` as for a check. */
  sshPorts: async (via: string | null, host: string, secret?: string): Promise<PortList> =>
    (await requestAt(baseOf(via), `/ssh/hosts/${encodeURIComponent(host)}/ports`, jsonInit('POST', { secret }))).json(),
  /** Opens a server's port on this device; `via` connects to the server, `local` is its number here before. */
  portOpen: async (o: { via: string | null; host: string; port: number; secret?: string; local?: number }): Promise<PortOpen> =>
    (await requestAt(LOCAL, '/windows/ports', jsonInit('POST', { device_id: o.via, host_id: o.host, port: o.port, secret: o.secret, local: o.local }))).json(),
  portCheck: async (id: string, secret?: string): Promise<PortOpen> =>
    (await requestAt(LOCAL, `/windows/ports/${encodeURIComponent(id)}/check`, jsonInit('POST', { secret }))).json(),
  portKeep: async (id: string): Promise<void> => {
    await requestAt(LOCAL, `/windows/ports/${encodeURIComponent(id)}/keep`, { method: 'POST' });
  },
  portClose: async (id: string): Promise<void> => {
    await requestAt(LOCAL, `/windows/ports/${encodeURIComponent(id)}`, { method: 'DELETE' });
  },
  /** Terminals held by a device (`null`: this one), on any of its servers. */
  terminals: async (via: string | null): Promise<TerminalInfo[]> => (await requestAt(baseOf(via), '/ssh/terminals')).json(),
  /** `secret`: the password or key passphrase, for this once. */
  terminalOpen: async (via: string | null, host: string, opts: TerminalSize & { name: string; secret?: string }): Promise<TerminalOpen> =>
    (await requestAt(baseOf(via), `/ssh/hosts/${encodeURIComponent(host)}/terminals`, jsonInit('POST', opts))).json(),
  terminalRename: async (via: string | null, id: string, name: string): Promise<void> => {
    await requestAt(baseOf(via), `/ssh/terminals/${encodeURIComponent(id)}`, jsonInit('PATCH', { name }));
  },
  terminalClose: async (via: string | null, id: string): Promise<void> => {
    await requestAt(baseOf(via), `/ssh/terminals/${encodeURIComponent(id)}`, { method: 'DELETE' });
  },
  /** What it writes, from byte `from` on. Another window that reads it is cut off, with `resume` this one if there is one. */
  terminalOutput: async (via: string | null, id: string, from: number, resume: boolean, signal: AbortSignal): Promise<AsyncGenerator<TerminalEvent>> => {
    const res = await requestAt(baseOf(via), `/ssh/terminals/${encodeURIComponent(id)}/output?from=${from}&reader=${READER}&resume=${resume}`, { signal });
    if (!res.body) throw new Error('no output');
    return readTerminalEvents(res.body);
  },
  terminalInput: async (via: string | null, id: string, data: string): Promise<void> => {
    await requestAt(baseOf(via), `/ssh/terminals/${encodeURIComponent(id)}/input`, jsonInit('POST', { data }));
  },
  /** It is still wanted, though nobody reads it. */
  terminalKeep: async (via: string | null, id: string): Promise<void> => {
    await requestAt(baseOf(via), `/ssh/terminals/${encodeURIComponent(id)}/keep`, { method: 'POST' });
  },
  terminalSize: async (via: string | null, id: string, size: TerminalSize): Promise<void> => {
    await requestAt(baseOf(via), `/ssh/terminals/${encodeURIComponent(id)}/size`, jsonInit('POST', size));
  },
  pairingInvite: async (): Promise<PairingInvite> =>
    (await request('/pairing/invite', { method: 'POST' }, true)).json(),
  pairingJoin: async (code: string, name: string): Promise<void> => {
    await request('/pairing/join', jsonInit('POST', { code, name }), true);
  },
  /** Where this device's pairing stands (Settings shows a running invite again). */
  pairingState: async (): Promise<PairingState> => (await request('/pairing', undefined, true)).json(),
  /** Ends the running invite or join; its code stops working. */
  pairingCancel: async (): Promise<void> => {
    await request('/pairing/cancel', { method: 'POST' }, true);
  },
  /** The app is in front again: the local node checks its relay link now. */
  wake: async (): Promise<void> => {
    await request('/network/wake', { method: 'POST' }, true);
  },
  /** This device's network (local only, like settings). */
  network: async (): Promise<NetworkView> => (await request('/network', undefined, true)).json(),
  /** Starts a network on the relay of a relay code, this device first. */
  networkCreate: async (relayUrl: string, name: string): Promise<NetworkView> =>
    (await request('/network/create', jsonInit('POST', { relay_url: relayUrl, name }), true)).json(),
  /** Forgets the other devices, the relay and the network name. */
  networkLeave: async (): Promise<void> => {
    await request('/network/leave', { method: 'POST' }, true);
  },
  /** Hides "Removed from the network by ...". */
  networkDismiss: async (): Promise<void> => {
    await request('/network/dismiss', { method: 'POST' }, true);
  },
  /** This device's relay link; never routed to a remote node (the tunnel refuses it). */
  relayStatus: async (): Promise<RelayStatus> => (await request('/relay', undefined, true)).json(),
  relayCheck: async (relayUrl?: string): Promise<RelayCheck> =>
    (await request('/relay/check', jsonInit('POST', relayUrl ? { relay_url: relayUrl } : {}), true)).json(),
  /** null when no pairing is pending (404). */
  pairingPending: async (): Promise<PairingPending | null> => {
    try {
      return await (await request('/pairing/pending', undefined, true)).json();
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) return null;
      throw e;
    }
  },
  pairingConfirm: async (trustPrivate = false, allowAgents = false): Promise<void> => {
    await request('/pairing/confirm', jsonInit('POST', { trust_private: trustPrivate, allow_agents: allowAgents }), true);
  },
  setNodeAgents: async (id: string, agents: boolean): Promise<void> => {
    await request(`/nodes/${encodeURIComponent(id)}/agents`, jsonInit('PATCH', { agents }), true);
  },
  /** Private access of a device, on every device; its storage stays as it is. */
  setNodeAccess: async (id: string, full: boolean): Promise<void> => {
    await request(`/nodes/${encodeURIComponent(id)}/trust`, jsonInit('PATCH', { trust: full ? 'full' : 'public' }), true);
  },
  /** Turns the Private storage of a device on or off; nothing stored is deleted. */
  setNodeStorage: async (id: string, on: boolean): Promise<void> => {
    await request(`/nodes/${encodeURIComponent(id)}/storage`, jsonInit('PATCH', { private: on }), true);
  },
  /** Turns the Public storage of a device on or off; its files stay. */
  setPublicStorage: async (id: string, on: boolean): Promise<void> => {
    await request(`/nodes/${encodeURIComponent(id)}/storage`, jsonInit('PATCH', { public: on }), true);
  },
  publicStorage: async (id: string): Promise<PublicStorageView> =>
    (await request(`/public/storage/${encodeURIComponent(id)}`, undefined, true)).json(),
  // Public across the devices; `version` is the one shown (null for a folder): another one now is refused.
  publicList: async (): Promise<PublicList> => (await request('/public', undefined, true)).json(),
  publicRename: async (path: string, version: string | null, to: string): Promise<void> => {
    await request('/public/rename', jsonInit('POST', { path, version, to }), true);
  },
  /** Deletes on every device; it can be restored for the period. */
  publicDelete: async (path: string, version: string | null): Promise<void> => {
    const v = version === null ? '' : `&version=${encodeURIComponent(version)}`;
    await request(`/public?path=${encodeURIComponent(path)}${v}`, { method: 'DELETE' }, true);
  },
  /** Removes the copies here; returns how many stay, as no other device that is on has them. */
  publicRemove: async (path: string, version: string | null): Promise<number> =>
    ((await (await request('/public/remove', jsonInit('POST', { path, version }), true)).json()) as RemovedCopies).kept,
  publicDeleted: async (): Promise<DeletedFile[]> => (await request('/public/deleted', undefined, true)).json(),
  publicVersions: async (path: string): Promise<FileVersion[]> =>
    (await request(`/public/versions?path=${encodeURIComponent(path)}`, undefined, true)).json(),
  /** Brings back deleted files, or an earlier version of the file at `onto`. */
  publicRestore: async (versions: string[], onto?: { path: string; version: string }): Promise<void> => {
    await request('/public/restore', jsonInit('POST', { versions, onto }), true);
  },
  /** Days deleted files and old versions are kept, on every device. */
  publicPeriod: async (): Promise<number> =>
    ((await (await request('/public/period', undefined, true)).json()) as { days: number }).days,
  setPublicPeriod: async (days: number): Promise<void> => {
    await request('/public/period', jsonInit('PUT', { days }), true);
  },
  /** How many deleted files and old versions a period of `days` takes at once. */
  publicPeriodLoses: async (days: number): Promise<number> =>
    ((await (await request(`/public/period/loses?days=${days}`, undefined, true)).json()) as { files: number }).files,
  storage: async (keeper: string): Promise<StorageView> =>
    (await request(`/vault/${encodeURIComponent(keeper)}/storage`, undefined, true)).json(),
  /** Files `owner` deleted or replaced that `keeper` still has. */
  vaultRemoved: async (keeper: string, owner: string): Promise<{ path: string; blob: string }[]> => {
    const v = (await (
      await request(`/vault/${encodeURIComponent(keeper)}/removed?owner=${encodeURIComponent(owner)}`, undefined, true)
    ).json()) as { files: { path: string; blob: string }[] };
    return v.files;
  },
  /** Deletes everything `keeper` stored; refused while its storage is on. */
  deleteStored: async (keeper: string): Promise<void> => {
    await request(`/vault/${encodeURIComponent(keeper)}/stored`, { method: 'DELETE' }, true);
  },
  /** The vaults store `keeper` holds that open with this network's key. */
  vaultOwners: async (keeper: string): Promise<VaultSummary[]> => {
    const v = (await (await request(`/vault/${encodeURIComponent(keeper)}`, undefined, true)).json()) as {
      owners?: VaultSummary[];
    };
    return v.owners ?? [];
  },
  /** `key`: the master key this device holds; `made`: who made the network's phrase and when,
   * known to every member, also before the key reaches this device. */
  recovery: async (): Promise<{ key: RecoveryKey | null; made: PhraseMade | null }> => (await request('/recovery', undefined, true)).json(),
  /** Joins this device to the network the recovery words belong to, through that relay. */
  /** Returns the member it came in through. */
  recoveryJoin: async (relayUrl: string, words: string): Promise<string> => {
    const r = (await (await request('/recovery/join', jsonInit('POST', { relay_url: relayUrl, words }), true)).json()) as { via: string };
    return r.via;
  },
  /** New words for the recovery phrase; nothing is saved until they come back to savePhrase. */
  draftPhrase: async (): Promise<string[]> => {
    const r = (await (await request('/recovery/phrase/draft', { method: 'POST' }, true)).json()) as { words: string[] };
    return r.words;
  },
  savePhrase: async (words: string, replace: boolean): Promise<void> => {
    await request(replace ? '/recovery/phrase/replace' : '/recovery/phrase', jsonInit('POST', { words }), true);
  },
  /** Copies `owner`'s vault on store `keeper` into Private here; runs in the background. */
  restoreVault: async (keeper: string, owner: string): Promise<RestoreStatus> =>
    (await request(`/vault/${encodeURIComponent(keeper)}/restore`, jsonInit('POST', { owner }), true)).json(),
  /** The restore running here, or the last one; null before the first. */
  restoreStatus: async (): Promise<RestoreStatus | null> => (await request('/vault/restore', undefined, true)).json(),
  cancelRestore: async (): Promise<void> => {
    await request('/vault/restore', { method: 'DELETE' }, true);
  },
  removeNode: async (id: string): Promise<void> => {
    await request(`/nodes/${encodeURIComponent(id)}`, { method: 'DELETE' }, true);
  },
  pairingReject: async (): Promise<void> => {
    await request('/pairing/reject', { method: 'POST' }, true);
  },
  // File calls name the device: this one (null) for the Files panel, the chat's device for attachments.
  filesOn: async (nodeId: string | null, space: Space): Promise<FileEntry[]> =>
    (await requestAt(baseOf(nodeId), `/files/${space}`)).json(),
  fileTextOn: async (nodeId: string | null, space: Space, path: string): Promise<string> =>
    (await requestAt(baseOf(nodeId), `/files/${space}/content?path=${encodeURIComponent(path)}`)).text(),
  fileBlobOn: async (nodeId: string | null, space: Space, path: string): Promise<Blob> =>
    (await requestAt(baseOf(nodeId), `/files/${space}/content?path=${encodeURIComponent(path)}`)).blob(),
  /** The first `n` bytes (all of a shorter file) of a file on this device. */
  fileHead: async (space: Space, path: string, n: number): Promise<Uint8Array> =>
    head(await requestAt(LOCAL, `/files/${space}/content?path=${encodeURIComponent(path)}`), n),
  /** Returns the stored entries (their paths are what attachments refer to). */
  uploadOn: async (
    nodeId: string | null,
    space: Space,
    dir: string,
    file: File,
    progress?: { onProgress: OnProgress; signal?: AbortSignal },
  ): Promise<FileEntry[]> => {
    const form = new FormData();
    form.append('file', file, file.name);
    const path = `/files/${space}?path=${encodeURIComponent(dir)}`;
    if (progress) return (await postWithProgress(baseOf(nodeId) + path, form, progress.onProgress, progress.signal)) as FileEntry[];
    return (await requestAt(baseOf(nodeId), path, { method: 'POST', body: form })).json();
  },
  /** Bytes free for new files in `space` on this device (after the server's safety margin). */
  freeSpace: async (space: Space): Promise<number> =>
    ((await (await request(`/files/${space}/free`, undefined, true)).json()) as { free: number }).free,
  /** Starts pulling a file here, node-side; returns the transfer id. */
  fetchFile: async (req: FetchRequest): Promise<string> =>
    ((await (await request('/files/fetch', jsonInit('POST', req), true)).json()) as { id: string }).id,
  transfers: async (): Promise<TransferView[]> => {
    const t: unknown = await (await request('/transfers', undefined, true)).json();
    return Array.isArray(t) ? (t as TransferView[]) : [];
  },
  /** Cancels a waiting or running transfer, or dismisses one that ended. */
  cancelTransfer: async (id: string): Promise<void> => {
    await request(`/transfers/${encodeURIComponent(id)}`, { method: 'DELETE' }, true);
  },
  mkdirOn: async (nodeId: string | null, space: Space, path: string): Promise<void> => {
    await requestAt(baseOf(nodeId), `/files/${space}/dir?path=${encodeURIComponent(path)}`, { method: 'POST' });
  },
  renameFileOn: async (nodeId: string | null, space: Space, path: string, newPath: string): Promise<void> => {
    await requestAt(baseOf(nodeId), `/files/${space}?path=${encodeURIComponent(path)}`, jsonInit('PATCH', { new_path: newPath }));
  },
  deleteFileOn: async (nodeId: string | null, space: Space, path: string): Promise<void> => {
    await requestAt(baseOf(nodeId), `/files/${space}?path=${encodeURIComponent(path)}`, { method: 'DELETE' });
  },
  /** Copies a Public file directly onto `nodeId` (null = this node) from a holder. */
  publicFetchOn: async (nodeId: string | null, path: string, from: string[] = []): Promise<void> => {
    await requestAt(baseOf(nodeId), '/files/public/fetch', jsonInit('POST', { path, from }));
  },
  // Shared Private folders and files: this device's own units, never routed to another device (except fetch on a chat node).
  shares: async (): Promise<ShareUnit[]> => (await request('/shares', undefined, true)).json(),
  /** Shares an existing Private folder or file in place (`from_path`). */
  shareCreate: async (body: { from_path: string }): Promise<ShareUnit> =>
    (await request('/shares', jsonInit('POST', body), true)).json(),
  sharePatch: async (id: string, patch: { name?: string; autosync?: boolean; mount?: string }): Promise<ShareUnit> =>
    (await request(`/shares/${id}`, jsonInit('PATCH', patch), true)).json(),
  shareAddMember: async (id: string, nodeId: string): Promise<void> => {
    await request(`/shares/${id}/members`, jsonInit('POST', { node_id: nodeId }), true);
  },
  shareRemoveMember: async (id: string, nodeId: string): Promise<void> => {
    await request(`/shares/${id}/members/${encodeURIComponent(nodeId)}`, { method: 'DELETE' }, true);
  },
  shareLeave: async (id: string): Promise<void> => {
    await request(`/shares/${id}/leave`, { method: 'POST' }, true);
  },
  shareFiles: async (id: string): Promise<ShareFile[]> => (await request(`/shares/${id}/files`, undefined, true)).json(),
  shareDetails: async (id: string, fid: string): Promise<ShareDetails> =>
    (await request(`/shares/${id}/files/${fid}`, undefined, true)).json(),
  /** A new file in `dir`, or a new version when that path is a listed file. */
  shareUpload: async (id: string, dir: string, file: File): Promise<void> => {
    const form = new FormData();
    form.append('file', file, file.name);
    await request(`/shares/${id}/files?path=${encodeURIComponent(dir)}`, { method: 'POST', body: form }, true);
  },
  shareMkdir: async (id: string, path: string): Promise<void> => {
    await request(`/shares/${id}/dir?path=${encodeURIComponent(path)}`, { method: 'POST' }, true);
  },
  shareRename: async (id: string, fid: string, path: string): Promise<void> => {
    await request(`/shares/${id}/files/${fid}`, jsonInit('PATCH', { path }), true);
  },
  /** Deletes this device's copy only. */
  shareDelete: async (id: string, fid: string): Promise<void> => {
    await request(`/shares/${id}/files/${fid}`, { method: 'DELETE' }, true);
  },
  shareFetch: async (id: string, fid: string): Promise<void> => {
    await request(`/shares/${id}/files/${fid}/fetch`, { method: 'POST' }, true);
  },
  /** Fetches a shared unit file onto `nodeId` (null = this node) directly from a holder. */
  shareFetchOn: async (nodeId: string | null, id: string, fid: string): Promise<void> => {
    await requestAt(baseOf(nodeId), `/shares/${id}/files/${fid}/fetch`, { method: 'POST' });
  },
  /** Brings every file under `path` that is not here; returns how many. */
  shareFetchDir: async (id: string, path: string): Promise<number> => {
    const r = await request(`/shares/${id}/fetch?path=${encodeURIComponent(path)}`, { method: 'POST' }, true);
    return ((await r.json()) as { fetched: number }).fetched;
  },
  shareUpdate: async (id: string, fid: string, ver: Ver): Promise<void> => {
    await request(`/shares/${id}/files/${fid}/update`, jsonInit('POST', { ver }), true);
  },
  shareKeep: async (id: string, fid: string, ver: Ver): Promise<void> => {
    await request(`/shares/${id}/files/${fid}/keep`, jsonInit('POST', { ver }), true);
  },
  /** Save as copy; returns where the copy went. */
  shareCopy: async (id: string, fid: string, ver: Ver): Promise<string> => {
    const r = await request(`/shares/${id}/files/${fid}/copy`, jsonInit('POST', { ver }), true);
    return ((await r.json()) as { path: string }).path;
  },
  shareHead: async (id: string, fid: string, n: number): Promise<Uint8Array> =>
    head(await request(`/shares/${id}/files/${fid}/content`, undefined, true), n),
  shareContent: async (id: string, fid: string): Promise<Blob> =>
    (await request(`/shares/${id}/files/${fid}/content`, undefined, true)).blob(),
  setApproval: async (id: string, approval: Approval): Promise<Thread> =>
    (await request(`/threads/${id}`, jsonInit('PATCH', { approval }))).json(),
  /** null model: the CLI's own default. */
  setModel: async (id: string, model: string | null, effort: Effort | null): Promise<Thread> =>
    (await request(`/threads/${id}`, jsonInit('PATCH', { model, effort }))).json(),
  deleteThread: async (id: string): Promise<void> => {
    await request(`/threads/${id}`, { method: 'DELETE' });
  },
  messages: async (id: string): Promise<Message[]> => (await request(`/threads/${id}/messages`)).json(),
  cancel: async (id: string): Promise<void> => {
    await request(`/threads/${id}/cancel`, { method: 'POST' });
  },
  /** Whether a run is going on in the thread (it outlives a lost stream). */
  runState: async (id: string): Promise<{ running: boolean }> => {
    const t = withTimeout(RUN_STATE_TIMEOUT_MS);
    try {
      return await (await request(`/threads/${id}/run`, t.init)).json();
    } finally {
      t.done();
    }
  },
  /** Claude Code's `/context` for an idle Claude thread (409 while a turn runs). */
  contextBreakdown: async (id: string): Promise<ContextBreakdown> =>
    (await request(`/threads/${id}/context`)).json(),
  approvals: async (id: string): Promise<PendingApproval[]> => (await request(`/threads/${id}/approvals`)).json(),
  resolveApproval: async (id: string, aid: string, allow: boolean): Promise<void> => {
    await request(`/threads/${id}/approvals/${aid}`, jsonInit('POST', { allow }));
  },
  async *send(
    id: string,
    content: string,
    signal: AbortSignal,
    attachments?: AttachmentRef[],
  ): AsyncGenerator<AgentEvent> {
    const res = await request(`/threads/${id}/messages`, { ...jsonInit('POST', { content, attachments }), signal });
    if (!res.body) throw new ApiError(res.status, 'empty response body');
    yield* readAgentEvents(res.body);
  },
};
