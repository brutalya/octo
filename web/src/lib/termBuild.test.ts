// @vitest-environment node
import { transform } from 'esbuild';
import { expect, it } from 'vitest';
import code from '@xterm/xterm/lib/xterm.mjs?raw';
import config from '../../vite.config';

/** The answer to a mode query (vim sends it) is the place that broke in the built app only. */
it('the emulator still answers mode queries after minification', async () => {
  const target = config.build?.target as string;
  const { code: built } = await transform(code, { minify: true, target, format: 'esm' });
  const start = built.lastIndexOf('requestMode(');
  const body = built.slice(start, built.indexOf('this._coreService.decPrivateModes', start));
  expect(body).toContain('NOT_RECOGNIZED');
  expect(body).not.toContain('void 0||');
});
