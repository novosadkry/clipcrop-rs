import { defineConfig } from '@playwright/test';

// Tests the site in `dist`. Build it first.
export default defineConfig({
  testDir: 'tests',
  globalSetup: './tests/setup.ts',
  timeout: 60_000,
  // Each one decodes videos and draws without a graphics card, and needs most of a
  // processor. With too many at once, those that play in real time fail.
  workers: process.env.CI ? 2 : 4,
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  reporter: [['list']],
  use: {
    baseURL: 'http://localhost:4173',
    viewport: { width: 1000, height: 700 },
    // It would hide the requests that tests change. `offline.spec.ts` tests it.
    serviceWorkers: 'block',
    // Otherwise the page may not play sound before the first click, as in a real browser.
    launchOptions: { args: ['--autoplay-policy=no-user-gesture-required'] },
  },
  webServer: {
    command: 'npx vite preview --port 4173 --strictPort',
    url: 'http://localhost:4173',
    reuseExistingServer: !process.env.CI,
  },
});
