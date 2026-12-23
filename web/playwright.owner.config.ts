import { defineConfig } from '@playwright/test';
import base from './playwright.config.ts';

// Runs the export tests in the installed Chrome and Edge, whose encoders the cloud does
// not have. They show their windows, because otherwise they may not use the graphics card.
export default defineConfig({
  ...base,
  testMatch: 'export.spec.ts',
  // Graphics cards encode only a few videos at once.
  workers: 1,
  projects: [
    { name: 'Chrome', use: { channel: 'chrome', headless: false } },
    { name: 'Edge', use: { channel: 'msedge', headless: false } },
  ],
});
