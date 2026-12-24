import { defineConfig } from 'vite';
import { POLICY } from './src/policy.ts';

export default defineConfig({
  // GitHub Pages serves the site from a subfolder.
  base: './',
  worker: { format: 'es' },
  // So the tests run under it too.
  preview: { headers: { 'Content-Security-Policy': POLICY } },
  build: {
    target: 'esnext',
    assetsInlineLimit: 0,
    rolldownOptions: {
      input: ['index.html', 'src/sw.ts'],
      output: {
        // A service worker needs a name that stays, and only rules what is beside or below it.
        entryFileNames: ({ name }) => (name === 'sw' ? 'sw.js' : 'assets/[name]-[hash].js'),
      },
    },
  },
});
