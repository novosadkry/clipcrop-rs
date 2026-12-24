import { defineConfig } from '@playwright/test';
import base from './playwright.config.ts';

// Runs all tests in the installed Firefox, or in the one that the variable FIREFOX names.
// Without a sound device those with sound fail.
export default defineConfig({
  ...base,
  workers: 2,
  use: {
    ...base.use,
    browserName: 'firefox',
    channel: 'moz-firefox',
    headless: false,
    // Sound before the first click, as in the tests with Chromium.
    launchOptions: { executablePath: process.env.FIREFOX, firefoxUserPrefs: { 'media.autoplay.default': 0 } },
  },
});
