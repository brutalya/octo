import type { NodeInfo } from '../api/types';

/** How this client reaches a device, as the device page's subtitle says it. `trying`: it is being reached now. */
export const deviceLink = (n: NodeInfo, trying: boolean): string =>
  n.is_self ? 'this device' : n.online ? 'relay' : trying ? 'relay · connecting' : 'relay · offline';
