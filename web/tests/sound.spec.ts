// What is heard, and whether it fits the pictures.
import { expect, test, type Page } from '@playwright/test';
import { SMALL, open, settled, start } from './app.ts';
import { clip } from './clips.ts';

test.use({ viewport: SMALL });

const RATE = 48000;

test.beforeEach(({ page }) => start(page));

/** Plays from there and returns the sound that was prepared until then, in a row. */
async function record(page: Page, from: number, milliseconds: number): Promise<number[][]> {
  await page.evaluate((from) => {
    clipcropEngine.setPaused(true);
    clipcropEngine.seek(from, true);
  }, from);
  await settled(page);
  await page.evaluate(() => {
    spy.pieces = [];
    clipcropEngine.setPaused(false);
  });
  // Firefox needs more than half a second to start the sound.
  await page.waitForFunction(() => spy.pieces.length > 0);
  await page.waitForTimeout(milliseconds);
  const { gaps, channels } = await page.evaluate(() => {
    clipcropEngine.setPaused(true);
    const { pieces } = spy;
    const gaps = pieces.slice(1).map((piece, index) => {
      const last = pieces[index]!;
      return piece.start - last.start - last.channels[0]!.length;
    });
    const channels = pieces[0]!.channels.map((_, i) => pieces.flatMap((piece) => [...piece.channels[i]!]));
    return { gaps, channels };
  });
  // A piece that starts a thousandth of a sample late would already click.
  for (const gap of gaps) expect(Math.abs(gap)).toBeLessThan(1e-3);
  return channels;
}

/** The pitch of a part of the sound, to about 5 Hz. 0 for silence. */
function pitch(sound: number[], from: number, seconds: number): number {
  const part = sound.slice(Math.round(from * RATE), Math.round((from + seconds) * RATE));
  if (Math.max(...part.map(Math.abs)) < 0.01) return 0;
  const crossings = part.filter((value, index) => index > 0 && value >= 0 && part[index - 1]! < 0);
  return crossings.length / seconds;
}

const expectPitch = (found: number, wanted: number) => expect(Math.abs(found - wanted), `${found} Hz`).toBeLessThan(15);

test('plays every sample of the loop at its time', async ({ page, browserName }) => {
  await open(page, clip('ramp.mov'));
  // The value of each sample is a tenth of its time in the clip.
  for (const [start, end, from] of [[1, 1.5, 1.2], [1, 1.2001, 1], [0, 4, 3.7], [2, 3, 0.5]] as const) {
    await page.evaluate(([start, end]) => clipcropEngine.setLoop(start!, end!), [start, end]);
    const [sound] = await record(page, from, 1500);
    expect(sound!.length).toBeGreaterThan(RATE);
    // If the sound is not ready in time, it joins the pictures, which are further by then.
    const first = browserName === 'firefox' ? sound![0]! * 10 : from;
    expect(first).toBeGreaterThan(Math.min(from, start) - 1 / RATE);
    let largest = 0;
    for (const [index, value] of sound!.entries()) {
      let time = first + index / RATE;
      if (time >= end) time = start + ((time - end) % (end - start));
      const difference = Math.abs(value * 10 - time);
      // At the seam, a sample can belong to either side.
      const isSeam = Math.abs(difference - (end - start)) < 2 / RATE;
      if (!isSeam) largest = Math.max(largest, difference);
    }
    expect(largest, `${start} to ${end}`).toBeLessThan(1.1 / RATE);
  }
});

test('shows pictures when their sound is heard', async ({ page }) => {
  await open(page, clip('ramp.mov'));
  const differences = await page.evaluate(async () => {
    // Let the sound device start.
    await new Promise((resolve) => setTimeout(resolve, 1500));
    const differences: number[] = [];
    let seen = spy.shown.length;
    const end = performance.now() + 3500;
    while (performance.now() < end) {
      await new Promise(requestAnimationFrame);
      const heard = spy.heard();
      if (spy.shown.length === seen) continue;
      seen = spy.shown.length;
      const piece = spy.pieces.find(({ start, channels }) => heard >= start && heard < start + channels[0]!.length);
      if (!piece) continue;
      const time = piece.channels[0]![Math.floor(heard - piece.start)]! * 10;
      const difference = spy.shown.at(-1)!.number / 30 - time;
      // Not where the clip starts again.
      if (Math.abs(difference) < 2) differences.push(difference);
    }
    return differences.sort((a, b) => a - b);
  });
  expect(differences.length).toBeGreaterThan(40);
  const middle = differences[differences.length >> 1]!;
  // Pictures may be shown half a refresh early, and are measured after that.
  expect(middle).toBeGreaterThan(-0.045);
  expect(middle).toBeLessThan(0.02);
});

test('keeps the sound in place after a gap in the file', async ({ page }) => {
  const info = await open(page, clip('gap.mkv'));
  const [sound] = await record(page, 0, 4000);
  const at = (time: number) => pitch(sound!, time + info.firstFrame, 0.2);
  expectPitch(at(0.5), 440);
  expect(at(1.5)).toBe(0);
  expect(at(2.6)).toBe(0);
  expectPitch(at(3.2), 880);
  // The gap ends at 3 s. One packet more is missing.
  const start = sound!.findIndex((value, index) => index > 2 * RATE && Math.abs(value) > 0.05) / RATE;
  expect(start).toBeGreaterThan(2.98);
  expect(start).toBeLessThan(3.08);
  // Also when playback starts after it.
  const [later] = await record(page, 3.1, 600);
  expectPitch(pitch(later!, 0.1, 0.2), 880);
  const [inside] = await record(page, 2.9, 600);
  expect(pitch(inside!, 0, 0.05)).toBe(0);
  expectPitch(pitch(inside!, 0.25, 0.2), 880);
});

test('mixes the middle channel into both sides', async ({ page }) => {
  await open(page, clip('surround.mkv'));
  const channels = await record(page, 0, 500);
  expect(channels.length).toBe(2);
  for (const channel of channels) expectPitch(pitch(channel, 0.1, 0.2), 440);
});

test('plays the first sound track', async ({ page }) => {
  await open(page, clip('two-tracks.mkv'));
  // Its sound has another rate.
  const [sound] = await record(page, 0.5, 500);
  expectPitch(pitch(sound!, 0.1, 0.2) * (44100 / RATE), 440);
});

test('is silent after a pause and starts again at the same place', async ({ page }) => {
  await open(page, clip('ramp.mov'));
  await record(page, 1, 700);
  const { paused, number } = await page.evaluate(() => ({ paused: spy.pieces.length, number: spy.number() }));
  await page.waitForTimeout(300);
  expect(await page.evaluate(() => spy.pieces.length)).toBe(paused);
  await page.evaluate(() => {
    spy.pieces = [];
    clipcropEngine.setPaused(false);
  });
  await page.waitForFunction(() => spy.pieces.length > 0);
  const time = 10 * (await page.evaluate(() => spy.pieces[0]!.channels[0]![0]!));
  // The sound goes on inside the picture that is shown. A busy machine shows it late.
  expect(time - number / 30).toBeGreaterThan(-0.02);
  expect(time - number / 30).toBeLessThan(0.1);
});
