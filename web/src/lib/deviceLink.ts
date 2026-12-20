import type { NodeInfo } from '../api/types';

/** How this client reaches a device, as the device page's subtitle says it. */
export const deviceLink = (n: NodeInfo): string => (n.is_self ? 'this device' : n.online ? 'relay' : 'relay · offline');
