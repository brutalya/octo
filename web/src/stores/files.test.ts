import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { useFilesStore } from './files';
import { useTransfersStore } from './transfers';
import type { FileEntry } from '../api/types';

const entries: FileEntry[] = [
  { path: 'docs', kind: 'dir', size: 0, modified: 1 },
  { path: 'docs/a.md', kind: 'file', size: 3, modified: 1 },
];
const json = (v: unknown) =>
  new Response(JSON.stringify(v), { status: 200, headers: { 'content-type': 'application/json' } });
/** What `/api/spaces/…` answers. */
const listed = (entries: unknown[], older: string[] = []) => json({ available: true, no_space: false, entries, older });
/** A server whose lists are `entries`, where a change is `change`. */
const lists = (of: unknown[], change = () => new Response(null, { status: 200 })) =>
  vi.fn(async (url: string, init?: RequestInit) => {
    if (init?.method) return change();
    return url.startsWith('/api/spaces/') ? listed(of) : json(of);
  });
const call = (f: ReturnType<typeof vi.fn>, i = 0) => f.mock.calls[i] as unknown as [string, RequestInit];
const posted = (f: ReturnType<typeof vi.fn>, url: string) =>
  (f.mock.calls as unknown as [string, RequestInit | undefined][])
    .filter(([u, i]) => u === url && i?.method === 'POST')
    .map(([, i]) => JSON.parse(i?.body as string));

/** XMLHttpRequest as the browser drives an upload: progress, then the answer. */
class FakeXhr {
  static sent: FakeXhr[] = [];
  static answer: { status: number; body: unknown } = { status: 200, body: [] };
  method = '';
  url = '';
  body: unknown = null;
  status = 0;
  responseText = '';
  upload: { onprogress: ((e: { loaded: number; total: number; lengthComputable: boolean }) => void) | null } = { onprogress: null };
  onload: (() => void) | null = null;
  onerror: (() => void) | null = null;
  onabort: (() => void) | null = null;
  open(method: string, url: string) {
    this.method = method;
    this.url = url;
  }
  setRequestHeader() {}
  send(body: unknown) {
    this.body = body;
    FakeXhr.sent.push(this);
    queueMicrotask(() => {
      this.upload.onprogress?.({ loaded: 1, total: 2, lengthComputable: true });
      this.status = FakeXhr.answer.status;
      const b = FakeXhr.answer.body;
      this.responseText = typeof b === 'string' ? b : JSON.stringify(b);
      this.onload?.();
    });
  }
  abort() {
    this.onabort?.();
  }
}

beforeEach(() => {
  localStorage.clear();
  useFilesStore.setState({
    entries: { private: [], public: [] },
    others: { private: [], public: [] },
    links: {},
    error: null,
    preview: null,
  });
});
afterEach(() => vi.unstubAllGlobals());

describe('files store', () => {
  it('load fetches the tree of a space', async () => {
    const f = lists(entries);
    vi.stubGlobal('fetch', f);
    await useFilesStore.getState().load('public');
    expect(call(f)[0]).toBe('/api/spaces/public');
    expect(useFilesStore.getState().entries.public).toEqual(entries);
    expect(useFilesStore.getState().entries.private).toEqual([]);
  });

  it('upload posts multipart to the dir with progress, reloads and returns the stored entries', async () => {
    // The server answers an upload with the entries it stored.
    const saved = [{ path: 'docs/n.txt', kind: 'file', size: 2, modified: 1 }];
    FakeXhr.sent = [];
    FakeXhr.answer = { status: 200, body: saved };
    vi.stubGlobal('XMLHttpRequest', FakeXhr);
    const f = lists(entries);
    vi.stubGlobal('fetch', f);
    const seen: number[] = [];
    const stop = useTransfersStore.subscribe((s) => seen.push(...s.uploads.map((u) => u.done)));
    const got = await useFilesStore.getState().upload('private', 'docs/', [new File(['hi'], 'n.txt')]);
    stop();
    expect(got).toEqual(saved);
    const x = FakeXhr.sent[0];
    expect(x.url).toBe('/api/files/private?path=docs%2F');
    expect(x.method).toBe('POST');
    expect(x.body).toBeInstanceOf(FormData);
    expect(seen).toContain(1);
    expect(useTransfersStore.getState().uploads).toEqual([]);
    expect(call(f)[0]).toBe('/api/spaces/private');
    expect(useFilesStore.getState().entries.private).toEqual(entries);
  });

  it('a refused upload says why', async () => {
    FakeXhr.answer = { status: 507, body: { error: 'not enough space', code: 'insufficient_space', needed: 9, free: 1 } };
    vi.stubGlobal('XMLHttpRequest', FakeXhr);
    vi.stubGlobal('fetch', lists([]));
    const got = await useFilesStore.getState().upload('public', '', [new File(['hi'], 'n.txt')]);
    expect(got).toEqual([]);
    expect(useFilesStore.getState().error).toBe('not enough space');
  });

  it('mkdir POSTs to /dir', async () => {
    const f = vi.fn(async (url: string) => (url.includes('?') ? new Response(null, { status: 200 }) : json(entries)));
    vi.stubGlobal('fetch', f);
    await useFilesStore.getState().mkdir('public', 'new');
    expect(call(f)[0]).toBe('/api/files/public/dir?path=new');
    expect(call(f)[1].method).toBe('POST');
  });

  it('open loads the whole text of a long file (#149)', async () => {
    const text = Array.from({ length: 12_000 }, (_, i) => `line ${i} of a long device log, with some more words`).join('\n');
    vi.stubGlobal('fetch', vi.fn(async () => new Response(text, { status: 200 })));
    await useFilesStore.getState().open('public', 'device.log');
    expect(text.length).toBeGreaterThan(500_000);
    expect(useFilesStore.getState().preview?.text === text).toBe(true);
  });

  it('open loads text preview', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('hello')));
    await useFilesStore.getState().open('public', 'docs/a.md');
    expect(useFilesStore.getState().preview).toEqual({ space: 'public', path: 'docs/a.md', text: 'hello' });
    useFilesStore.getState().closePreview();
    expect(useFilesStore.getState().preview).toBeNull();
  });

  it('a change while the Public folder moves shows the server reason', async () => {
    const moving = () => new Response('{"error":"Public folder is moving"}', { status: 409 });
    vi.stubGlobal('fetch', lists(entries, moving));
    // uploads go through XMLHttpRequest (progress)
    FakeXhr.answer = { status: 409, body: { error: 'Public folder is moving' } };
    vi.stubGlobal('XMLHttpRequest', FakeXhr);
    await useFilesStore.getState().upload('public', '', [new File(['x'], 'a')]);
    expect(useFilesStore.getState().error).toBe('Public folder is moving');
    useFilesStore.setState({ error: null });
    await useFilesStore.getState().mkdir('public', 'new');
    expect(useFilesStore.getState().error).toBe('Public folder is moving');
  });

  it('upload reloads even when a file fails', async () => {
    FakeXhr.answer = { status: 500, body: 'no' };
    vi.stubGlobal('XMLHttpRequest', FakeXhr);
    vi.stubGlobal('fetch', lists(entries));
    await useFilesStore.getState().upload('public', '', [new File(['x'], 'a')]);
    expect(useFilesStore.getState().entries.public).toEqual(entries);
    expect(useFilesStore.getState().error).toBe('no');
  });

  it('open on an image fetches a blob and previews it via an object URL', async () => {
    const f = vi.fn(async () => new Response(new Uint8Array([1, 2, 3]), { headers: { 'content-type': 'image/png' } }));
    vi.stubGlobal('fetch', f);
    const create = vi.fn(() => 'blob:abc');
    const revoke = vi.fn();
    vi.stubGlobal('URL', Object.assign(URL, { createObjectURL: create, revokeObjectURL: revoke }));
    await useFilesStore.getState().open('private', 'photos/x.PNG');
    expect(call(f)[0]).toBe('/api/files/private/content?path=photos%2Fx.PNG');
    expect(useFilesStore.getState().error).toBeNull();
    expect(create).toHaveBeenCalledTimes(1);
    expect(useFilesStore.getState().preview).toEqual({
      space: 'private',
      path: 'photos/x.PNG',
      text: '',
      imageUrl: 'blob:abc',
    });
    useFilesStore.getState().closePreview();
    expect(revoke).toHaveBeenCalledWith('blob:abc');
    expect(useFilesStore.getState().preview).toBeNull();
  });

  it('replacing an image preview revokes the old object URL', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(new Uint8Array([1]))));
    const revoke = vi.fn();
    vi.stubGlobal('URL', Object.assign(URL, { createObjectURL: () => 'blob:1', revokeObjectURL: revoke }));
    await useFilesStore.getState().open('public', 'a.jpg');
    await useFilesStore.getState().open('public', 'b.jpeg');
    expect(revoke).toHaveBeenCalledWith('blob:1');
  });

  describe('other devices', () => {
    const pc = { id: 'pc', name: 'pc' };
    const lin = { id: 'lin', name: 'linux' };

    it('loadOthers lists each device; one never reached is left out', async () => {
      console.log('[Step 1/2] pc answers, linux is unreachable');
      useFilesStore.setState({ others: { private: [], public: [] } });
      const f = vi.fn(async (url: string) =>
        url.startsWith('/api/nodes/pc/') ? json(entries) : new Response('{"error":"node unreachable"}', { status: 502 }),
      );
      vi.stubGlobal('fetch', f);
      await useFilesStore.getState().loadOthers('public', [pc, lin]);
      console.log('[Step 2/2] only pc is listed');
      expect(f.mock.calls.map((c) => c[0])).toEqual(['/api/nodes/pc/files/public', '/api/nodes/lin/files/public']);
      expect(useFilesStore.getState().others.public).toEqual([{ id: 'pc', name: 'pc', entries }]);
    });

    it('a device that misses one answer, or is briefly offline, keeps its files on screen', async () => {
      console.log('[Step 1/3] both answered before');
      const linFiles = [{ path: 'r.pdf', kind: 'file' as const, size: 1, modified: 1 }];
      useFilesStore.setState({
        others: { private: [], public: [{ ...pc, entries }, { ...lin, entries: linFiles }] },
      });
      console.log('[Step 2/3] now pc times out and linux is reported offline');
      const f = vi.fn(async () => new Response('{"error":"node unreachable"}', { status: 502 }));
      vi.stubGlobal('fetch', f);
      await useFilesStore.getState().loadOthers('public', [pc, { ...lin, online: false }]);
      console.log('[Step 3/3] both keep their last lists; the offline one is not even asked');
      expect(f.mock.calls.map((c) => (c as unknown[])[0])).toEqual(['/api/nodes/pc/files/public']);
      expect(useFilesStore.getState().others.public).toEqual([
        { ...pc, entries, stale: 'connecting' },
        { ...lin, entries: linFiles, stale: 'offline' },
      ]);
    });

    it('a device that left the network drops out', async () => {
      useFilesStore.setState({ others: { private: [], public: [{ ...pc, entries }, { ...lin, entries }] } });
      vi.stubGlobal('fetch', vi.fn(async () => json(entries)));
      await useFilesStore.getState().loadOthers('public', [pc]);
      expect(useFilesStore.getState().others.public.map((h) => h.id)).toEqual(['pc']);
    });

    it('getHere has this device pull each file from the devices that have it, into the same place', async () => {
      const f = vi.fn(async (url: string) => {
        if (url === '/api/files/fetch') return json({ id: 't1' });
        return json([]);
      });
      vi.stubGlobal('fetch', f);
      const got = await useFilesStore.getState().getHere('public', [
        { path: 'docs/b.md', kind: 'file', size: 3, modified: 1, here: false, on: [lin, pc] },
        { path: 'docs/a.md', kind: 'file', size: 3, modified: 1, here: true, on: [lin] },
      ]);
      expect(got).toBe(1);
      expect(posted(f, '/api/files/fetch')).toEqual([{ space: 'public', path: 'docs/b.md', from: ['lin', 'pc'], size: 3 }]);
      // nothing passes through the browser
      expect(f.mock.calls.some((c) => String(c[0]).includes('/content'))).toBe(false);
    });

    it('removeEverywhere deletes here and on every device that has it', async () => {
      const f = vi.fn(async (url: string) => (url.includes('?') ? new Response(null, { status: 200 }) : json([])));
      vi.stubGlobal('fetch', f);
      useFilesStore.setState({ preview: { space: 'public', path: 'r.pdf', text: 'x' } });
      await useFilesStore.getState().removeEverywhere('public', {
        path: 'r.pdf', kind: 'file', size: 1, modified: 1, here: true, on: [lin],
      });
      expect(useFilesStore.getState().preview).toBeNull();
      const deletes = f.mock.calls.filter((c) => ((c as unknown[])[1] as RequestInit | undefined)?.method === 'DELETE').map((c) => c[0]);
      expect(deletes).toEqual(['/api/spaces/public?path=r.pdf', '/api/nodes/lin/files/public?path=r.pdf']);
    });

    describe('with devices that follow by themselves', () => {
      const home = { id: 'home', name: 'home', synced: true as const };
      const file = { path: 'd/r.pdf', kind: 'file' as const, size: 1, modified: 1, version: 'x:1:me', here: true, on: [home, lin] };
      const sent = (f: ReturnType<typeof vi.fn>) =>
        (f.mock.calls as unknown as [string, RequestInit | undefined][])
          .filter(([, i]) => i?.method)
          .map(([u, i]) => `${i?.method} ${u} ${(i?.body as string) ?? ''}`.trim());

      it('a delete names the version shown; only an older device is told itself', async () => {
        const f = lists([]);
        vi.stubGlobal('fetch', f);
        expect(await useFilesStore.getState().removeEverywhere('public', file)).toBe(true);
        expect(sent(f)).toEqual(['DELETE /api/spaces/public?path=d%2Fr.pdf&version=x%3A1%3Ame', 'DELETE /api/nodes/lin/files/public?path=d%2Fr.pdf']);
      });

      it('so does a rename', async () => {
        const f = lists([]);
        vi.stubGlobal('fetch', f);
        await useFilesStore.getState().renameEverywhere('public', { ...file, on: [home] }, 'd/s.pdf');
        expect(sent(f)).toEqual(['POST /api/spaces/public/rename {"path":"d/r.pdf","version":"x:1:me","to":"d/s.pdf"}']);
      });

      it('a Get asks for the version shown', async () => {
        const f = vi.fn(async (url: string) => (url === '/api/files/fetch' ? json({ id: 't1' }) : json([])));
        vi.stubGlobal('fetch', f);
        await useFilesStore.getState().getHere('public', [{ ...file, here: false }]);
        expect(posted(f, '/api/files/fetch')).toEqual([{ space: 'public', path: 'd/r.pdf', from: ['home', 'lin'], version: 'x:1:me', size: 1 }]);
      });

      it('removed here: the preview closes once the copy is gone, and what stays is counted', async () => {
        const kept = (n: number) => () => json({ kept: n });
        const e = { ...file, on: ['home'] };
        useFilesStore.setState({ preview: { space: 'public', path: file.path, text: 'x' } });
        vi.stubGlobal('fetch', lists([e], kept(1)));
        expect(await useFilesStore.getState().removeHere('public', file)).toBe(1);
        expect(useFilesStore.getState().preview).not.toBeNull();
        const f = lists([{ ...e, here: false }], kept(0));
        vi.stubGlobal('fetch', f);
        expect(await useFilesStore.getState().removeHere('public', file)).toBe(0);
        expect(sent(f)).toEqual(['POST /api/spaces/public/remove {"path":"d/r.pdf","version":"x:1:me"}']);
        expect(useFilesStore.getState().preview).toBeNull();
      });

      it('Private works the same', async () => {
        const f = lists([{ ...file, on: ['home'] }], () => json({ kept: 0 }));
        vi.stubGlobal('fetch', f);
        const e = { ...file, on: [home] };
        await useFilesStore.getState().load('private');
        expect(useFilesStore.getState().entries.private).toHaveLength(1);
        await useFilesStore.getState().renameEverywhere('private', e, 'd/s.pdf');
        await useFilesStore.getState().removeHere('private', e);
        await useFilesStore.getState().removeEverywhere('private', e);
        expect(sent(f)).toEqual([
          'POST /api/spaces/private/rename {"path":"d/r.pdf","version":"x:1:me","to":"d/s.pdf"}',
          'POST /api/spaces/private/remove {"path":"d/r.pdf","version":"x:1:me"}',
          'DELETE /api/spaces/private?path=d%2Fr.pdf&version=x%3A1%3Ame',
        ]);
      });

      it('a file on no device is renamed and deleted through the own list', async () => {
        const f = lists([], () => json({ kept: 0 }));
        vi.stubGlobal('fetch', f);
        const e = { ...file, here: false, on: [] };
        await useFilesStore.getState().renameEverywhere('private', e, 'd/s.pdf');
        await useFilesStore.getState().removeEverywhere('private', e);
        expect(sent(f)).toEqual([
          'POST /api/spaces/private/rename {"path":"d/r.pdf","version":"x:1:me","to":"d/s.pdf"}',
          'DELETE /api/spaces/private?path=d%2Fr.pdf&version=x%3A1%3Ame',
        ]);
      });

      it('files that wait for space here are told by space', async () => {
        vi.stubGlobal('fetch', vi.fn(async () => json({ available: true, no_space: true, older: [], entries: [] })));
        await useFilesStore.getState().load('private');
        expect(useFilesStore.getState().noSpace).toEqual({ private: true, public: false });
        vi.stubGlobal('fetch', lists([]));
        await useFilesStore.getState().load('private');
        expect(useFilesStore.getState().noSpace.private).toBe(false);
      });

      it('they are not asked for a list, and their old one goes', async () => {
        useFilesStore.setState({ others: { private: [], public: [{ ...pc, entries }] } });
        const f = vi.fn(async () => json(entries));
        vi.stubGlobal('fetch', f);
        await useFilesStore.getState().loadOthers('public', [{ ...pc, online: true, listed: true }, { ...lin, online: false, listed: true }]);
        expect(f).not.toHaveBeenCalled();
        expect(useFilesStore.getState().others.public).toEqual([]);
        expect(useFilesStore.getState().links).toEqual({ pc: { name: 'pc', state: 'online' }, lin: { name: 'linux', state: 'offline' } });
      });

      it('an unplugged drive is said, and the list of the others stays', async () => {
        vi.stubGlobal('fetch', vi.fn(async () => json({ available: false, older: [], entries: [{ ...file, here: false, on: ['home'] }] })));
        await useFilesStore.getState().load('public');
        expect(useFilesStore.getState().error).toBe('Public folder is not available');
        expect(useFilesStore.getState().entries.public).toHaveLength(1);
        vi.stubGlobal('fetch', lists([]));
        await useFilesStore.getState().load('public');
        expect(useFilesStore.getState().error).toBeNull();
      });
    });

    it('removeEverywhere says whether the delete went through', async () => {
      const ok = vi.fn(async (url: string) => (url.includes('?') ? new Response(null, { status: 200 }) : json([])));
      vi.stubGlobal('fetch', ok);
      const e = { path: 'r.pdf', kind: 'file' as const, size: 1, modified: 1, here: false, on: [lin] };
      expect(await useFilesStore.getState().removeEverywhere('public', e)).toBe(true);
      // the holder is offline: its node answers 502
      const down = vi.fn(async (url: string) => (url.includes('?') ? new Response('offline', { status: 502 }) : json([])));
      vi.stubGlobal('fetch', down);
      expect(await useFilesStore.getState().removeEverywhere('public', e)).toBe(false);
      expect(useFilesStore.getState().error).not.toBeNull();
    });

    it('a failed removeEverywhere leaves the file listed on the device that still has it', async () => {
      const file = { path: 'r.pdf', kind: 'file' as const, size: 1, modified: 1 };
      useFilesStore.setState((s) => ({ others: { ...s.others, public: [{ ...lin, entries: [file] }] } }));
      // the holder is offline: its node answers 502, so the file was not deleted there
      vi.stubGlobal('fetch', vi.fn(async (url: string) => (url.includes('?') ? new Response('offline', { status: 502 }) : json([]))));
      const e = { ...file, here: false, on: [lin] };
      expect(await useFilesStore.getState().removeEverywhere('public', e)).toBe(false);
      expect(useFilesStore.getState().others.public[0].entries).toEqual([file]);
    });

    it('renameEverywhere renames on every device that has it', async () => {
      const f = vi.fn(async (url: string) => (url.includes('?') ? new Response(null, { status: 200 }) : json([])));
      vi.stubGlobal('fetch', f);
      await useFilesStore.getState().renameEverywhere('public', {
        path: 'r.pdf', kind: 'file', size: 1, modified: 1, here: false, on: [lin, pc],
      }, 's.pdf');
      const patches = f.mock.calls.filter((c) => ((c as unknown[])[1] as RequestInit | undefined)?.method === 'PATCH').map((c) => c[0]);
      expect(patches).toEqual(['/api/nodes/lin/files/public?path=r.pdf', '/api/nodes/pc/files/public?path=r.pdf']);
    });

    /** This device ('me') and a server whose transfer ends in `state`. */
    const moveServer = (state: string) =>
      vi.fn(async (url: string, init?: RequestInit) => {
        if (url === '/api/nodes') return json([{ node_id: 'me', name: 'pc', is_self: true, online: true }]);
        if (url === '/api/spaces/private') return listed([{ path: 'docs/a.md', kind: 'file', size: 1, modified: 1, here: false, on: ['lin'] }]);
        if (url === '/api/spaces/public') return listed([]);
        if (url === '/api/files/fetch') return json({ id: 't1' });
        if (url === '/api/transfers') {
          return json([{ id: 't1', space: 'public', path: 'docs/a.md', to_space: 'private', to_path: 'docs/a (1).md', from: 'me', from_name: 'pc', bytes_done: 3, total: 3, state, reason: state === 'failed' ? 'saving failed' : undefined }]);
        }
        if (init?.method === 'DELETE') return new Response(null, { status: 200 });
        return json([]);
      });

    it('moveToPrivate has this device copy into Private (never over a file there), then removes every Public copy', async () => {
      console.log('[Step 1/2] a.md is here and on linux; Private already has an a.md in docs');
      const f = moveServer('done');
      vi.stubGlobal('fetch', f);
      await useFilesStore.getState().moveToPrivate({
        path: 'docs/a.md', kind: 'file', size: 3, modified: 1, here: true, on: [lin],
      });
      console.log('[Step 2/2] stored as docs/a (1).md in Private; Public copies gone');
      expect(posted(f, '/api/files/fetch')).toEqual([
        { space: 'public', path: 'docs/a.md', from: ['me'], to_space: 'private', to_path: 'docs/a (1).md', size: 3 },
      ]);
      const deletes = f.mock.calls.filter((c) => ((c as unknown[])[1] as RequestInit | undefined)?.method === 'DELETE').map((c) => c[0]);
      expect(deletes).toEqual(['/api/spaces/public?path=docs%2Fa.md', '/api/nodes/lin/files/public?path=docs%2Fa.md']);
    });

    it('moveToPrivate of a file only elsewhere pulls it from the devices that have it', async () => {
      const f = moveServer('done');
      vi.stubGlobal('fetch', f);
      await useFilesStore.getState().moveToPrivate({
        path: 'docs/a.md', kind: 'file', size: 3, modified: 1, here: false, on: [lin, pc],
      });
      expect(posted(f, '/api/files/fetch')[0].from).toEqual(['lin', 'pc']);
    });

    it('moveToPrivate keeps the Public copies when the copy failed', async () => {
      const f = moveServer('failed');
      vi.stubGlobal('fetch', f);
      await useFilesStore.getState().moveToPrivate({ path: 'docs/a.md', kind: 'file', size: 3, modified: 1, here: true, on: [] });
      expect(f.mock.calls.some((c) => ((c as unknown[])[1] as RequestInit | undefined)?.method === 'DELETE')).toBe(false);
      expect(useTransfersStore.getState().list[0].reason).toBe('saving failed');
    });

    it('moveToPrivate refused up front says why and keeps the Public copies', async () => {
      const f = vi.fn(async (url: string) => {
        if (url === '/api/nodes') return json([{ node_id: 'me', name: 'pc', is_self: true, online: true }]);
        if (url === '/api/files/fetch') return new Response('{"error":"not enough space"}', { status: 507 });
        return url.startsWith('/api/spaces/') ? listed([]) : json([]);
      });
      vi.stubGlobal('fetch', f);
      await useFilesStore.getState().moveToPrivate({ path: 'a.md', kind: 'file', size: 3, modified: 1, here: true, on: [] });
      expect(f.mock.calls.some((c) => ((c as unknown[])[1] as RequestInit | undefined)?.method === 'DELETE')).toBe(false);
      expect(useFilesStore.getState().error).toBe('not enough space');
    });
  });

  describe('connecting and the cache', () => {
    const CACHE = 'octo.files.cache';
    const pc = { id: 'pc', name: 'pc' };
    const lin = { id: 'lin', name: 'linux' };
    const pcFiles: FileEntry[] = [
      { path: 'design', kind: 'dir', size: 0, modified: 1 },
      { path: 'design/a.png', kind: 'file', size: 9, modified: 1 },
      { path: 'old.txt', kind: 'file', size: 1, modified: 1 },
    ];
    const down = () => new Response('{"error":"node unreachable"}', { status: 502 });
    const state = () => useFilesStore.getState();

    it('a node that has not answered yet is connecting, not an error', async () => {
      console.log('[Step 1/2] linux does not answer');
      vi.stubGlobal('fetch', vi.fn(async () => down()));
      await state().loadOthers('public', [lin]);
      console.log('[Step 2/2] state says connecting, no error text');
      expect(state().links.lin).toEqual({ name: 'linux', state: 'connecting' });
      expect(state().error).toBeNull();
    });

    it('after repeated misses the device is offline; one answer brings it back', async () => {
      let up = false;
      vi.stubGlobal('fetch', vi.fn(async () => (up ? json(pcFiles) : down())));
      for (let i = 0; i < 3; i++) await state().loadOthers('public', [pc]);
      expect(state().links.pc.state).toBe('offline');
      up = true;
      await state().loadOthers('public', [pc]);
      expect(state().links.pc.state).toBe('online');
      expect(state().others.public).toEqual([{ ...pc, entries: pcFiles }]);
    });

    it('a failed load shows its error; a good load clears it', async () => {
      vi.stubGlobal('fetch', vi.fn(async () => new Response('{"error":"disk failure"}', { status: 500 })));
      await state().load('public');
      expect(state().error).toBe('disk failure');
      vi.stubGlobal('fetch', lists(entries));
      await state().load('public');
      expect(state().error).toBeNull();
    });

    it('this device\'s files are loaded and changed here whichever device is open for chats', async () => {
      console.log('[Step 1/3] pc is open for chats');
      const { setNodeBase } = await import('../api/client');
      setNodeBase('lin');
      const f = lists(entries, () => json([]));
      vi.stubGlobal('fetch', f);
      console.log('[Step 2/3] list, preview, upload, mkdir, rename, delete');
      await state().load('public');
      await state().load('private');
      await state().upload('public', '', [new File(['x'], 'a')]);
      await state().mkdir('public', 'd');
      const a = { path: 'a', kind: 'file' as const, size: 1, modified: 1, here: true, on: [] };
      await state().renameEverywhere('public', a, 'b');
      await state().removeEverywhere('public', { ...a, path: 'b' });
      setNodeBase(null);
      console.log('[Step 3/3] nothing went through the open device, nothing cached for it');
      expect(f.mock.calls.map((c) => c[0] as string).filter((u) => u.includes('/nodes/'))).toEqual([]);
      expect(state().entries.public).toEqual(entries);
      expect(localStorage.length).toBe(0);
    });

    it('an upload meant for a chat goes to the chat device and leaves the local list alone', async () => {
      const f = vi.fn(async () => json([{ path: 'x/a', kind: 'file', size: 1, modified: 1 }]));
      vi.stubGlobal('fetch', f);
      const got = await state().upload('public', 'x', [new File(['x'], 'a')], 'lin');
      expect(got).toHaveLength(1);
      expect(f.mock.calls.map((c) => (c as unknown[])[0])).toEqual(['/api/nodes/lin/files/public?path=x']);
    });

    it('an action that hits an unreachable device never shows the raw message', async () => {
      vi.stubGlobal('fetch', vi.fn(async () => down()));
      await state().removeEverywhere('public', {
        path: 'r.pdf', kind: 'file', size: 1, modified: 1, here: false, on: [{ id: 'lin', name: 'linux' }],
      });
      expect(state().error).not.toMatch(/node unreachable/);
      expect(state().error).toBe('Device unreachable');
    });

    it('fresh entries are cached; a re-created store shows them stale before any answer', async () => {
      console.log('[Step 1/3] pc answers once');
      vi.stubGlobal('fetch', vi.fn(async () => json(pcFiles)));
      await state().loadOthers('public', [pc]);
      expect(JSON.parse(localStorage.getItem(CACHE) ?? '{}')).toEqual({ pc: pcFiles });
      console.log('[Step 2/3] app restarts: new store, pc never answers');
      vi.resetModules();
      const fresh = (await import('./files')).useFilesStore;
      vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(() => {})));
      void fresh.getState().loadOthers('public', [pc]);
      console.log('[Step 3/3] last known entries are on screen, marked connecting');
      expect(fresh.getState().others.public).toEqual([{ ...pc, entries: pcFiles, stale: 'connecting' }]);
      expect(fresh.getState().links.pc.state).toBe('connecting');
    });

    it('a refresh replaces the cached entries, deletions included', async () => {
      vi.stubGlobal('fetch', vi.fn(async () => json(pcFiles)));
      await state().loadOthers('public', [pc]);
      const left = pcFiles.slice(0, 2);
      vi.stubGlobal('fetch', vi.fn(async () => json(left)));
      await state().loadOthers('public', [pc]);
      expect(state().others.public).toEqual([{ ...pc, entries: left }]);
      expect(JSON.parse(localStorage.getItem(CACHE) ?? '{}')).toEqual({ pc: left });
    });

    it('a failed refresh keeps the cached entries and does not overwrite the cache', async () => {
      vi.stubGlobal('fetch', vi.fn(async () => json(pcFiles)));
      await state().loadOthers('public', [pc]);
      vi.stubGlobal('fetch', vi.fn(async () => down()));
      await state().loadOthers('public', [pc]);
      expect(state().others.public[0]).toEqual({ ...pc, entries: pcFiles, stale: 'connecting' });
      expect(JSON.parse(localStorage.getItem(CACHE) ?? '{}')).toEqual({ pc: pcFiles });
    });

    it('a device that is no longer in the node list loses its entries and cache', async () => {
      vi.stubGlobal('fetch', vi.fn(async () => json(pcFiles)));
      await state().loadOthers('public', [pc, lin]);
      expect(Object.keys(JSON.parse(localStorage.getItem(CACHE) ?? '{}')).sort()).toEqual(['lin', 'pc']);
      await state().loadOthers('public', [pc]);
      expect(state().others.public.map((h) => h.id)).toEqual(['pc']);
      expect(Object.keys(JSON.parse(localStorage.getItem(CACHE) ?? '{}'))).toEqual(['pc']);
      expect(state().links.lin).toBeUndefined();
      state().prune(['me']);
      expect(localStorage.getItem(CACHE)).toBe('{}');
    });

    it('Private is never written to storage', async () => {
      vi.stubGlobal('fetch', vi.fn(async () => json(pcFiles)));
      await state().loadOthers('private', [pc]);
      expect(state().others.private[0].entries).toEqual(pcFiles);
      expect(localStorage.getItem(CACHE)).toBeNull();
      await state().load('private');
      expect(localStorage.length).toBe(0);
    });

    it('getHere takes the file from a device that answered, skipping a cached-only holder', async () => {
      const f = vi.fn(async (url: string) => (url === '/api/files/fetch' ? json({ id: 't1' }) : json([])));
      vi.stubGlobal('fetch', f);
      const got = await state().getHere('public', [
        { path: 'old.txt', kind: 'file', size: 1, modified: 1, here: false, on: [{ ...lin, stale: 'offline' }, pc] },
      ]);
      expect(got).toBe(1);
      expect(posted(f, '/api/files/fetch')).toEqual([{ space: 'public', path: 'old.txt', from: ['pc'], size: 1 }]);
    });

    it('one device that times out holds up no other; its cached files stay (#95)', async () => {
      console.log('[Step 1/4] cache from the previous run: Beta and Gamma each with one Public file');
      const beta = { id: 'beta', name: 'Beta' };
      const gamma = { id: 'gamma', name: 'Gamma' };
      const betaFiles = [{ path: 'public-Beta.txt', kind: 'file' as const, size: 9, modified: 1 }];
      const gammaFiles = [{ path: 'public-Gamma.txt', kind: 'file' as const, size: 9, modified: 1 }];
      localStorage.setItem(CACHE, JSON.stringify({ beta: betaFiles, gamma: gammaFiles }));
      vi.resetModules();
      const fresh = (await import('./files')).useFilesStore;

      console.log('[Step 2/4] Beta (stale online) does not answer yet; Gamma answers at once');
      let betaReply: (r: Response) => void = () => {};
      vi.stubGlobal(
        'fetch',
        vi.fn((url: string) =>
          url.startsWith('/api/nodes/beta/')
            ? new Promise<Response>((res) => (betaReply = res))
            : Promise.resolve(json(gammaFiles)),
        ),
      );
      const done = fresh.getState().loadOthers('public', [beta, gamma]);
      for (let i = 0; i < 5; i++) await new Promise((r) => setTimeout(r, 0));

      console.log('[Step 3/4] Gamma is live, Beta shows its cached files while connecting');
      expect(fresh.getState().others.public).toEqual([
        { ...beta, entries: betaFiles, stale: 'connecting' },
        { ...gamma, entries: gammaFiles },
      ]);
      expect(fresh.getState().links.gamma.state).toBe('online');

      console.log('[Step 4/4] Beta fails: still listed from cache, the cache keeps it');
      betaReply(down());
      await done;
      expect(fresh.getState().others.public.map((h) => h.id)).toEqual(['beta', 'gamma']);
      expect(fresh.getState().others.public[0].entries).toEqual(betaFiles);
      expect(JSON.parse(localStorage.getItem(CACHE) ?? '{}')).toEqual({ beta: betaFiles, gamma: gammaFiles });
    });

    it('a late miss from an older load does not undo a newer "offline"', async () => {
      console.log('[Step 1/3] Beta is asked and hangs');
      const beta = { id: 'beta', name: 'Beta' };
      let betaReply: (r: Response) => void = () => {};
      vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>((res) => (betaReply = res))));
      const old = state().loadOthers('public', [beta]);
      console.log('[Step 2/3] the node list now reports Beta offline: a new load marks it so');
      await state().loadOthers('public', [{ ...beta, online: false }]);
      expect(state().links.beta.state).toBe('offline');
      console.log('[Step 3/3] the old request finally fails: Beta stays offline');
      betaReply(down());
      await old;
      expect(state().links.beta.state).toBe('offline');
    });
  });
});

describe('files Octo has no preview for', () => {
  const zip = Uint8Array.of(0x50, 0x4b, 3, 4, 0, 0);
  const setup = (body: Uint8Array | string) => {
    const f = vi.fn(async (url: string) => (url.includes('/content') ? new Response(body as BodyInit) : json({})));
    vi.stubGlobal('fetch', f);
    return f;
  };
  const OPEN = '/api/settings/files/open-with';
  beforeEach(() => useFilesStore.setState({ preview: null, error: null, otherApps: { public: true, private: false } }));
  afterEach(() => {
    vi.unstubAllGlobals();
    useFilesStore.setState({ preview: null, otherApps: { public: false, private: false } });
  });

  it('open in another app', async () => {
    const f = setup(zip);
    await useFilesStore.getState().open('public', 'apk/octo.apk');
    expect(posted(f, OPEN)).toEqual([{ space: 'public', path: 'apk/octo.apk', choose: false }]);
    expect(useFilesStore.getState().preview).toBeNull();
  });

  it('are opened once by a double tap', async () => {
    const f = setup(zip);
    const { open } = useFilesStore.getState();
    await Promise.all([open('public', 'b.zip'), open('public', 'b.zip')]);
    expect(posted(f, OPEN)).toHaveLength(1);
    await open('public', 'b.zip');
    expect(posted(f, OPEN)).toHaveLength(2);
  });

  it('stay here where other apps may not have them', async () => {
    const f = setup(zip);
    await useFilesStore.getState().open('private', 'a.zip');
    expect(posted(f, OPEN)).toEqual([]);
    expect(useFilesStore.getState().preview?.path).toBe('a.zip');
  });

  it('are not text and images, which keep their preview', async () => {
    const f = setup('Привет');
    await useFilesStore.getState().open('public', 'a.txt');
    expect(useFilesStore.getState().preview?.text).toBe('Привет');
    expect(posted(f, OPEN)).toEqual([]);
  });

  it('of Private too, where other apps may have them', async () => {
    useFilesStore.setState({ otherApps: { public: true, private: true } });
    const f = setup(zip);
    await useFilesStore.getState().open('private', 'Trip/a.zip');
    expect(posted(f, OPEN)).toEqual([{ space: 'private', path: 'Trip/a.zip', choose: false }]);
  });

  it('from the menu always ask for the app, and a refusal is shown', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response(JSON.stringify({ error: 'No app on this phone opens this file' }), { status: 400 })));
    await useFilesStore.getState().openInApp('public', 'a.xyz');
    expect(useFilesStore.getState().error).toBe('No app on this phone opens this file');
  });
});
