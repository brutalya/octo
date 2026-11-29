import { ApiError, currentNodeId } from '../api/client';
import { useNodesStore } from '../stores/nodes';
import { errMsg } from './format';

const REFUSED = /not (permitted|available) through the tunnel/i;
const OFFLINE = /node unreachable|network error|failed to fetch|networkerror|load failed/i;

/** The open device's name, for messages. */
function deviceName(): string {
  const id = currentNodeId();
  return useNodesStore.getState().nodes.find((n) => n.node_id === id)?.name ?? 'the device';
}

/** The open other device refused this one (tunnel policy): access was revoked. */
export function isRefusal(e: unknown): boolean {
  return currentNodeId() !== null && e instanceof ApiError && e.status === 403 && REFUSED.test(e.message);
}

/** Text for the UI: server and transport wording becomes a sentence about the device. */
export function friendlyError(e: unknown): string {
  const msg = errMsg(e);
  if (currentNodeId() === null) return msg;
  if (isRefusal(e)) return `No access to ${deviceName()}`;
  if (OFFLINE.test(msg) || (e instanceof ApiError && (e.status === 502 || e.status === 504))) {
    return `${deviceName()} is offline`;
  }
  return msg;
}
