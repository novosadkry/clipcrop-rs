// Fingers in the size of a phone, held upright and on its side.
import { expect, test, type CDPSession, type Download, type Page } from '@playwright/test';
import type { Order } from '../src/messages.ts';
import { open, settled, start } from './app.ts';
import { clip } from './clips.ts';

const UPRIGHT = { width: 393, height: 659 };
const ON_ITS_SIDE = { width: 667, height: 325 };

test.use({ viewport: UPRIGHT, hasTouch: true });
test.skip(({ browserName }) => browserName !== 'chromium', 'Only Chromium lets a test move fingers.');

type Point = [number, number];

/** What a finger can reach upright. */
const RESULT: Point = [160, 26];
const EXPORT: Point = [279, 26];
const BACK: Point = [28, 573];
const PAUSE: Point = [72, 573];
const FORWARD: Point = [116, 573];
/** In the export panel of a clip with sound. */
const FILE_SIZE: Point = [210, 328];
const START: Point = [200, 626];
/** The seek bar. The playhead is dragged at the top, the selection's ends below. */
const [PLAYHEAD, HANDLES] = [603, 632];
const at = (time: number) => 36 + (321 * time) / 4;
/** The picture of a 320x180 clip, and how large one of its pixels is. */
const PICTURE = { left: 28, top: 185, right: 365 };
const SCALE = (PICTURE.right - PICTURE.left) / 320;
const on = (x: number, y: number): Point => [PICTURE.left + x * SCALE, PICTURE.top + y * SCALE];

/** Lets the interface handle the input. */
const frames = (page: Page, count = 4) =>
  page.evaluate(async (count) => {
    for (let i = 0; i < count; i++) await new Promise(requestAnimationFrame);
  }, count);

async function tap(page: Page, [x, y]: Point): Promise<void> {
  await page.touchscreen.tap(x, y);
  await frames(page);
}

/** Fingers that go down one after the other, move at the same time and are lifted. */
class Fingers {
  readonly #page: Page;
  readonly #client: CDPSession;
  readonly #frames: number;
  #down: Point[] = [];

  private constructor(page: Page, client: CDPSession, frames: number) {
    this.#page = page;
    this.#client = client;
    this.#frames = frames;
  }

  /** For a tap, wait for few frames: egui takes no press for one that lasts 0.8 s. */
  static async of(page: Page, frames = 4): Promise<Fingers> {
    return new Fingers(page, await page.context().newCDPSession(page), frames);
  }

  async #send(
    type: 'touchStart' | 'touchMove' | 'touchEnd' | 'touchCancel',
    touchPoints = this.#down.map(([x, y], id) => ({ x, y, id })),
  ): Promise<void> {
    await this.#client.send('Input.dispatchTouchEvent', { type, touchPoints });
    await frames(this.#page, this.#frames);
  }

  async press(...points: Point[]): Promise<void> {
    for (const point of points) {
      this.#down.push(point);
      await this.#send('touchStart');
    }
  }

  async move(...points: Point[]): Promise<void> {
    const from = this.#down;
    for (let step = 1; step <= 5; step++) {
      this.#down = from.map(([x, y], id) => {
        const [toX, toY] = points[id]!;
        return [x + ((toX - x) * step) / 5, y + ((toY - y) * step) / 5];
      });
      await this.#send('touchMove');
    }
  }

  async lift(): Promise<void> {
    this.#down = [];
    await this.#send('touchEnd');
  }

  async cancel(): Promise<void> {
    this.#down = [];
    await this.#send('touchCancel');
  }

  /** Lifts only one. No other finger can be moved or lifted by itself afterwards. */
  async liftOnly(id: number): Promise<void> {
    const [x, y] = this.#down[id]!;
    // The protocol wants the ones that are lifted.
    await this.#send('touchEnd', [{ x, y, id }]);
  }

  /** Moves only one, which stays down. */
  async moveOnly(id: number, [x, y]: Point): Promise<void> {
    this.#down[id] = [x, y];
    await this.#send('touchMove', [{ x, y, id }]);
  }

  async drag(from: Point, to: Point): Promise<void> {
    await this.press(from);
    await this.move(to);
    await this.lift();
  }
}

/** What an export would do, without one. Opens the panel for it and closes it again. */
async function order(page: Page): Promise<Order> {
  await page.evaluate(() => {
    clipcropEngine.export = async (order) => {
      Object.assign(globalThis, { order: JSON.parse(order) });
      return undefined;
    };
  });
  await tap(page, EXPORT);
  await tap(page, START);
  const order = await page.waitForFunction(() => (globalThis as { order?: Order }).order);
  await frames(page);
  await tap(page, EXPORT);
  return order.evaluate((order) => {
    Object.assign(globalThis, { order: undefined });
    return order!;
  });
}

test.describe('on a phone', () => {
  test.beforeEach(async ({ page }) => {
    // Without a listener from the start, the first dialog would be the browser's.
    page.on('filechooser', () => {});
    await start(page);
    // Until then an export cannot be started.
    await page.evaluate(() => clipcropEngine.tryEncoders());
  });

  test('a tap opens a clip', async ({ page }) => {
    const [dialog] = await Promise.all([page.waitForEvent('filechooser'), tap(page, [196, 354])]);
    await dialog.setFiles(clip('silent.mp4'));
    await expect(page).toHaveTitle('silent.mp4 - ClipCrop');
    // The dialog's field is not left behind, and the keyboard of the phone stays away.
    expect(await page.evaluate(() => [document.querySelectorAll('[type=file]').length, document.activeElement?.tagName])).toEqual([0, 'CANVAS']);
  });

  test('the dialog waits until Safari allows it', async ({ page }) => {
    await page.evaluate(() => {
      // For Safari, only the last event of a finger counts.
      let isActive = false;
      addEventListener('touchend', () => (isActive = true), { capture: true });
      Object.defineProperty(navigator, 'userActivation', { value: { get isActive() { return isActive; } } });
    });
    const [dialog] = await Promise.all([page.waitForEvent('filechooser'), tap(page, [35, 26])]);
    await dialog.setFiles(clip('silent.mp4'));
    await expect(page).toHaveTitle('silent.mp4 - ClipCrop');
  });

  test('one finger moves the crop, and two change its size', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    const fingers = await Fingers.of(page);
    // A handle at the edge can be missed by a bit.
    const [x, y] = on(0, 0);
    await fingers.drag([x - 12, y - 8], [x - 12 + 80 * SCALE, y - 8 + 44 * SCALE]);
    expect((await order(page)).crop).toEqual({ x: 80, y: 44, w: 240, h: 136 });
    await fingers.drag(on(200, 100), on(180, 80));
    expect((await order(page)).crop).toEqual({ x: 60, y: 24, w: 240, h: 136 });
    // Both fingers go in to the half of their distance, around the middle of the crop.
    await fingers.press(on(100, 92), on(260, 92));
    await fingers.move(on(140, 92), on(220, 92));
    await fingers.lift();
    const { x: left, y: top, w, h } = (await order(page)).crop;
    expect([w / 10, h / 10].map(Math.round)).toEqual([12, 7]);
    expect(Math.abs(left + w / 2 - 180)).toBeLessThanOrEqual(3);
    expect(Math.abs(top + h / 2 - 92)).toBeLessThanOrEqual(3);
  });

  test('two fingers enlarge the picture of the result', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    await tap(page, RESULT);
    const fingers = await Fingers.of(page);
    await fingers.press(on(120, 90), on(200, 90));
    await fingers.move(on(80, 90), on(240, 90));
    await fingers.lift();
    const { x, y, w, h } = (await order(page)).crop;
    expect([w / 10, h / 10].map(Math.round)).toEqual([16, 9]);
    expect(Math.abs(x + w / 2 - 160)).toBeLessThanOrEqual(3);
    expect(Math.abs(y + h / 2 - 90)).toBeLessThanOrEqual(3);
  });

  test('a second finger or the system ends a drag where it is', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    const fingers = await Fingers.of(page);
    await fingers.press(on(0, 0));
    await fingers.move(on(80, 46));
    await fingers.cancel();
    const { crop } = await order(page);
    expect(crop.x).toBe(80);
    // The next touch does not go on with it.
    await tap(page, on(200, 100));
    expect((await order(page)).crop).toEqual(crop);
    // The second finger does not pull the crop to where it is.
    await fingers.press(on(160, 100));
    await fingers.press(on(300, 160));
    await fingers.lift();
    expect((await order(page)).crop).toEqual(crop);
  });

  test('a finger that the system takes away is no tap', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    const fingers = await Fingers.of(page);
    await fingers.press(PAUSE);
    await fingers.cancel();
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(false);
    await tap(page, PAUSE);
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(true);
  });

  test('a second finger clicks nothing', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    const fingers = await Fingers.of(page, 1);
    // The first one rests on a button, and the button still works when it is lifted.
    await fingers.press(PAUSE, on(100, 90));
    await fingers.liftOnly(1);
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(false);
    await fingers.lift();
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(true);
    // The first one scrolls the row of crop buttons, and ends on one of them.
    await fingers.press([200, 528]);
    await fingers.move([120, 528]);
    await fingers.press(on(100, 90));
    await fingers.liftOnly(1);
    await fingers.lift();
    expect((await order(page)).crop).toEqual({ x: 0, y: 0, w: 320, h: 180 });
  });

  test('a thumb that rests on the preview does not make a pinch', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    const fingers = await Fingers.of(page);
    await fingers.drag(on(0, 0), on(80, 46));
    const { crop } = await order(page);
    await fingers.press([8, 400], [at(1), PLAYHEAD]);
    await fingers.move([8, 400], [at(3), PLAYHEAD]);
    await fingers.lift();
    expect((await order(page)).crop).toEqual(crop);
    // The other way round, after the finger on the seek bar went up into the preview.
    await fingers.press([at(1), PLAYHEAD]);
    await fingers.move([at(1), 480]);
    await fingers.press([8, 400]);
    await fingers.move([at(3), 480], [8, 400]);
    await fingers.lift();
    expect((await order(page)).crop).toEqual(crop);
  });

  test('no hover text stays when the first finger is lifted first', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    await tap(page, PAUSE);
    await page.waitForFunction(() => clipcropEngine.player.isSettled);
    const look = async () => {
      // Longer than it takes until such a text shows.
      await page.waitForTimeout(1000);
      return page.screenshot({ clip: { x: 0, y: 480, width: UPRIGHT.width, height: 179 } });
    };
    const before = await look();
    const fingers = await Fingers.of(page);
    await fingers.press(on(100, 90), [232, 573]);
    await fingers.liftOnly(0);
    await fingers.moveOnly(1, [236, 575]);
    await fingers.lift();
    expect((await look()).equals(before)).toBe(true);
  });

  test('a drag ends where it is if the page is hidden', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    const fingers = await Fingers.of(page);
    await fingers.drag(on(0, 0), on(80, 46));
    const { crop } = await order(page);
    await fingers.press(on(200, 100));
    await fingers.move(on(180, 80));
    const hide = (isHidden: boolean) =>
      page.evaluate((isHidden) => {
        Object.defineProperty(document, 'hidden', { value: isHidden, configurable: true });
        document.dispatchEvent(new Event('visibilitychange', { bubbles: true }));
      }, isHidden);
    await hide(true);
    await fingers.cancel();
    await hide(false);
    await frames(page);
    expect((await order(page)).crop).toEqual({ ...crop, x: crop.x - 20, y: crop.y - 20 });
  });

  test('the whole height of a crop button works', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    // 1:1, near its lower edge, where a scroll bar would be.
    await tap(page, [245, 546]);
    expect((await order(page)).crop).toEqual({ x: 70, y: 0, w: 180, h: 180 });
  });

  test('turning the phone ends a drag on the seek bar', async ({ page }) => {
    await page.setViewportSize(ON_ITS_SIDE);
    await open(page, clip('silent.mp4'));
    await tap(page, EXPORT);
    const fingers = await Fingers.of(page);
    await fingers.press([342, 267]);
    await fingers.move([400, 267]);
    await page.setViewportSize(UPRIGHT);
    await frames(page);
    await fingers.lift();
    await tap(page, EXPORT);
    await tap(page, PAUSE);
    await page.evaluate(() => (spy.shown = []));
    await page.waitForFunction(() => spy.shown.length > 5);
    // It starts the selection where playback is, and not where the finger was.
    await page.evaluate(() => {
      const { setLoop } = clipcropEngine;
      clipcropEngine.setLoop = (start, end) => {
        Object.assign(globalThis, { difference: start - clipcropEngine.position() });
        setLoop.call(clipcropEngine, start, end);
      };
    });
    await tap(page, [234, 573]);
    const difference = await page.evaluate(() => (globalThis as { difference?: number }).difference!);
    expect(Math.abs(difference)).toBeLessThan(0.2);
  });

  test('taps on the seek bar and the buttons', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    await tap(page, [at(2), PLAYHEAD]);
    // It plays on after a jump.
    await page.evaluate(() => (spy.shown = []));
    await page.waitForFunction(() => spy.shown.length > 5);
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(false);
    await tap(page, PAUSE);
    await tap(page, [at(2), PLAYHEAD]);
    const { number, isPaused } = await settled(page);
    expect(isPaused).toBe(true);
    expect(Math.abs(number - 60)).toBeLessThanOrEqual(1);
    await tap(page, FORWARD);
    expect((await settled(page)).number).toBe(number + 1);
    await tap(page, BACK);
    await tap(page, BACK);
    expect((await settled(page)).number).toBe(number - 1);
  });

  test('a finger moves the ends of the selection', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    const fingers = await Fingers.of(page);
    await fingers.drag([at(0) - 10, HANDLES], [at(1) - 10, HANDLES]);
    await fingers.drag([at(4) + 10, HANDLES], [at(3) + 10, HANDLES]);
    const { start, end } = await order(page);
    expect(Math.abs(start - 1)).toBeLessThan(0.05);
    expect(Math.abs(end - 3)).toBeLessThan(0.05);
  });

  test('the size of the file needs no keyboard', async ({ page }) => {
    await open(page, clip('plain.mp4'));
    await tap(page, EXPORT);
    // The panel covers the button that would stop it.
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(true);
    await tap(page, FILE_SIZE);
    // The slider for it.
    await tap(page, [130, 399]);
    expect(await page.evaluate(() => document.activeElement?.tagName)).toBe('CANVAS');
    await tap(page, EXPORT);
    const { bitrate } = await order(page);
    await tap(page, EXPORT);
    await tap(page, [170, 399]);
    await tap(page, EXPORT);
    expect((await order(page)).bitrate).toBeGreaterThan(2 * bitrate!);
  });

  test('a finger that moves up or down on a slider scrolls the panel', async ({ page }) => {
    await page.setViewportSize(ON_ITS_SIDE);
    await open(page, clip('silent.mp4'));
    await tap(page, EXPORT);
    await page.evaluate(() => {
      clipcropEngine.export = async (order) => {
        Object.assign(globalThis, { order: JSON.parse(order) });
        return undefined;
      };
    });
    const fingers = await Fingers.of(page);
    // From the lists to the slider for the quality, and then on with a finger on that.
    await fingers.drag([440, 180], [440, 90]);
    await fingers.drag([540, 120], [545, 70]);
    await tap(page, [527, 224]);
    const order = await page.waitForFunction(() => (globalThis as { order?: Order }).order);
    expect(await order.evaluate((order) => order!.quality)).toBe(21);
  });

  test('exports with the screen kept on', async ({ page }) => {
    await page.evaluate(() => {
      const locks: string[] = [];
      Object.assign(globalThis, { locks });
      const request = async () => {
        locks.push('on');
        return { release: async () => void locks.push('off') };
      };
      Object.defineProperty(navigator, 'wakeLock', { value: { request } });
    });
    const downloads: Download[] = [];
    page.on('download', (download) => downloads.push(download));
    await open(page, clip('silent.mp4'));
    await tap(page, EXPORT);
    await tap(page, START);
    await expect.poll(() => downloads.length, { timeout: 40_000 }).toBe(1);
    expect(downloads[0]!.suggestedFilename()).toBe('silent crop.mp4');
    expect(await page.evaluate(() => (globalThis as { locks?: string[] }).locks)).toEqual(['on', 'off']);
  });

  test('fits a phone on its side', async ({ page }) => {
    await page.setViewportSize(ON_ITS_SIDE);
    await open(page, clip('silent.mp4'));
    await tap(page, EXPORT);
    // Here the buttons for playback stay.
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(false);
    await tap(page, [72, 283]);
    expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(true);
    await page.evaluate(() => {
      clipcropEngine.export = async (order) => {
        Object.assign(globalThis, { order: JSON.parse(order) });
        return undefined;
      };
    });
    await tap(page, [527, 224]);
    await page.waitForFunction(() => (globalThis as { order?: Order }).order);
  });

  test('an export can be cancelled on a phone on its side', async ({ page }) => {
    await page.setViewportSize(ON_ITS_SIDE);
    await open(page, clip('silent.mp4'));
    await tap(page, EXPORT);
    await page.evaluate(() => {
      // One that goes on until it is cancelled, and has something to say.
      const warning = 'There may not be enough room for the file. The export needs about 1.3 GB.';
      clipcropEngine.exportProgress = () => JSON.stringify({ frames: 50, fraction: 0.4, speed: 2, warning });
      clipcropEngine.export = () =>
        new Promise((resolve) => {
          clipcropEngine.cancelExport = () => {
            Object.assign(globalThis, { isCancelled: true });
            resolve(undefined);
          };
        });
    });
    await tap(page, [527, 224]);
    await page.waitForTimeout(300);
    await tap(page, [429, 225]);
    await page.waitForFunction(() => (globalThis as { isCancelled?: boolean }).isCancelled);
  });

  test('the browser neither scrolls nor enlarges the page', async ({ page }) => {
    await open(page, clip('silent.mp4'));
    // eframe prevents it too. This is about the styles of the page.
    await page.evaluate(() => {
      const { preventDefault } = Event.prototype;
      Event.prototype.preventDefault = function () {
        if (!/^(touch|pointer)/.test(this.type)) preventDefault.call(this);
      };
    });
    const fingers = await Fingers.of(page);
    await fingers.press([150, 300], [250, 300]);
    await fingers.move([60, 200], [340, 400]);
    await fingers.lift();
    await fingers.drag([200, 120], [200, 600]);
    expect(await page.evaluate(() => [visualViewport!.scale, visualViewport!.pageTop, scrollY])).toEqual([1, 0, 0]);
  });
});
