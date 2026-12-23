import { defineConfig } from 'vite';

export default defineConfig({
  // GitHub Pages serves the site from a subfolder.
  base: './',
  worker: { format: 'es' },
  build: { target: 'esnext', assetsInlineLimit: 0 },
});
