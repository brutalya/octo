import { create } from 'zustand';
import { api, ApiError } from '../api/client';
import { formatAddress } from '../lib/sshAddress';
import { useDevicesStore } from './devices';
import { useNodesStore } from './nodes';
import type { NodeInfo, SshHost } from '../api/types';

/** A server and the device that connects to it. */
export interface SshDevice {
  /** See `sshKey`. */
  key: string;
  from: NodeInfo;
  host: SshHost;
}

interface SshState {
  /** Servers per connecting device (node id), as each last answered. Kept in memory only. */
  hosts: Record<string, SshHost[]>;
  /** Asks this device and every online one that lets this device use its servers. */
  load: () => Promise<void>;
  loadFrom: (n: NodeInfo) => Promise<void>;
}

/** The id the API wants for `n`: null is this device. */
export const viaOf = (n: NodeInfo): string | null => (n.is_self ? null : n.node_id);

/** Devices that can connect to servers for this one: itself, and those that give it full access. */
export function connectors(nodes: NodeInfo[], access: Record<string, { private_files: boolean }>): NodeInfo[] {
  return nodes.filter((n) => n.is_self || (n.online && access[n.node_id]?.private_files === true));
}

export const useSshStore = create<SshState>((set, get) => ({
  hosts: {},
  load: async () => {
    const { nodes } = useNodesStore.getState();
    await Promise.all(connectors(nodes, useDevicesStore.getState().access).map((n) => get().loadFrom(n)));
  },
  loadFrom: async (n) => {
    try {
      const list = await api.sshHosts(viaOf(n));
      set({ hosts: { ...get().hosts, [n.node_id]: list } });
    } catch (e) {
      // Turned away: its servers are not for this device any more. Otherwise the last answer stays.
      if (e instanceof ApiError && (e.status === 403 || e.status === 404)) {
        set({ hosts: { ...get().hosts, [n.node_id]: [] } });
      }
    }
  },
}));

/** Names a server in the view store, where network devices go by their node id. */
export const sshKey = (from: NodeInfo, host: SshHost): string => `ssh:${from.node_id}:${host.id}`;

function devicesOf(nodes: NodeInfo[], hosts: Record<string, SshHost[]>): SshDevice[] {
  return nodes.flatMap((from) =>
    (hosts[from.node_id] ?? []).map((host) => ({ key: sshKey(from, host), from, host })),
  );
}

/** Servers known by SSH only: not a device of the network. */
export function sshOnly(nodes: NodeInfo[], hosts: Record<string, SshHost[]>): SshDevice[] {
  return devicesOf(nodes, hosts).filter((d) => !nodes.some((n) => n.node_id === d.host.device_id));
}

/** The ways to reach a network device by SSH. */
export function sshOf(id: string, nodes: NodeInfo[], hosts: Record<string, SshHost[]>): SshDevice[] {
  return devicesOf(nodes, hosts).filter((d) => d.host.device_id === id);
}

/** How a server is reached, in one line. */
export function sshLine({ host, from }: SshDevice): string {
  const how = host.auth.kind === 'key' ? 'key' : host.auth.saved ? 'password saved' : 'password not saved';
  return `${formatAddress(host)} · ${how} · from ${from.name}`;
}
