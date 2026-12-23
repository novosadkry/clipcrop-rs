// Browsers allow sound only after a click or a key.
import { expect, test } from '@playwright/test';
import { SMALL, open, start } from './app.ts';
import { clip } from './clips.ts';

test.use({ viewport: SMALL });

/** Does what a browser does. For it, every call from Playwright counts as a click. */
function blockSound(): void {
  const { resume } = AudioContext.prototype;
  let isAllowed = false;
  const waiting: (() => void)[] = [];
  addEventListener('pointerdown', () => (isAllowed = true), { capture: true, once: true });
  AudioContext.prototype.resume = function () {
    if (!isAllowed) return new Promise((resolve) => waiting.push(resolve));
    return resume.call(this).then(() => waiting.splice(0).forEach((done) => done()));
  };
  globalThis.AudioContext = class extends AudioContext {
    constructor(options?: AudioContextOptions) {
      super(options);
      if (!isAllowed) void this.suspend();
    }
  };
}

test('plays without sound until the first click, and then with it', async ({ page }) => {
  await page.addInitScript(blockSound);
  await start(page);
  await open(page, clip('ramp.mov'));
  await page.waitForFunction(() => spy.shown.length > 20);
  expect(await page.evaluate(() => spy.pieces.length)).toBe(0);
  await page.mouse.click(350, 250);
  await page.waitForFunction(() => spy.pieces.length > 0);
  await page.evaluate(() => (spy.shown = []));
  await page.waitForTimeout(1000);
  // The sound joined where the pictures are.
  const { difference, shown } = await page.evaluate(() => {
    const heard = spy.heard();
    const piece = spy.pieces.find(({ start, channels }) => heard >= start && heard < start + channels[0]!.length)!;
    const time = piece.channels[0]![Math.floor(heard - piece.start)]! * 10;
    return { difference: (time - spy.number() / 30 + 6) % 4, shown: spy.shown };
  });
  expect(Math.abs(difference - 2)).toBeLessThan(0.1);
  // This machine may draw slowly.
  expect(shown.length).toBeGreaterThan(10);
});
