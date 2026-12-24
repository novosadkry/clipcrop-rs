// Which files open, and whether the picture is the one that players show.
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';
import { expect, test, type Page } from '@playwright/test';
import { drop, open, settled, start } from './app.ts';
import { clip } from './clips.ts';

test.beforeEach(({ page }) => start(page));

type Colour = [number, number, number];
const RED: Colour = [255, 0, 0];
const GREEN: Colour = [0, 255, 0];
const BLUE: Colour = [0, 0, 255];
const YELLOW: Colour = [255, 255, 0];

const colour = (page: Page, x: number, y: number) =>
  page.evaluate(([x, y]) => spy.colour(x!, y!), [x, y]);

/** Compares two colours by their largest difference. */
function expectColour(found: Colour, wanted: Colour, tolerance = 12): void {
  const difference = Math.max(...found.map((value, index) => Math.abs(value - wanted[index]!)));
  expect(difference, `${found} instead of ${wanted}`).toBeLessThanOrEqual(tolerance);
}

/** Opens a clip and stops at its first picture. */
async function openPaused(page: Page, name: string) {
  const info = await open(page, clip(name));
  await page.evaluate(() => {
    clipcropEngine.setPaused(true);
    clipcropEngine.seek(0, true);
  });
  await settled(page);
  return info;
}

/** The colour of each quarter as players show it, according to FFmpeg. */
function quarters(name: string, width: number, height: number): Colour[] {
  const pixels: Uint8Array = execFileSync('ffmpeg', [
    '-v', 'error', '-i', clip(name), '-frames:v', '1', '-vf', `scale=${width}:${height}`, '-pix_fmt', 'rgb24', '-f', 'rawvideo', '-',
  ], { maxBuffer: 1e8 });
  return [[1, 1], [3, 1], [1, 3], [3, 3]].map(([x, y]) => {
    const at = 3 * (Math.floor((y! * height) / 4) * width + Math.floor((x! * width) / 4));
    return [pixels[at]!, pixels[at + 1]!, pixels[at + 2]!];
  });
}

for (const [name, width, height, isRotated] of [
  ['quarters.mp4', 320, 180, false],
  ['rotated90.mp4', 180, 320, true],
  ['rotated180.mp4', 320, 180, true],
  ['rotated270.mkv', 180, 320, true],
  ['mirrored.mp4', 320, 180, true],
  ['flipped.mp4', 320, 180, true],
  ['mirrored-rotated.mp4', 180, 320, true],
  ['wide-pixels.mp4', 854, 480, false],
  ['wide-pixels.ts', 854, 480, false],
  ['tall-pixels.mkv', 720, 540, false],
] as const) {
  test(`shows ${name} as FFmpeg does`, async ({ page }) => {
    const info = await openPaused(page, name);
    expect([info.width, info.height, info.rotated]).toEqual([width, height, isRotated]);
    expect(info.squarePixels).toBe(!name.includes('pixels'));
    const wanted = quarters(name, width, height);
    for (const [index, [x, y]] of [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]].entries()) {
      expectColour(await colour(page, x!, y!), wanted[index]!);
    }
    // The whole picture is there.
    if (info.rotated || !info.squarePixels) {
      expect(await page.evaluate(() => spy.size)).toEqual([width, height]);
    }
  });
}

for (const [name, top] of [['cropped.mp4', 10], ['cropped.mkv', 0]] as const) {
  test(`applies the crop in ${name}`, async ({ page }) => {
    const info = await openPaused(page, name);
    expect(info.crop).toEqual({ x: 16, y: top, w: 256, h: 140 });
    expect([info.width, info.height, info.storedWidth, info.storedHeight]).toEqual([256, 140, 320, 180]);
    expect(await page.evaluate(() => spy.size)).toEqual([256, 140]);
    // The quarters meet in the middle of the stored picture.
    const [x, y] = [(160 - 16) / 256, (90 - top) / 140];
    for (const [right, down, wanted] of [[-1, -1, RED], [1, -1, GREEN], [-1, 1, BLUE], [1, 1, YELLOW]] as const) {
      // The colours run into each other where they meet.
      expectColour(await colour(page, x + right * 0.03, y + down * 0.05), wanted, 40);
    }
  });
}

test('shows black behind a transparent picture', async ({ page }) => {
  const info = await openPaused(page, 'transparent.webm');
  expect(info.alpha).toBe(true);
  expectColour(await colour(page, 0.25, 0.5), [0, 0, 0]);
  expectColour(await colour(page, 0.75, 0.5), [255, 255, 255]);
});

test('takes the colours of a small untagged clip from BT.601', async ({ page }) => {
  const info = await openPaused(page, 'untagged.mp4');
  expect(info.hasMatrix).toBe(false);
  expectColour(await colour(page, 0.75, 0.25), GREEN, 4);
  expectColour(await colour(page, 0.25, 0.25), RED, 4);
});

test('uses the first tracks, whatever the default flags say', async ({ page }) => {
  const info = await openPaused(page, 'two-tracks.mkv');
  expect([info.width, info.height]).toEqual([160, 96]);
  await openPaused(page, 'plain.mp4');
  expect((await openPaused(page, 'two-tracks.mkv')).width).toBe(160);
});

test('ignores cover art', async ({ page }) => {
  expect((await openPaused(page, 'cover.mp4')).width).toBe(320);
});

test('knows an HDR clip', async ({ page, browserName }) => {
  expect((await openPaused(page, 'hdr.mp4')).hdr).toBe(true);
  expect(await page.evaluate(() => spy.errors.length)).toBe(browserName === 'firefox' ? 1 : 0);
  expect((await openPaused(page, 'plain.mp4')).hdr).toBe(false);
});

test('shows an HDR clip in the same colours whether it is turned or not', async ({ page }) => {
  await openPaused(page, 'hdr.mp4');
  // Inside the red, yellow, blue and cyan bars.
  const places = [[0.08, 0.92], [0.42, 0.92], [0.58, 0.92], [0.93, 0.92]] as const;
  const plain = await Promise.all(places.map(([x, y]) => colour(page, x, y)));
  await openPaused(page, 'hdr-turned.mp4');
  for (const [index, [x, y]] of places.entries()) expectColour(await colour(page, 1 - x, 1 - y), plain[index]!, 20);
});

test('finds out the times that the interface needs', async ({ page }) => {
  for (const [name, fps, duration, last, previous] of [
    ['plain.mp4', 30, 4, 119 / 30, 118 / 30],
    ['live.webm', 30, 1, 29 / 30, 28 / 30],
    ['two.mp4', 2, 8, 7.5, 7],
    ['ntsc.mp4', 30000 / 1001, 4, (119 * 1001) / 30000, (118 * 1001) / 30000],
    ['long-sound.mp4', 25, 4.5, 3.96, 3.92],
    ['one.mp4', 25, 0.04, 0, null],
    ['starts-at-20.mkv', 30, 4, 119 / 30, 118 / 30],
  ] as const) {
    const info = await open(page, clip(name));
    const near = (found: number | null, wanted: number | null, tolerance: number) => {
      if (wanted === null || found === null) return expect(found, name).toBe(wanted);
      expect(Math.abs(found - wanted), `${name}: ${JSON.stringify(info)}`).toBeLessThan(tolerance);
    };
    near(info.fps, fps, 0.05);
    near(info.duration, duration, 0.05);
    near(info.lastFrame - info.firstFrame, last, 0.002);
    near(info.nextToLastFrame && info.nextToLastFrame - info.firstFrame, previous, 0.002);
    near(info.secondFrame - info.firstFrame, 1 / fps, 0.002);
  }
  const uneven = await open(page, clip('uneven-silent.mp4'));
  expect([uneven.firstFrame, uneven.secondFrame, uneven.lastFrame, uneven.nextToLastFrame]).toEqual([0, 1, 7, 6]);
});

test('says why it cannot open a file, and keeps the open clip', async ({ page }) => {
  await open(page, clip('plain.mp4'));
  const texts = clip('text.mp4');
  writeFileSync(texts, 'This is not a video.');
  writeFileSync(clip('empty.mp4'), '');
  const whole: Uint8Array = execFileSync('cat', [clip('plain.mp4')]);
  writeFileSync(clip('half-written.mp4'), whole.subarray(0, 50_000));
  for (const [name, reason] of [
    ['clip.avi', /AVI files.*app for Windows/],
    ['clip.flv', /FLV files.*app for Windows/],
    ['clip.mpg', /MPG files.*app for Windows/],
    ['clip.gif', /GIF files.*app for Windows/],
    ['clip.wmv', /WMV files.*app for Windows/],
    ['mpeg2.mkv', /MPEG-2 video.*app for Windows/],
    ['prores.mov', /ProRes video.*app for Windows/],
    ['sound.m4a', /no video/],
    ['rotated45.mp4', /not a quarter turn/],
    ['text.mp4', /not a video/],
    ['empty.mp4', /not a video/],
    ['half-written.mp4', /incomplete/],
  ] as const) {
    await page.evaluate(() => (spy.errors = []));
    await drop(page, clip(name));
    await page.waitForFunction(() => spy.errors.length > 0);
    expect(await page.evaluate(() => spy.errors[0]), name).toMatch(reason);
  }
  await drop(page, clip('tiny.mp4'));
  await page.waitForFunction(() => spy.infos.at(-1)?.height === 8);
  await page.waitForTimeout(200);
  expect(await page.title()).toBe('plain.mp4 - ClipCrop');
  const { position } = await settled(page);
  await page.waitForTimeout(200);
  expect(await page.evaluate(() => clipcropEngine.position())).not.toBe(position);
});

test('opens a clip without its sound if the browser cannot decode it', async ({ page }) => {
  await drop(page, clip('ac3.mp4'));
  await page.waitForFunction(() => spy.errors.length > 0 && spy.shown.length > 10);
  expect(await page.evaluate(() => spy.errors)).toEqual([expect.stringMatching(/AC-3 sound/)]);
  expect(await page.evaluate(() => spy.infos[0]!.sound)).toBeNull();
});
