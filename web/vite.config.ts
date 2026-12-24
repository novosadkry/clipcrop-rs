import { defineConfig } from 'vite';

export default defineConfig({
  // GitHub Pages serves the site from a subfolder.
  base: './',
  worker: { format: 'es' },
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
