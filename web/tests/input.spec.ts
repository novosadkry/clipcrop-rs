// The mouse, the keyboard and the ways to open a file, as `src/window_test.rs` checks
// them in the desktop app.
import { readFileSync } from 'node:fs';
import { expect, test, type Page } from '@playwright/test';
import { drop, open, settled, start } from './app.ts';
import { clip } from './clips.ts';

const FRAME = 1 / 30;
/** The seek bar. The playhead is dragged at the top, the selection's ends below. */
const [LEFT, RIGHT, PLAYHEAD, HANDLES] = [18, 982, 664, 684];
/** The picture of a 320x180 clip. */
const PICTURE = { x: 14, y: 128, width: 722, height: 406 };

/** Where a time is on the seek bar of a clip of 4 s. */
const at = (time: number) => LEFT + ((RIGHT - LEFT) * time) / 4;

test.beforeEach(async ({ page }) => {
  // Without a listener from the start, the first dialog would be the browser's.
  page.on('filechooser', () => {});
  await start(page);
});

async function drag(page: Page, from: [number, number], to: [number, number]): Promise<void> {
  await page.mouse.move(...from);
  await page.mouse.down();
  await page.mouse.move(...to, { steps: 5 });
  await page.mouse.up();
  await frames(page);
}

/** Lets the interface handle the input. */
const frames = (page: Page) =>
  page.evaluate(async () => {
    for (let i = 0; i < 4; i++) await new Promise(requestAnimationFrame);
  });

async function press(page: Page, key: string): Promise<void> {
  await page.keyboard.press(key);
  await frames(page);
}

/** The colour that the user sees at a point of the picture, given as fractions. */
async function seen(page: Page, x: number, y: number): Promise<number[]> {
  const area = {
    x: Math.round(PICTURE.x + x * PICTURE.width),
    y: Math.round(PICTURE.y + y * PICTURE.height),
    width: 1,
    height: 1,
  };
  const image = (await page.screenshot({ clip: area })) as Uint8Array & { toString(encoding: string): string };
  return page.evaluate(async (image) => {
    const bytes = Uint8Array.from(atob(image), (letter) => letter.charCodeAt(0));
    const bitmap = await createImageBitmap(new Blob([bytes], { type: 'image/png' }));
    const context = new OffscreenCanvas(1, 1).getContext('2d')!;
    context.drawImage(bitmap, 0, 0);
    return [...context.getImageData(0, 0, 1, 1).data.subarray(0, 3)];
  }, image.toString('base64'));
}

/** The name of a colour from the clip with four of them. */
async function nameAt(page: Page, x: number, y: number): Promise<string> {
  const [red, green, blue] = (await seen(page, x, y)).map((value) => value > 180);
  return { 'true,false,false': 'red', 'false,true,false': 'green', 'false,false,true': 'blue', 'true,true,false': 'yellow' }[
    [red, green, blue].join()
  ] ?? 'dark';
}

test('shortcuts work before the first click', async ({ page }) => {
  // Ctrl+O shows our file dialog and not the browser's own one.
  const [dialog] = await Promise.all([page.waitForEvent('filechooser'), page.keyboard.press('Control+o')]);
  await dialog.setFiles(clip('silent.mp4'));
  await expect(page).toHaveTitle('silent.mp4 - ClipCrop');
  await page.waitForFunction(() => spy.shown.length > 5);
  await press(page, 'Space');
  const { number, isPaused } = await settled(page);
  expect(isPaused).toBe(true);
  await press(page, 'ArrowRight');
  expect((await settled(page)).number).toBe(number + 1);
  await press(page, 'ArrowLeft');
  await press(page, 'ArrowLeft');
  expect((await settled(page)).number).toBe(number - 1);
  // The selection starts here.
  await press(page, 'i');
  await press(page, 'Space');
  await page.waitForFunction(() => spy.number() === 119);
  await page.evaluate(() => (spy.shown = []));
  await page.waitForFunction(() => spy.shown.some(({ number }) => number < 60));
  expect(Math.min(...(await page.evaluate(() => spy.shown.map(({ number }) => number))))).toBeGreaterThanOrEqual(number - 1);
});

test('shortcuts work after a click on the page and a change of the window', async ({ page }) => {
  await open(page, clip('silent.mp4'));
  await page.mouse.click(870, 500);
  await press(page, 'Space');
  expect((await settled(page)).isPaused).toBe(true);
  await page.evaluate(() => {
    dispatchEvent(new Event('blur'));
    dispatchEvent(new Event('focus'));
  });
  await press(page, 'Space');
  expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(false);
});

test('opens a file with the button, or nothing if the dialog is closed', async ({ page }) => {
  const click = async () => (await Promise.all([page.waitForEvent('filechooser'), page.mouse.click(38, 16)]))[0];
  await (await click()).setFiles(clip('silent.mp4'));
  await expect(page).toHaveTitle('silent.mp4 - ClipCrop');
  // The dialog can be shown again after it was closed without a choice.
  const dialog = await click();
  await dialog.element().dispatchEvent('cancel');
  await frames(page);
  await (await click()).setFiles(clip('two.mp4'));
  await expect(page).toHaveTitle('two.mp4 - ClipCrop');
});

test('opens a pasted file', async ({ page }) => {
  const paste = (name: string) =>
    page.evaluate(
      ([name, data]) => {
        const clipboardData = new DataTransfer();
        const bytes = Uint8Array.from(atob(data!), (letter) => letter.charCodeAt(0));
        clipboardData.items.add(new File([bytes], name!));
        const event = new ClipboardEvent('paste', { bubbles: true, cancelable: true });
        // Firefox ignores it among the options.
        Object.defineProperty(event, 'clipboardData', { value: clipboardData });
        (document.activeElement ?? document.body).dispatchEvent(event);
        return event.defaultPrevented;
      },
      [name, readFileSync(clip(name)).toString('base64')],
    );
  expect(await paste('silent.mp4')).toBe(true);
  await expect(page).toHaveTitle('silent.mp4 - ClipCrop');
  await page.waitForFunction(() => spy.shown.length > 5);
  // Again, which is another file as far as the app knows.
  await page.evaluate(() => (spy.isLoaded = false));
  await paste('silent.mp4');
  await page.waitForFunction(() => spy.isLoaded && spy.shown.length > 5);
});

test('explains pasted text', async ({ page }) => {
  const seen = async () => String(((await page.screenshot()) as Uint8Array & { toString(encoding: string): string }).toString('base64'));
  await frames(page);
  const before = await seen();
  await page.evaluate(() => {
    const clipboardData = new DataTransfer();
    clipboardData.setData('text/plain', 'Not a file');
    const event = new ClipboardEvent('paste', { bubbles: true, cancelable: true });
    Object.defineProperty(event, 'clipboardData', { value: clipboardData });
    (document.activeElement ?? document.body).dispatchEvent(event);
  });
  await frames(page);
  // The message stays.
  await page.waitForTimeout(500);
  expect(await seen()).not.toBe(before);
});

test('opens the first video of several files', async ({ page }) => {
  await drop(page, clip('silent.mp4'), clip('two.mp4'));
  await expect(page).toHaveTitle('silent.mp4 - ClipCrop');
  expect(await page.evaluate(() => spy.infos.length)).toBe(1);
});

test('opens only the newest of two files', async ({ page }) => {
  // Reading the first one takes until the second one is open, however fast the PC is.
  const first = await page.evaluateHandle(() => {
    const { probe } = clipcropEngine;
    const first = { isWaiting: false, goOn: () => {} };
    clipcropEngine.probe = async (path) => {
      clipcropEngine.probe = probe;
      await new Promise<void>((resolve) => {
        first.goOn = resolve;
        first.isWaiting = true;
      });
      return probe.call(clipcropEngine, path);
    };
    return first;
  });
  await drop(page, clip('slow.mp4'));
  // Two drops within one frame are the same as one drop of two files.
  await page.waitForFunction((first) => first.isWaiting, first);
  await drop(page, clip('two.mp4'));
  await expect(page).toHaveTitle('two.mp4 - ClipCrop');
  await first.evaluate((first) => first.goOn());
  await page.waitForFunction(() => spy.infos.length === 2);
  await page.waitForTimeout(300);
  await expect(page).toHaveTitle('two.mp4 - ClipCrop');
  await page.waitForFunction(() => spy.shown.length > 1);
  expect(await page.evaluate(() => spy.size)).toEqual([160, 96]);
});

test('drags the playhead and the ends of the selection', async ({ page }) => {
  await open(page, clip('silent.mp4'));
  const loops = () => page.evaluate(() => spy.loops.at(-1)!);
  await page.evaluate(() => {
    spy.loops = [];
    const { setLoop } = clipcropEngine;
    clipcropEngine.setLoop = (start, end) => {
      spy.loops.push([start, end]);
      setLoop.call(clipcropEngine, start, end);
    };
  });
  await press(page, 'Space');
  await drag(page, [at(0.4), PLAYHEAD], [at(2), PLAYHEAD]);
  expect(await settled(page)).toEqual({ number: 60, position: 2, isPaused: true });
  await press(page, 'i');
  expect((await loops())[0]).toBeCloseTo(2, 3);

  await drag(page, [at(4), HANDLES], [at(2.8), HANDLES]);
  const [, end] = await loops();
  expect(end).toBeGreaterThan(2.7);
  expect(end).toBeLessThan(2.9);
  const last = Math.round(end! / FRAME);
  expect(Math.abs(end! - last * FRAME)).toBeLessThan(1e-3);
  // The last selected picture is shown.
  expect((await settled(page)).number).toBe(last - 1);
  // Grabbing the handle beside its middle does not move it.
  await drag(page, [at(end!) + 8, HANDLES], [at(end!) + 8.5, HANDLES]);
  expect((await loops())[1]).toBeCloseTo(end!, 6);

  for (const [key, number] of [['ArrowRight', last], ['ArrowRight', last + 1], ['ArrowLeft', last], ['ArrowLeft', last - 1]] as const) {
    await press(page, key);
    expect((await settled(page)).number).toBe(number);
  }

  // Holding the key does not toggle again.
  await page.keyboard.down('Space');
  await page.keyboard.down('Space');
  await page.keyboard.up('Space');
  await frames(page);
  expect(await page.evaluate(() => clipcropEngine.isPaused())).toBe(false);
  await page.waitForFunction(() => spy.number() === 60);
  await page.evaluate(() => (spy.shown = []));
  await page.waitForTimeout(1200);
  const shown = await page.evaluate(() => spy.shown.map(({ number }) => number));
  expect(Math.min(...shown)).toBeGreaterThanOrEqual(60);
  expect(Math.max(...shown)).toBeLessThan(last);

  // Outside of the selection it stops.
  await drag(page, [at(2.4), PLAYHEAD], [at(0.8), PLAYHEAD]);
  expect(await settled(page)).toEqual({ number: 24, position: expect.closeTo(0.8, 2), isPaused: true });
  await page.mouse.click(at(3.2), PLAYHEAD);
  await frames(page);
  expect(await settled(page)).toEqual({ number: 96, position: expect.closeTo(3.2, 2), isPaused: true });
});

test('steps while an arrow key is held, and stops with it', async ({ page }) => {
  await open(page, clip('silent.mp4'));
  await press(page, 'Space');
  const { number } = await settled(page);
  await page.keyboard.down('ArrowRight');
  for (let i = 0; i < 15; i++) {
    await page.keyboard.down('ArrowRight');
    await page.waitForTimeout(30);
  }
  await page.keyboard.up('ArrowRight');
  const released = await page.evaluate(() => spy.number());
  await frames(page);
  const after = (await settled(page)).number;
  expect(released).toBeGreaterThan(number + 3);
  expect(after - released).toBeLessThanOrEqual(2);
});

test('crops with the mouse in both views', async ({ page }) => {
  await open(page, clip('quarters.mp4'));
  await press(page, 'Space');
  await settled(page);
  expect(await Promise.all([[0.2, 0.2], [0.8, 0.2], [0.2, 0.8], [0.8, 0.8]].map(([x, y]) => nameAt(page, x!, y!)))).toEqual([
    'red', 'green', 'blue', 'yellow',
  ]);
  // The crop's corner goes to the middle, so only yellow is left.
  const { x, y, width, height } = PICTURE;
  await drag(page, [x, y], [x + width / 2 + 8, y + height / 2 + 5]);
  expect(await nameAt(page, 0.2, 0.2)).toBe('dark');
  expect(await nameAt(page, 0.8, 0.8)).toBe('yellow');
  // The result fills the same place.
  await page.mouse.click(164, 16);
  await frames(page);
  expect(await nameAt(page, 0.2, 0.2)).toBe('yellow');
  // The wheel zooms out, away from the bottom right corner, and in again.
  await page.mouse.move(x + 0.95 * width, y + 0.95 * height);
  for (let i = 0; i < 10; i++) await page.mouse.wheel(0, 200);
  await page.waitForTimeout(500);
  expect(await nameAt(page, 0.2, 0.2)).toBe('red');
  await page.mouse.move(x + 0.2 * width, y + 0.2 * height);
  for (let i = 0; i < 10; i++) await page.mouse.wheel(0, -100);
  await page.waitForTimeout(500);
  expect(await nameAt(page, 0.8, 0.8)).toBe('red');
});

test('follows the size of the window', async ({ page }) => {
  await open(page, clip('quarters.mp4'));
  await press(page, 'Space');
  await page.setViewportSize({ width: 1400, height: 900 });
  await frames(page);
  expect(await nameAt(page, 0.2, 0.2)).toBe('red');
  const size = await page.evaluate(() => {
    const { width, height, clientWidth, clientHeight } = document.getElementById('clipcrop') as HTMLCanvasElement;
    return [width / clientWidth, height / clientHeight, clientWidth, clientHeight];
  });
  expect(size).toEqual([1, 1, 1400, 900]);
});
