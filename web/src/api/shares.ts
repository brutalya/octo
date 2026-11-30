// Shapes of the local share API (`/api/shares`, crates/octo-server/src/shares_api.rs and
// octo_core::shares). Written by hand: these types are not exported by ts-rs.
import type { FileKind } from './types';

/** Version stamp: Unix ms on the device that made it, and that device. */
export type Ver = { ts: number; by: string };

/** A shared folder or file of this device (`UnitView`). */
export type ShareUnit = {
  id: string;
  kind: 'folder' | 'file';
  name: string;
  creator: string;
  /** Effective members (node ids), this device included. */
  members: string[];
  autosync: boolean;
  /** Where it sits in this device's Private tree: the folder itself, or a shared file's folder. */
  mount: string;
};

/** A newer version than the one held here (`Outdated`). */
export type ShareOutdated = { ver: Ver; by: string; renamed: boolean; path: string };

/** A listed entry of a unit (`Listed`); `path` is inside the unit. */
export type ShareFile = {
  file_id: string;
  path: string;
  kind: FileKind;
  size: number;
  modified: number;
  /** Node ids of the members that hold it (this device included when `here`). */
  holders: string[];
  here: boolean;
  /** Some holder is online. */
  online: boolean;
  outdated: ShareOutdated | null;
};

export type ShareVersion = {
  ver: Ver;
  parent: Ver | null;
  path: string;
  size: number;
  modified: number;
  hash: string;
  holders: string[];
};

export type ShareDetails = { file_id: string; kind: FileKind; here: Ver | null; versions: ShareVersion[] };
