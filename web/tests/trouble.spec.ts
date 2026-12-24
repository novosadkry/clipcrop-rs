// What the page does when the sound device, the worker or the graphics fail.
import { expect, test, type Page } from '@playwright/test';
import { SMALL, drop, open, settled, start } from './app.ts';
import { clip } from './clips.ts';

test.use({ viewport: SMALL });

declare global {
  /** The newest one. */
  var context: AudioContext;
}

/**
 * Remembers the audio device, and makes it as slow as wireless headphones. It says that
 * it runs, but its clock stands still for the first `delay` milliseconds.
 */
function watchSound(delay: number): void {
  const { getOutputTimestamp, resume, suspend } = AudioContext.prototype;
  globalThis.AudioContext = class extends AudioContext {
    constructor(options?: AudioContextOptions) {
      super(options);
      globalThis.context = this;
      this.getOutputTimestamp = () => {
        const { contextTime, performanceTime } = getOutputTimestamp.call(this);
        return { contextTime: Math.max(contextTime! - 0.25, 0), performanceTime };
      };
      if (delay === 0) return;
      void suspend.call(this);
      this.resume = () => Promise.resolve();
      Object.defineProperty(this, 'state', { get: () => 'running', configurable: true });
      setTimeout(() => {
        void resume.call(this);
        Reflect.deleteProperty(this, 'resume');
        Reflect.deleteProperty(this, 'state');
      }, delay);
    }
  };
}

/** How far the sound is ahead of the picture, in seconds. The clip has 4 s. */
const difference = (page: Page) =>
  page.evaluate(async () => {
    const differences: number[] = [];
    let seen = spy.shown.length;
    const end = performance.now() + 1500;
    while (performance.now() < end) {
      await new Promise(requestAnimationFrame);
      const heard = spy.heard();
      if (spy.shown.length === seen) continue;
      seen = spy.shown.length;
      // The newest one, because others were stopped.
      const piece = spy.pieces.findLast(({ start, channels }) => heard >= start && heard < start + channels[0]!.length);
      if (!piece) continue;
      const time = piece.channels[0]![Math.floor(heard - piece.start)]! * 10;
      differences.push(((time - spy.shown.at(-1)!.number / 30 + 6) % 4) - 2);
    }
    differences.sort((a, b) => a - b);
    return { middle: differences[differences.length >> 1] ?? NaN, count: differences.length };
  });

async function expectTogether(page: Page): Promise<void> {
  // Firefox needs a while for a new device.
  await page.waitForFunction(() => spy.pieces.some(({ start }) => spy.heard() > start), null, { timeout: 3000 });
  const { middle, count } = await difference(page);
  expect(count).toBeGreaterThan(10);
  expect(Math.abs(middle), `${middle} s`).toBeLessThan(0.06);
}

/** The longest time without a new picture until now, in milliseconds. */
const longestBreak = (page: Page) =>
  page.evaluate(() => {
    const times = [...spy.shown.map(({ at }) => at), performance.now()];
    return Math.max(...times.slice(1).map((time, index) => time - times[index]!));
  });

test('goes on without a break when the sound device starts late', async ({ page }) => {
  await page.addInitScript(watchSound, 1500);
  await start(page);
  await open(page, clip('ramp.mov'));
  await page.waitForFunction(() => spy.shown.length > 5);
  await page.evaluate(() => (spy.shown = []));
  await page.waitForTimeout(1800);
  expect(await longestBreak(page)).toBeLessThan(300);
  await expectTogether(page);
});

test('joins the pictures again after the sound device stood still', async ({ page }) => {
  await page.addInitScript(watchSound, 0);
  await start(page);
  await open(page, clip('ramp.mov'));
  await expectTogether(page);
  await page.evaluate(async () => {
    spy.shown = [];
    await context.suspend();
    await new Promise((resolve) => setTimeout(resolve, 700));
    await context.resume();
  });
  await page.waitForTimeout(500);
  expect(await longestBreak(page)).toBeLessThan(300);
  await expectTogether(page);
});

test('finds another sound device when the first one is gone', async ({ page }) => {
  await page.addInitScript(watchSound, 0);
  await start(page);
  await open(page, clip('ramp.mov'));
  /** Loses the device, does something at once, and waits for the next device. */
  const lose = async (action: 'nothing' | 'seek' | 'pause') => {
    await page.waitForFunction(() => spy.pieces.length > 0);
    await page.evaluate(async (action) => {
      const old = context;
      old.dispatchEvent(new Event('error'));
      await new Promise((resolve) => setTimeout(resolve, 100));
      if (action === 'seek') clipcropEngine.seek(2, true);
      if (action === 'pause') clipcropEngine.setPaused(true);
      spy.pieces = [];
      while (context === old) await new Promise((resolve) => setTimeout(resolve, 20));
    }, action);
    await page.waitForTimeout(800);
  };
  await lose('nothing');
  await expectTogether(page);
  await lose('seek');
  await expectTogether(page);
  await lose('pause');
  expect(await page.evaluate(() => spy.pieces.length)).toBe(0);
});

test('plays and steps on after an error', async ({ page }) => {
  await start(page);
  await open(page, clip('plain.mp4'));
  await page.evaluate(() => {
    clipcropEngine.setPaused(true);
    clipcropEngine.seek(1, true);
  });
  await settled(page);
  await page.evaluate(() => {
    clipcropEngine.player.fail('Broken for a test.');
    clipcropEngine.step(true, false);
  });
  expect((await settled(page)).number).toBe(31);
  await page.evaluate(() => {
    clipcropEngine.player.fail('Broken for a test.');
    spy.shown = [];
    clipcropEngine.setPaused(false);
  });
  await page.waitForFunction(() => spy.shown.length > 5);
  expect(await page.evaluate(() => spy.shown[0]!.number)).toBe(31);
});

test('says so if the worker cannot start', async ({ page }) => {
  await page.route('**/media.worker*.js', (route) => route.abort());
  await start(page);
  for (let i = 0; i < 2; i++) {
    await page.evaluate(() => (spy.errors = []));
    await drop(page, clip('plain.mp4'));
    await page.waitForFunction(() => spy.errors.length > 0, null, { timeout: 5000 });
  }
});

test('says that it needs WebGL 2', async ({ page }) => {
  await page.addInitScript(() => {
    const { getContext } = HTMLCanvasElement.prototype;
    HTMLCanvasElement.prototype.getContext = function (this: HTMLCanvasElement, kind: string, ...rest: unknown[]) {
      return kind === 'webgl2' ? null : (getContext as (...values: unknown[]) => unknown).call(this, kind, ...rest);
    } as typeof getContext;
  });
  await page.goto('/');
  await expect(page.locator('#message')).toHaveText(/needs WebGL 2/);
});

test('is silent after it stopped for good', async ({ page }) => {
  await page.addInitScript(watchSound, 0);
  await start(page);
  await open(page, clip('ramp.mov'));
  await page.waitForFunction(() => spy.pieces.length > 0);
  await page.evaluate(() => document.getElementById('clipcrop')!.dispatchEvent(new Event('webglcontextlost')));
  await expect(page.locator('#message')).toHaveText(/Reload the page/);
  await page.waitForFunction(() => context.state === 'closed');
  await page.evaluate(() => {
    spy.pieces = [];
    clipcropEngine.setPaused(true);
    clipcropEngine.setPaused(false);
  });
  await page.waitForTimeout(500);
  expect(await page.evaluate(() => spy.pieces.length)).toBe(0);
});

test('leaves no decoder open', async ({ page }) => {
  // The worker tells how many there are.
  const counting = `{
    const channel = new BroadcastChannel('decoders');
    const all = [];
    const Decoder = VideoDecoder;
    globalThis.VideoDecoder = class extends Decoder {
      constructor(init) { super(init); all.push(this); }
    };
    // After an error they close themselves.
    setInterval(() => channel.postMessage(all.filter(({ state }) => state !== 'closed').length), 100);
  }\n`;
  await page.route('**/media.worker*.js', async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, body: counting + (await response.text()) });
  });
  await page.addInitScript(() => {
    new BroadcastChannel('decoders').onmessage = ({ data }) => Object.assign(globalThis, { decoders: data });
  });
  await start(page);
  const decoders = () => page.evaluate(() => (globalThis as unknown as { decoders: number }).decoders);
  for (const name of ['plain.mp4', 'damaged.mp4', 'silent.mp4']) {
    await open(page, clip(name));
    await page.evaluate(() => clipcropEngine.setPaused(true));
    for (const time of [3, 1, 2]) await page.evaluate((time) => clipcropEngine.seek(time, true), time);
    await settled(page);
    // Only the one for the pictures after this one, unless it has already found damage.
    await page.waitForTimeout(500);
    expect(await decoders(), name).toBeLessThanOrEqual(1);
  }
});
