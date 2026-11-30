import { describe, it, expect } from 'vitest';
import { withShares, otherMembers } from './shareTree';
import type { SharedEntry } from './shared';
import type { ShareFile, ShareUnit } from '../api/shares';

const nodes = [
  { node_id: 'me', name: 'Laptop', online: true },
  { node_id: 'pc', name: 'Pc', online: true },
  { node_id: 'ph', name: 'Phone', online: false },
];
const folder: ShareUnit = { id: 'U1', kind: 'folder', name: 'Plans', creator: 'me', members: ['me', 'pc', 'ph'], autosync: false, mount: 'work/Plans' };
const single: ShareUnit = { id: 'U2', kind: 'file', name: 'tax.pdf', creator: 'pc', members: ['me', 'pc'], autosync: true, mount: '' };
const f = (path: string, holders: string[], extra: Partial<ShareFile> = {}): ShareFile => ({
  file_id: path, path, kind: 'file', size: 1, modified: 1, holders, here: holders.includes('me'), online: true, outdated: null, ...extra,
});
const mine = (path: string, kind: 'file' | 'dir' = 'file'): SharedEntry => ({ path, kind, size: 0, modified: 0, here: true, on: [] });

describe('withShares', () => {
  it('puts a shared folder at its mount with its files below, beside the unshared ones', () => {
    const out = withShares([mine('work', 'dir'), mine('work/todo.md')], [folder], { U1: [f('a.md', ['me', 'pc'])] }, 'me', nodes);
    expect(out.map((e) => e.path)).toEqual(['work', 'work/todo.md', 'work/Plans', 'work/Plans/a.md']);
    const root = out.find((e) => e.path === 'work/Plans') as SharedEntry;
    expect(root).toMatchObject({ kind: 'dir', here: true, share: { unit: folder } });
    expect(root.share?.file).toBeUndefined();
    const a = out.find((e) => e.path === 'work/Plans/a.md') as SharedEntry;
    expect(a.share).toMatchObject({ unit: folder, file: { file_id: 'a.md' } });
  });

  it('a shared file sits in its folder like any file', () => {
    const out = withShares([], [single], { U2: [f('tax.pdf', ['pc'])] }, 'me', nodes);
    expect(out).toHaveLength(1);
    expect(out[0]).toMatchObject({ path: 'tax.pdf', here: false, share: { unit: single } });
  });

  it('names the other holders, not this device', () => {
    const out = withShares([], [folder], { U1: [f('a.md', ['me', 'pc', 'ph'])] }, 'me', nodes);
    const a = out.find((e) => e.path === 'work/Plans/a.md') as SharedEntry;
    expect(a.here).toBe(true);
    expect(a.on.map((h) => h.name)).toEqual(['Pc', 'Phone']);
    // An offline holder is marked as such.
    expect(a.on.map((h) => h.stale)).toEqual([undefined, 'offline']);
  });

  it('a file only offline devices hold is marked offline (dimmed)', () => {
    const out = withShares([], [folder], { U1: [f('b.md', ['ph'], { online: false })] }, 'me', nodes);
    const b = out.find((e) => e.path === 'work/Plans/b.md') as SharedEntry;
    expect(b.here).toBe(false);
    expect(b.on).toEqual([{ id: 'ph', name: 'Phone', stale: 'offline' }]);
  });

  it('an unknown device shows by a short id', () => {
    const out = withShares([], [single], { U2: [f('tax.pdf', ['0123456789abcdef'])] }, 'me', nodes);
    expect(out[0].on[0].name).toBe('01234567');
  });

  it('a unit wins over an unshared entry at the same path', () => {
    const out = withShares([mine('work/Plans', 'dir')], [folder], {}, 'me', nodes);
    expect(out.filter((e) => e.path === 'work/Plans')).toHaveLength(1);
    expect(out[0].share).toBeDefined();
  });

  it('otherMembers lists the members by name without this device', () => {
    expect(otherMembers(folder, 'me', nodes)).toEqual([
      { id: 'pc', name: 'Pc', online: true },
      { id: 'ph', name: 'Phone', online: false },
    ]);
  });
});
