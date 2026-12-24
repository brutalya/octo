/// <reference types="vitest/config" />
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: { '/api': { target: 'http://127.0.0.1:7878', changeOrigin: true } },
  },
  // With older targets esbuild breaks `let x; f(x ||= {})` in @xterm/xterm (see termBuild.test.ts).
  build: { target: 'es2021' },
  test: {
    globals: true,
    environment: 'jsdom',
    setupFiles: ['./src/test/setup.ts'],
  },
});
