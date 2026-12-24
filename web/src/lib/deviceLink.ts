import type { NodeInfo } from '../api/types';

/** How long a device that does not answer is shown as connecting before it is left offline. */
export const TRY_MS = 20_000;

/** How this client reaches a device, as the device page's subtitle says it. `trying`: it is being reached now. */
export const deviceLink = (n: NodeInfo, trying: boolean): string =>
  n.is_self ? 'this device' : n.online ? 'relay' : trying ? 'relay · connecting' : 'relay · offline';
