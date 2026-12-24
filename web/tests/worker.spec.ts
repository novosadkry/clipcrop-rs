// What the media worker makes of files with gaps, damage and other trouble.
import { copyFileSync, rmSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { breakDecoder, decode, patchWorker, startEmpty } from './app.ts';
import { BURSTS, clip } from './clips.ts';

test.beforeEach(({ page }) => startEmpty(page));

/** Compares times one by one. */
function expectTimes(found: number[], wanted: number[], tolerance: number): void {
  const text = `${found.map((time) => time.toFixed(3))} instead of ${wanted.map((time) => time.toFixed(3))}`;
  expect(found.length, text).toBe(wanted.length);
  for (const [index, time] of found.entries()) expect(Math.abs(time - wanted[index]!), text).toBeLessThan(tolerance);
}

const pictures = (first: number, end: number, fps = 30) =>
  Array.from({ length: end - first }, (_, index) => (first + index) / fps);

for (const name of [
  'aac.mkv', 'aac.mp4', 'aac.ts', 'opus.mkv', 'opus.webm', 'mp3.mkv', 'mp3.mp4', 'mp3.ts', 'vorbis.mkv', 'flac.mkv',
]) {
  test(`keeps sound in its place after a gap in ${name}`, async ({ page }) => {
      const whole = await decode(page, clip(name), { sound: [0, 6] });
    // Some files begin with the silence that the encoder added. Firefox leaves 12 ms of
    // that in Vorbis.
    const at = (time: number) => time + whole.info.firstFrame;
    expectTimes(whole.bursts, BURSTS.map(at).filter((time) => time < 5.9), 0.0125);

    const heard = (time: number) => time < 0.9 || time > 3.1;
    const gap = await decode(page, clip(`gap-${name}`), { sound: [0, 6] });
    expectTimes(gap.bursts, whole.bursts.filter(heard), 0.012);
    // The same if reading begins after or inside the gap.
    for (const from of [3, 2.5, 4]) {
      const later = await decode(page, clip(`gap-${name}`), { sound: [from, 6 - from] });
      expectTimes(later.bursts.map((time) => time + from), whole.bursts.filter((time) => heard(time) && time > from), 0.012);
    }
  });
}

test('follows the times in the file when its clock was slow', async ({ page }) => {
  const { bursts } = await decode(page, clip('slow-card.mp4'), { sound: [0, 6] });
  expectTimes(bursts, BURSTS.map((time) => time * 1.01).filter((time) => time < 5.9), 0.015);
});

test('keeps joined clips together', async ({ page }) => {
  const { bursts, info } = await decode(page, clip('joined.mp4'), { sound: [0, 14.25] });
  // Each part has 1.2 s and one tone after 0.3 s.
  expectTimes(bursts, Array.from({ length: 12 }, (_, part) => info.firstFrame + 1.2 * part + 0.3), 0.03);
});

test('loses only the damaged packet of sound', async ({ page }) => {
  // The packet for 2.13 s.
  const { sound } = await decode(page, clip('damaged-aac.mp4'), { sound: [1.75, 1] });
  const quiet = sound[0]!.filter((_, index, all) => index % 48 === 0 && all.slice(index, index + 200).every((value) => Math.abs(value) < 0.01));
  expect(quiet.length).toBeGreaterThan(5);
  expect(quiet.length).toBeLessThan(60);
});

test('joins pages of sound without a click', async ({ page }) => {
  // The times in an MKV file are rounded to a thousandth of a second.
  for (const name of ['plain.mkv', 'plain.mp4', 'plain.ts', 'jumpy.mkv']) {
    // Also if the player went back, so that later pages were read first.
    for (const [from, before] of [[0.5, []], [1.5, []], [2.5, []], [2.5, [3, 2]], [1.5, [3, 2, 1]]] as const) {
      const [sound] = (await decode(page, clip(name), { sound: [from, 1], before: [...before] })).sound;
      // A tone of 440 Hz changes by at most 0.0072 of its height from one sample to the next.
      const height = Math.max(...sound!);
      const largest = Math.max(...sound!.map((value, index) => (index ? Math.abs(value - sound![index - 1]!) : 0)));
      expect(largest / height, `${name} from ${from} after ${before}`).toBeLessThan(0.065);
    }
  }
});

test('puts the middle channel of AAC on both sides', async ({ page }) => {
  const { sound } = await decode(page, clip('middle.mp4'), { sound: [0.5, 0.5] });
  /** How loud a tone is. */
  const strength = (channel: number[], hertz: number) => {
    const angle = (2 * Math.PI * hertz) / 48000;
    const sum = (wave: (x: number) => number) => channel.reduce((total, value, index) => total + value * wave(angle * index), 0);
    return (2 * Math.hypot(sum(Math.cos), sum(Math.sin))) / channel.length;
  };
  for (const channel of sound) {
    expect(strength(channel, 440)).toBeCloseTo(0.4 * Math.SQRT1_2, 1);
    expect(strength(channel, 1000)).toBeCloseTo(0.4 * Math.SQRT1_2, 1);
  }
});

test('believes the decoder and not the file about the kind of sound', async ({ page }) => {
  // HE-AAC in a transport stream names half of its rate, and one channel for two.
  await patchWorker(page, 'media', `{
    const Decoder = AudioDecoder;
    globalThis.AudioDecoder = class extends Decoder {
      constructor({ output, error }) {
        super({ error, output(piece) {
          const { numberOfFrames: count, sampleRate, timestamp } = piece;
          const half = new Float32Array(count);
          piece.copyTo(half, { planeIndex: 0, format: 'f32-planar' });
          piece.close();
          const data = new Float32Array(4 * count);
          for (let i = 0; i < 2 * count; i++) data[i] = data[2 * count + i] = half[i >> 1];
          output(new AudioData({ format: 'f32-planar', sampleRate: 2 * sampleRate, numberOfFrames: 2 * count, numberOfChannels: 2, timestamp, data }));
        } });
      }
    };
  }\n`);
  const { info, bursts } = await decode(page, clip('aac.ts'), { sound: [0, 6] });
  expect(info.sound).toEqual({ rate: 96000, channels: 2 });
  expectTimes(bursts, BURSTS.map((time) => time + info.firstFrame).filter((time) => time < 5.9), 0.012);
});

test('names the first sound of a transport stream if it cannot be played', async ({ page }) => {
  for (const [name, silent] of [
    ['latm.ts', 'AAC-LATM'], ['opus.ts', 'Opus'], ['truehd.m2ts', 'TrueHD'], ['ac3.ts', 'AC-3'], ['mp3.ts', null], ['plain.ts', null],
  ] as const) {
    const { info } = await decode(page, clip(name), {});
    expect(info.silent, name).toBe(silent);
    expect(info.sound === null, name).toBe(silent !== null);
  }
});

test('uses the software decoder when the graphics card fails', async ({ page }) => {
  await breakDecoder(page, 0);
  const { refused, pictures: found, failed } = await decode(page, clip('interlaced.ts'), { pictures: { at: 0, limit: Infinity } });
  expect([refused, failed]).toEqual([null, null]);
  expectTimes(found, pictures(0, 90), 0.002);
});

test('changes to the software decoder in the middle', async ({ page }) => {
  await breakDecoder(page, 40);
  const { pictures: found, failed } = await decode(page, clip('plain.mp4'), { pictures: { at: 0, limit: Infinity } });
  expect(failed).toBeNull();
  // None is missing and none comes twice.
  expectTimes(found, pictures(0, 120), 0.002);
});

test('gets a decoder back that the browser took away', async ({ page }) => {
  await breakDecoder(page, 40, 'QuotaExceededError');
  const { pictures: found, failed } = await decode(page, clip('seconds.mp4'), { pictures: { at: 0, limit: Infinity } });
  expect(failed).toBeNull();
  expectTimes(found, pictures(0, 120), 0.002);
});

test('says so when the graphics card cannot decode a clip', async ({ page }) => {
  // As with HEVC, which has no software decoder.
  await page.route('**/media.worker*.js', async (route) => {
    const response = await route.fetch();
    const broken = `globalThis.VideoDecoder = class extends VideoDecoder {
      configure() { throw new DOMException('Unsupported configuration. Check isConfigSupported().', 'NotSupportedError'); }
    };\n`;
    await route.fulfill({ response, body: broken + (await response.text()) });
  });
  const { refused } = await decode(page, clip('plain.mp4'), {});
  expect(refused).toMatch(/cannot play this video on this device/);
});

test('goes on after damage, and steps back over it', async ({ page }) => {
  for (const [name, damaged] of [['damaged.mp4', 70], ['damaged-key.webm', 60]] as const) {
    const all = await decode(page, clip(name), { pictures: { at: 0, limit: Infinity } });
    expect([all.refused, all.failed], name).toEqual([null, null]);
    // It goes on at the next keyframe, which is one second later at most.
    const missing = pictures(0, 120).filter((time) => !all.pictures.some((found) => Math.abs(found - time) < 0.002));
    expect(missing.length, name).toBeGreaterThan(0);
    expect(missing.length, name).toBeLessThanOrEqual(30);
    expect(all.pictures.at(-1)).toBeCloseTo(119 / 30, 2);
    const before = Math.max(...all.pictures.filter((time) => time < missing[0]!));
    expect(before).toBeGreaterThan((damaged - 8) / 30);
    // A step back from the first picture after the damage.
    const back = await decode(page, clip(name), { pictures: { before: missing.at(-1)! + 1 / 30 } });
    expect(back.pictures[0], name).toBeCloseTo(before, 2);
    expect(back.pictures[1], name).toBeCloseTo(missing.at(-1)! + 1 / 30, 2);
  }
});

test('opens a clip with damage at the start', async ({ page }) => {
  const { info, refused } = await decode(page, clip('damaged-first.mp4'), {});
  expect(refused).toBeNull();
  expect(info.secondFrame - info.firstFrame).toBeCloseTo(1 / 30, 3);
});

test('finds the crop behind the video', async ({ page }) => {
  const { info } = await decode(page, clip('cropped-late.mkv'), {});
  expect(info.crop).toEqual({ x: 16, y: 0, w: 256, h: 140 });
});

test('says so when a file cannot be read', async ({ page }) => {
  const path = clip('gone.mp4');
  copyFileSync(clip('plain.mp4'), path);
  const { refused } = await decode(page, path, {}, () => rmSync(path));
  // A folder looks the same to the page.
  expect(refused).toBe('it cannot be read. It may be a folder, or have been moved or changed.');
});
