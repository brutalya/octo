// Shapes of the local transfers API (`/api/files/fetch`, `/api/transfers`,
// crates/octo-server/src/node/transfers.rs). Written by hand: not exported by ts-rs.
import type { Space } from './types';

/** Pull `path` of `space` here from a holder (`from` in order; empty = any member). */
export type FetchRequest = {
  space: Space;
  path: string;
  from: string[];
  /** For Public: the version shown; it comes from any device that has it. */
  version?: string;
  /** Where it lands here (default: the same space and path). */
  to_space?: Space;
  to_path?: string;
  /** What the caller knows of the size, until the holder announces it. */
  size?: number;
};

export type TransferState = 'queued' | 'running' | 'done' | 'failed' | 'cancelled';

export type TransferView = {
  id: string;
  space: Space;
  path: string;
  to_space: Space;
  to_path: string;
  /** The holder pulled from (the current one while running). */
  from: string;
  from_name: string;
  bytes_done: number;
  /** Size announced by the holder; 0 until known. */
  total: number;
  state: TransferState;
  /** Why it failed (e.g. "beta went offline"). */
  reason?: string;
};
