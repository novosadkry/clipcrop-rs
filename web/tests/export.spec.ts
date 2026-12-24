// Exports and compares the files with what FFmpeg makes from the same clip.
import { execFileSync, spawnSync } from 'node:child_process';
import { copyFileSync, readFileSync, rmSync } from 'node:fs';
import { expect, test, type Download, type Page } from '@playwright/test';
import { SMALL, drop, patchWorker, start } from './app.ts';
import { BURSTS, clip } from './clips.ts';
import { bursts, colour, convert, describe, gifDelays, load, numbers, output, save, similarity, stored } from './exports.ts';

test.use({ viewport: SMALL });

const range = (from: number, to: number) => Array.from({ length: to - from }, (_, index) => from + index);

/** The numbers of the pictures that FFmpeg exports, with filters as on the desktop. */
async function reference(name: string, filters: string): Promise<number[]> {
  const path = output(`reference-${name}`);
  execFileSync('ffmpeg', [
    '-y', '-v', 'error', '-i', clip(name), '-vf', filters, '-an', '-fps_mode', 'passthrough', '-c:v', 'libx264', '-crf', '14', path,
  ]);
  return numbers(path);
}

/** Whether the browser can encode this. */
const offers = (page: Page, codec: string) =>
  page.evaluate(async (codec) => (await clipcropEngine.tryEncoders()).includes(`"${codec}"`), codec);

test.describe('pictures', () => {
  test('exports exactly the selected ones', async ({ page }) => {
    await load(page, clip('plain.mp4'));
    const path = await save(page, { start: 1, end: 2 }, 'part.mp4');
    expect(await numbers(path)).toEqual(range(30, 60));
    const { video, times, end, duration } = await describe(path);
    times.forEach((time, index) => expect(time).toBeCloseTo(index / 30, 5));
    expect(end).toBeCloseTo(1, 5);
    expect(duration).toBeCloseTo(1, 3);
    expect(video).toMatchObject({
      codec_name: 'h264', pix_fmt: 'yuv420p', color_space: 'bt709', color_primaries: 'bt709', color_transfer: 'bt709', color_range: 'tv',
    });
    // The index is at the front, so that the file plays before it is complete.
    const bytes = readFileSync(path);
    expect(bytes.indexOf('moov')).toBeLessThan(bytes.indexOf('mdat'));
    expect(await similarity(path, clip('plain.mp4'), 'select=between(n\\,30\\,59)')).toBeGreaterThan(0.98);
  });

  for (const name of ['plain.mkv', 'plain.ts', 'starts-at-20.mkv']) {
    test(`exports exactly the selected ones of ${name}`, async ({ page }) => {
      await load(page, clip(name));
      const { firstFrame } = await page.evaluate(() => spy.infos[0]!);
      const path = await save(page, { start: firstFrame + 47 / 30, end: firstFrame + 100 / 30 }, 'part.mp4');
      expect(await numbers(path)).toEqual(range(47, 100));
      const { times } = await describe(path);
      times.forEach((time, index) => expect(time).toBeCloseTo(index / 30, 5));
    });
  }

  test('keeps 29.97 frames per second exact', async ({ page }) => {
    await load(page, clip('ntsc.mp4'));
    const path = await save(page, {}, 'ntsc.mp4');
    expect(await numbers(path)).toEqual(range(0, 120));
    const { video, times } = await describe(path);
    expect(video.avg_frame_rate).toBe('30000/1001');
    times.forEach((time, index) => expect(time).toBeCloseTo((index * 1001) / 30000, 5));
  });

  test('keeps an uneven frame rate', async ({ page }) => {
    await load(page, clip('uneven.mp4'));
    const source = await describe(clip('uneven.mp4'));
    const path = await save(page, { start: 0, end: 5 }, 'uneven.mp4');
    const { times, end } = await describe(path);
    const wanted = source.times.filter((time) => time < 5 - 0.001);
    expect(times.length).toBe(wanted.length);
    times.forEach((time, index) => expect(Math.abs(time - wanted[index]!)).toBeLessThan(0.002));
    expect(end).toBeCloseTo(5, 3);
  });

  for (const fps of [12, 24, 60]) {
    test(`changes the frame rate to ${fps} as FFmpeg does`, async ({ page }) => {
      await load(page, clip('plain.mp4'));
      const path = await save(page, { start: 0.5, end: 2.5, fps }, 'rate.mp4');
      expect(await numbers(path)).toEqual(await reference('plain.mp4', `trim=0.495:2.495,setpts=PTS-0.495/TB,fps=${fps}`));
      const { times } = await describe(path);
      times.forEach((time, index) => expect(time).toBeCloseTo(index / fps, 5));
    });
  }

  test('exports a single one', async ({ page }) => {
    await load(page, clip('plain.mp4'));
    const path = await save(page, { start: 1, end: 1 + 1 / 30 }, 'one.mp4');
    expect(await numbers(path)).toEqual([30]);
    expect((await describe(path)).end).toBeCloseTo(1 / 30, 3);
  });

  test('ends with the last one if the sound is longer', async ({ page }) => {
    await load(page, clip('long-sound.mp4'));
    const path = await save(page, { start: 3 }, 'long.mp4');
    expect(await numbers(path)).toEqual(range(75, 100));
    const { audio } = await describe(path);
    expect(Number(audio!.duration)).toBeCloseTo(1.5, 1);
  });

  test('leaves out damaged ones and says so', async ({ page }) => {
    await load(page, clip('damaged.mp4'));
    const saved = await convert(page, {});
    expect(saved!.warning).toContain('damaged');
  });

  for (const codec of ['avc', 'av1'] as const) {
    test(`crops and scales like FFmpeg in ${codec}`, async ({ page }) => {
      await load(page, clip('slow.mp4'));
      for (const [crop, width, height] of [
        [{ x: 0, y: 0, w: 640, h: 360 }, 640, 360],
        [{ x: 102, y: 118, w: 320, h: 180 }, 640, 360],
        [{ x: 34, y: 126, w: 502, h: 202 }, 502, 202],
        [{ x: 200, y: 100, w: 202, h: 260 }, 146, 188],
      ] as const) {
        const path = await save(page, { codec, crop, width, height, start: 1, end: 1.25 }, `${width}.mp4`);
        const { w, h, x, y } = crop;
        const filters = `select=between(n\\,60\\,74),crop=${w}:${h}:${x}:${y},scale=${width}:${height}:flags=bicubic`;
        expect(await similarity(path, clip('slow.mp4'), filters), `${w}x${h} to ${width}x${height}`).toBeGreaterThan(0.95);
        const { video } = await describe(path);
        expect([video.width, video.height]).toEqual([width, height]);
      }
    });
  }
});

test.describe('formats', () => {
  for (const [container, codec, name] of [
    ['mp4', 'av1', 'av1'],
    ['mkv', 'avc', 'h264'],
    ['mkv', 'hevc', 'hevc'],
    ['mkv', 'av1', 'av1'],
    ['mkv', 'vp9', 'vp9'],
    ['webm', 'av1', 'av1'],
    ['webm', 'vp9', 'vp9'],
  ] as const) {
    test(`${container} with ${codec} has the right pictures, sound and marks`, async ({ page }) => {
      await load(page, clip('plain.mp4'));
      test.skip(!(await offers(page, codec)), 'This browser cannot encode it.');
      const path = await save(page, { container, codec, start: 1, end: 3 }, `plain.${container}`);
      expect(await numbers(path)).toEqual(range(30, 90));
      const { video, audio, times, end, duration } = await describe(path);
      expect(video).toMatchObject({
        codec_name: name, width: 320, height: 180, pix_fmt: 'yuv420p', avg_frame_rate: '30/1',
        color_space: 'bt709', color_primaries: 'bt709', color_transfer: 'bt709', color_range: 'tv',
      });
      expect(audio!.codec_name).toBe(container === 'webm' ? 'opus' : 'aac');
      // Matroska rounds to 1 ms.
      times.forEach((time, index) => expect(Math.abs(time - index / 30)).toBeLessThan(0.00051));
      expect(Math.abs(end - 2)).toBeLessThan(0.002);
      expect(Math.abs(duration - 2)).toBeLessThan(0.03);
      expect(await similarity(path, clip('plain.mp4'), 'select=between(n\\,30\\,89)')).toBeGreaterThan(0.95);
    });
  }

  for (const container of ['mkv', 'webm'] as const) {
    test(`the sound stays with the pictures in ${container}`, async ({ page }) => {
      await load(page, clip('aac.mp4'));
      const path = await save(page, { container, codec: 'vp9', start: 1, end: 4.5 }, `sound.${container}`);
      const wanted = BURSTS.map((time) => time - 1).filter((time) => time > 0 && time < 3.5);
      const found = await bursts(path);
      expect(found.length).toBe(wanted.length);
      found.forEach((time, index) => expect(Math.abs(time - wanted[index]!)).toBeLessThan(0.003));
    });
  }

  for (const [name, codec, wanted] of [
    ['slow.mp4', 'avc', 1e6],
    ['slow.mp4', 'av1', 1e6],
    // Its pictures lie in steps of 1/60 s, but most are left out.
    ['sparse.mp4', 'avc', 2e6],
    ['pauses.mp4', 'avc', 1e6],
    // Its encoder looks at the length of each picture.
    ['pauses.mp4', 'av1', 1e6],
    // Chromium's own encoder takes 60 fps at most.
    ['fast.mp4', 'avc', 6e6],
  ] as const) {
    test(`meets a bitrate with ${name} in ${codec}`, async ({ page, browserName }) => {
      // Its encoder for AV1 is slow.
      test.slow(browserName === 'firefox');
      await load(page, clip(name));
      const { duration } = await page.evaluate(() => spy.infos.at(-1)!);
      const convertWith = async (bitrate: number) => {
        const { bytes, power } = (await convert(page, { codec, bitrate, sound: false }))!;
        return { share: (bytes * 8) / duration / wanted, power };
      };
      let { share, power } = await convertWith(wanted);
      // With a target size, the app makes a file again that gets too large. In Firefox, AV1
      // often needs that.
      if (browserName === 'firefox' && share > 1.2) ({ share } = await convertWith(wanted / share ** power));
      expect(share).toBeGreaterThan(0.7);
      expect(share).toBeLessThan(1.25);
    });
  }
});

test('says so if a part of the app cannot be loaded', async ({ page }) => {
  let isGone = false;
  // From the start, because Firefox keeps what no test watches.
  await page.route('**/export.worker*.js', (route) => (isGone ? route.abort() : route.continue()));
  await load(page, clip('plain.mp4'));
  await page.evaluate(() => clipcropEngine.tryEncoders());
  isGone = true;
  await expect(convert(page, {})).rejects.toThrow('could not be loaded');
  expect(await stored(page)).toEqual([]);
});

test.describe('GIF', () => {
  const GIF = { container: 'gif', codec: 'gif', sound: false } as const;

  test('looks like the clip', async ({ page }) => {
    await load(page, clip('slow.mp4'));
    for (const [crop, width, height] of [
      [{ x: 0, y: 0, w: 640, h: 360 }, 480, 270],
      [{ x: 34, y: 126, w: 160, h: 160 }, 160, 160],
    ] as const) {
      const path = await save(page, { ...GIF, crop, width, height, start: 1, end: 2, fps: 15 }, `${width}.gif`);
      const { video, times } = await describe(path);
      expect(video).toMatchObject({ codec_name: 'gif', width, height });
      expect(times.length).toBe(15);
      const { w, h, x, y } = crop;
      const filters = `trim=0.995:1.995,setpts=PTS-0.995/TB,fps=15,crop=${w}:${h}:${x}:${y},scale=${width}:${height}:flags=lanczos`;
      // The desktop app reaches 0.85 in its own test.
      expect(await similarity(path, clip('slow.mp4'), filters)).toBeGreaterThan(0.95);
      expect(gifDelays(path)).toEqual([7, 6, 7, 7, 6, 7, 7, 6, 7, 7, 6, 7, 7, 6, 7]);
      // It repeats for ever.
      expect(readFileSync(path).indexOf('NETSCAPE2.0\x03\x01\x00\x00', 0, 'latin1')).toBeGreaterThan(0);
    }
  });

  test('has no picture that is too short for players', async ({ page }) => {
    await load(page, clip('too-fast.mp4'));
    const uneven = gifDelays(await save(page, GIF, 'uneven.gif'));
    expect(uneven.length).toBeGreaterThan(30);
    expect(Math.min(...uneven)).toBeGreaterThanOrEqual(2);
    // The last one begins just before the end.
    await drop(page, clip('slow.mp4'));
    await page.waitForFunction(() => spy.infos.length === 2 && spy.path !== '');
    await expect(page).toHaveTitle('slow.mp4 - ClipCrop');
    const even = gifDelays(await save(page, { ...GIF, start: 0.5, end: 1.35, fps: 50 }, 'even.gif'));
    expect(even.length).toBeGreaterThan(30);
    expect(Math.min(...even)).toBeGreaterThanOrEqual(2);
  });

  test('has one picture if one is selected', async ({ page }) => {
    await load(page, clip('plain.mp4'));
    const path = await save(page, { ...GIF, start: 1, end: 1 + 1 / 30, fps: 15 }, 'one.gif');
    expect(await numbers(path)).toEqual([30]);
  });

  test('shows the last picture before a pause', async ({ page }) => {
    await load(page, clip('pause.mp4'));
    const path = await save(page, { ...GIF, end: 2.9 }, 'pause.gif');
    expect((await numbers(path)).at(-1)).toBe(5);
    expect(gifDelays(path).reduce((sum, delay) => sum + delay)).toBe(290);
    expect(Math.min(...gifDelays(path))).toBeGreaterThanOrEqual(2);
  });

  test('keeps black next to other dark colours', async ({ page }) => {
    await load(page, clip('dark.mp4'));
    const path = await save(page, GIF, 'dark.gif');
    expect(await colour(path, 0.25, 0.5)).toEqual([0, 0, 0]);
    for (const value of await colour(path, 0.75, 0.5)) expect(Math.abs(value - 10)).toBeLessThan(3);
  });

  test('keeps transparent parts', async ({ page }) => {
    await load(page, clip('transparent.webm'));
    const path = await save(page, GIF, 'transparent.gif');
    const { stdout } = spawnSync('ffmpeg', [
      '-v', 'error', '-i', path, '-frames:v', '1', '-vf', 'format=rgba,scale=2:1:flags=neighbor', '-f', 'rawvideo', '-',
    ]);
    expect([stdout[3], ...stdout.subarray(4, 8)]).toEqual([0, 255, 255, 255, 255]);
    // The edge is white too if the picture is scaled.
    const scaled = await save(page, { ...GIF, width: 240, height: 144 }, 'transparent-scaled.gif');
    const { stdout: pixels } = spawnSync('ffmpeg', [
      '-v', 'error', '-i', scaled, '-frames:v', '1', '-vf', 'format=rgba', '-f', 'rawvideo', '-',
    ]);
    const isWrong = (_: number, i: number) => i % 4 === 0 && pixels[i + 3] === 255 && pixels[i]! < 250;
    expect([pixels.length, pixels.filter(isWrong).length]).toEqual([4 * 240 * 144, 0]);
  });
});

test.describe('colours', () => {
  for (const name of [
    'quarters.mp4', 'untagged.mp4', 'rotated90.mp4', 'rotated180.mp4', 'rotated270.mkv', 'mirrored.mp4',
    'mirrored-rotated.mp4', 'wide-pixels.mp4', 'cropped.mp4', 'cropped.mkv',
  ]) {
    test(`are in the right place in ${name}`, async ({ page }) => {
      await load(page, clip(name));
      const { width, height } = await page.evaluate(() => spy.infos[0]!);
      const path = await save(page, {}, 'colours.mp4');
      const { video } = await describe(path);
      expect([video.width, video.height]).toEqual([width, height]);
      for (const [x, y] of [[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]] as const) {
        // FFmpeg turns the clip as players do.
        const [wanted, found] = await Promise.all([colour(clip(name), x, y), colour(path, x, y)]);
        // Without a graphics card, Chromium makes blue a little too dark.
        found.forEach((value, part) =>
          expect(Math.abs(value - wanted[part]!), `${found} instead of ${wanted} at ${x}, ${y}`).toBeLessThan(15),
        );
      }
    });
  }

  test('stay in their place when the size of the pictures changes', async ({ page }) => {
    await load(page, clip('resized.ts'));
    const path = await save(page, { start: 1.5, end: 1.9 }, 'resized.mp4');
    const wanted = [[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 0]];
    for (const [index, [x, y]] of ([[0.25, 0.25], [0.75, 0.25], [0.25, 0.75], [0.75, 0.75]] as const).entries()) {
      const found = await colour(path, x, y);
      expect(found.map((value) => (value > 128 ? 255 : 0)), `${found} at ${x}, ${y}`).toEqual(wanted[index]);
    }
  });

  test('of HDR are close to those of the desktop app', async ({ page, browserName }) => {
    test.skip(browserName === 'firefox', 'Firefox does not convert them, and the app says so.');
    await load(page, clip('hdr-usual.mp4'));
    const path = await save(page, {}, 'hdr.mp4');
    const desktop =
      'zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv';
    expect(await similarity(path, clip('hdr-usual.mp4'), desktop)).toBeGreaterThan(0.95);
  });
});

test.describe('sound', () => {
  for (const [name, start] of [['aac.mp4', 0], ['aac.mp4', 1], ['opus.mkv', 1], ['mp3.mp4', 0.77]] as const) {
    test(`stays with the pictures in ${name} from ${start} s on`, async ({ page }) => {
      await load(page, clip(name));
      const path = await save(page, { start, end: 4.5 }, 'sound.mp4');
      // The export begins with a picture, also if somebody chose a time next to it.
      const from = Math.round(start * 30) / 30;
      const wanted = BURSTS.map((time) => time - from).filter((time) => time > 0 && time < 4.5 - from);
      const found = await bursts(path);
      expect(found.length).toBe(wanted.length);
      found.forEach((time, index) => expect(Math.abs(time - wanted[index]!)).toBeLessThan(0.003));
      const { audio, duration } = await describe(path);
      expect(audio).toMatchObject({ codec_name: 'aac', sample_rate: '48000', channels: 1 });
      expect(Number(audio!.duration)).toBeCloseTo(4.5 - from, 3);
      expect(duration).toBeCloseTo(4.5 - from, 2);
    });
  }

  test('has two channels at most', async ({ page }) => {
    await load(page, clip('middle.mp4'));
    const { audio } = await describe(await save(page, {}, 'stereo.mp4'));
    expect(audio).toMatchObject({ codec_name: 'aac', channels: 2 });
  });

  test('is left out if it is muted', async ({ page }) => {
    await load(page, clip('plain.mp4'));
    const { audio } = await describe(await save(page, { sound: false, end: 0.5 }, 'mute.mp4'));
    expect(audio).toBeUndefined();
  });
});

test.describe('storage', () => {
  test('keeps only the last export, and the source stays as it is', async ({ page }) => {
    const source = output('source.mp4');
    copyFileSync(clip('plain.mp4'), source);
    await load(page, source);
    const first = await save(page, { end: 0.5 }, 'plain.mp4');
    const [name] = await stored(page);
    // A new export waits until the browser has surely begun with the download.
    await page.evaluate(() => {
      const now = performance.now.bind(performance);
      performance.now = () => now() + 10_000;
    });
    const second = await save(page, { end: 1 }, 'plain.mp4');
    expect(second).toBe(first);
    await expect.poll(async () => (await stored(page)).length).toBe(1);
    expect(await stored(page)).not.toContain(name);
    expect(await numbers(second)).toEqual(range(0, 30));
    expect(readFileSync(source).equals(readFileSync(clip('plain.mp4')))).toBe(true);
  });

  test('keeps nothing of an export that is cancelled', async ({ page }) => {
    await load(page, clip('slow.mp4'));
    // Cancelled at once, and while it encodes.
    for (const frames of [0, 5]) {
      const exporting = convert(page, {});
      await page.waitForFunction((frames) => {
        const progress = JSON.parse(clipcropEngine.exportProgress());
        return progress.frames >= frames;
      }, frames);
      await page.evaluate(() => clipcropEngine.cancelExport());
      expect(await exporting).toBeUndefined();
      expect(await stored(page)).toEqual([]);
    }
    // And it works again after that.
    expect((await convert(page, { end: 0.2 }))!.bytes).toBeGreaterThan(1000);
  });

  test('cleans up after a tab that was closed, but not while it is open', async ({ page, context }) => {
    await load(page, clip('slow.mp4'));
    void convert(page, {}).catch(() => {});
    await page.waitForFunction(() => JSON.parse(clipcropEngine.exportProgress()).frames > 0);
    const other = await context.newPage();
    await start(other);
    await other.waitForTimeout(500);
    expect((await stored(other)).length).toBe(1);
    await page.close();
    expect((await stored(other)).length).toBe(1);
    await other.reload();
    await expect.poll(() => stored(other)).toEqual([]);
  });

  test('keeps nothing when the page is left', async ({ page, context, browserName }) => {
    test.skip(browserName !== 'chromium', 'Firefox ends some pages before they have deleted it.');
    await load(page, clip('plain.mp4'));
    const other = await context.newPage();
    // The app would clean up when it starts.
    await other.goto('./licenses.html');
    await save(page, { end: 0.5 }, 'left.mp4');
    expect((await stored(other)).length).toBe(1);
    // By then the browser has surely begun with the download.
    await page.evaluate(() => {
      const now = performance.now.bind(performance);
      performance.now = () => now() + 10_000;
    });
    await page.close({ runBeforeUnload: true });
    await expect.poll(() => stored(other)).toEqual([]);
  });

  test('asks before the page is closed during an export', async ({ page }) => {
    await load(page, clip('slow.mp4'));
    // A browser only asks if somebody used the page.
    await page.mouse.click(200, 150);
    const exporting = convert(page, {}).catch(() => {});
    await page.waitForFunction(() => JSON.parse(clipcropEngine.exportProgress()).frames > 0);
    const [dialog] = await Promise.all([page.waitForEvent('dialog'), page.close({ runBeforeUnload: true })]);
    expect(dialog.type()).toBe('beforeunload');
    await dialog.dismiss();
    await page.evaluate(() => clipcropEngine.cancelExport());
    await exporting;
    await Promise.all([page.waitForEvent('close'), page.close({ runBeforeUnload: true })]);
  });

  test('says so if there is not enough room', async ({ page, context, browserName }) => {
    test.skip(browserName !== 'chromium', 'Only Chromium lets a test set the limit.');
    await load(page, clip('slow.mp4'));
    const session = await context.newCDPSession(page);
    const limit = (quotaSize: number) =>
      session.send('Storage.overrideQuotaForOrigin', { origin: new URL(page.url()).origin, quotaSize });
    // Room for the file, but not for its copy. How large it gets depends on the PC.
    const { bytes } = (await convert(page, { bitrate: 5_000_000 }))!;
    await limit(1.5 * bytes);
    await page.evaluate(() => {
      const warnings = new Set<string>();
      Object.assign(globalThis, { warnings });
      setInterval(() => warnings.add(JSON.parse(clipcropEngine.exportProgress()).warning), 20);
    });
    await convert(page, { bitrate: 5_000_000 });
    const warnings = await page.evaluate(() => [...(globalThis as unknown as { warnings: Set<string> }).warnings]);
    expect(warnings.join()).toContain('may not be enough room');
    await limit(100_000);
    await expect(convert(page, { bitrate: 5_000_000 })).rejects.toThrow('not enough room');
    expect(await stored(page)).toEqual([]);
  });

  test('says so if the clip is gone', async ({ page }) => {
    const source = output('gone.mp4');
    copyFileSync(clip('slow.mp4'), source);
    await load(page, source);
    rmSync(source);
    await expect(convert(page, {})).rejects.toThrow('cannot be read any more');
  });
});

test.describe('encoders', () => {
  /** Lets the software encoder pretend to be a graphics card, with a flaw. */
  const pretend = (flaw: string) => `{
    const Encoder = VideoEncoder;
    globalThis.VideoEncoder = class extends Encoder {
      static isConfigSupported(config) {
        if (config.hardwareAcceleration !== 'prefer-hardware') return Encoder.isConfigSupported(config);
        return Promise.resolve({ supported: config.codec.startsWith('avc1'), config });
      }
      constructor(init) { super(init); this.init = init; this.count = 0; }
      configure(config) {
        this.isHardware = config.hardwareAcceleration === 'prefer-hardware';
        const { bitrateMode, ...rest } = config;
        super.configure(this.isHardware ? { ...rest, hardwareAcceleration: 'prefer-software', bitrate: rest.bitrate ?? 1e6 } : config);
      }
      encode(frame, options) {
        this.count++;
        if (this.isHardware) { ${flaw} }
        super.encode(frame, options);
      }
    };
  }\n`;

  test('one that fails late is replaced by another, and the user is told', async ({ page }) => {
    await patchWorker(page, 'export', pretend(`if (this.count > 20) {
      super.close();
      return this.init.error(new DOMException('Broken for a test.', 'EncodingError'));
    }`));
    await load(page, clip('plain.mp4'));
    const exporting = save(page, {}, 'plain.mp4');
    await page.waitForFunction(() => JSON.parse(clipcropEngine.exportProgress()).warning?.includes('another try'));
    expect(await numbers(await exporting)).toEqual(range(0, 120));
  });

  test('a bitrate goes to graphics cards that name 30 fps at most', async ({ page, browserName }) => {
    test.slow(browserName === 'firefox');
    await patchWorker(page, 'export', `{
      const Encoder = VideoEncoder;
      globalThis.VideoEncoder = class extends Encoder {
        static async isConfigSupported(config) {
          if (config.hardwareAcceleration !== 'prefer-hardware') return Encoder.isConfigSupported(config);
          return { supported: config.framerate <= 30, config };
        }
        configure(config) {
          if (config.hardwareAcceleration !== 'prefer-hardware') return super.configure(config);
          console.log('card', config.framerate, config.bitrate);
          super.configure({ ...config, hardwareAcceleration: 'prefer-software' });
        }
      };
    }\n`);
    const asked: string[] = [];
    page.on('console', (message) => void (message.text().startsWith('card') && asked.push(message.text())));
    await load(page, clip('fast.mp4'));
    await page.evaluate(() => clipcropEngine.tryEncoders());
    // Four times as many pictures as the card is told, so a quarter of the bits.
    expect((await convert(page, { bitrate: 4e6 }))!.bitrate).toBe(4e6);
    expect(asked.at(-1)).toBe('card 30 1000000');
    // Windows would get wrong numbers for this one, so it is lowered. A second try has to know.
    const { bitrate } = (await convert(page, { bitrate: 60e6 }))!;
    expect(bitrate).toBeCloseTo(4 * 14_315_558, 0);
    expect(asked.at(-1)).toBe(`card 30 ${Math.round(bitrate! / 4)}`);
  });

  test('one that leaves out pictures is replaced by another', async ({ page }) => {
    await patchWorker(page, 'export', pretend('if (this.count === 20) return;'));
    await load(page, clip('plain.mp4'));
    expect(await numbers(await save(page, {}, 'plain.mp4'))).toEqual(range(0, 120));
  });

  test('nothing is lost if only the graphics card can decode, and fails once', async ({ page }) => {
    // As with HEVC, which has no software decoder.
    await patchWorker(page, 'export', `{
      const Decoder = VideoDecoder;
      let failures = 0;
      globalThis.VideoDecoder = class extends Decoder {
        static isConfigSupported(config) {
          if (config.hardwareAcceleration === 'prefer-software') return Promise.resolve({ supported: false, config });
          return Decoder.isConfigSupported(config);
        }
        constructor(init) { super(init); this.fail = init.error; this.count = 0; }
        configure(config) {
          if (config.hardwareAcceleration === 'prefer-software') throw new DOMException('Not supported.', 'NotSupportedError');
          super.configure(config);
        }
        decode(packet) {
          if (++this.count < 70 || failures++) return super.decode(packet);
          this.close();
          this.fail(new DOMException('Broken for a test.', 'EncodingError'));
        }
      };
    }\n`);
    await load(page, clip('plain.mp4'));
    expect(await numbers(await save(page, {}, 'plain.mp4'))).toEqual(range(0, 120));
  });

  test('a size that no encoder takes is refused', async ({ page, browserName }) => {
    test.skip(browserName === 'firefox', 'Firefox takes every size.');
    await load(page, clip('plain.mp4'));
    await expect(convert(page, { width: 8, height: 8 })).rejects.toThrow('cannot encode H.264 with 8x8 pixels');
    if (!(await offers(page, 'hevc'))) {
      await expect(convert(page, { codec: 'hevc' })).rejects.toThrow('cannot encode HEVC');
    }
    expect(await stored(page)).toEqual([]);
  });

  test('old versions of Firefox are asked to update for H.264', async ({ page }) => {
    await patchWorker(page, 'export', `Object.defineProperty(navigator, 'userAgent', {
      value: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:163.0) Gecko/20100101 Firefox/163.0',
    });\n`);
    await load(page, clip('plain.mp4'));
    await expect(convert(page, { end: 0.5 })).rejects.toThrow('Update Firefox or choose another codec');
    expect((await convert(page, { codec: 'av1', end: 0.5 }))!.bytes).toBeGreaterThan(1000);
  });

  test('HEVC works with a graphics card for it', async ({ page }) => {
    await load(page, clip('slow.mp4'));
    test.skip(!(await offers(page, 'hevc')), 'This browser cannot encode it.');
    const path = await save(page, { codec: 'hevc', start: 1, end: 3 }, 'hevc.mp4');
    expect(await numbers(path)).toEqual(range(60, 180));
    expect((await describe(path)).video).toMatchObject({ codec_name: 'hevc', codec_tag_string: 'hvc1', color_space: 'bt709' });
    expect(await similarity(path, clip('slow.mp4'), 'select=between(n\\,60\\,179)')).toBeGreaterThan(0.95);
  });

  test('the quality changes the size of the file', async ({ page }) => {
    await load(page, clip('slow.mp4'));
    for (const [codec, fine, coarse] of [['avc', 15, 33], ['av1', 20, 50]] as const) {
      const large = await convert(page, { codec, quality: fine, end: 1, sound: false });
      const small = await convert(page, { codec, quality: coarse, end: 1, sound: false });
      expect(large!.bytes).toBeGreaterThan(2 * small!.bytes);
    }
  });
});

test.describe('interface', () => {
  test.use({ viewport: { width: 1000, height: 700 } });

  const click = async (page: Page, x: number, y: number) => {
    await page.mouse.click(x, y);
    // egui needs a few pictures to open a list or to move what is below.
    await page.evaluate(async () => {
      for (let i = 0; i < 5; i++) await new Promise(requestAnimationFrame);
    });
  };

  /** Opens a clip, waits until the encoders were tried, and changes the settings. */
  async function prepare(page: Page, name: string, choose = async () => {}): Promise<Download[]> {
    const downloads: Download[] = [];
    page.on('download', (download) => downloads.push(download));
    await start(page);
    await page.evaluate(() => clipcropEngine.tryEncoders());
    await drop(page, clip(name));
    await expect(page).toHaveTitle(`${name} - ClipCrop`);
    await page.waitForFunction(() => spy.isLoaded);
    await choose();
    return downloads;
  }

  test('exports with the button and offers the file again', async ({ page }) => {
    const downloads = await prepare(page, 'plain.mp4');
    await click(page, 875, 318);
    await expect.poll(() => downloads.length, { timeout: 20_000 }).toBe(1);
    await expect(page).toHaveTitle('plain.mp4 - ClipCrop');
    await click(page, 813, 395);
    await expect.poll(() => downloads.length).toBe(2);
    for (const download of downloads) {
      // Firefox counts the second one.
      expect(download.suggestedFilename()).toMatch(/^plain crop(\(1\))?\.mp4$/);
      const path = output('plain.mp4');
      await download.saveAs(path);
      expect(await numbers(path)).toEqual(range(0, 120));
    }
  });

  test('makes a GIF with 480 pixels and 15 pictures a second', async ({ page }) => {
    const downloads = await prepare(page, 'plain.mp4', async () => {
      await click(page, 900, 88);
      await click(page, 857, 188);
    });
    // There is no quality and no sound to choose, so the button is further up.
    await click(page, 875, 234);
    await expect.poll(() => downloads.length, { timeout: 40_000 }).toBe(1);
    expect(downloads[0]!.suggestedFilename()).toBe('plain crop.gif');
    const path = output('plain.gif');
    await downloads[0]!.saveAs(path);
    const { video, times } = await describe(path);
    expect([video.width, video.height, times.length]).toEqual([480, 270, 60]);
  });

  for (const [name, bitrate, isMet] of [
    ['tries a second time if a file gets too large', 'config.bitrate * 1.5', true],
    ['gives up after the second time', '3e6', false],
  ] as const) {
    test(name, async ({ page }) => {
      await patchWorker(page, 'export', `{
        const { configure } = VideoEncoder.prototype;
        VideoEncoder.prototype.configure = function (config) {
          configure.call(this, config.bitrate ? { ...config, bitrate: ${bitrate} } : config);
        };
      }\n`);
      const downloads = await prepare(page, 'plain.mp4', async () => {
        await click(page, 928, 144);
        await page.mouse.dblclick(864, 172);
        await page.waitForTimeout(100);
        await page.keyboard.press('Control+a');
        await page.keyboard.type('0.2');
        await page.keyboard.press('Enter');
        // Mute.
        await click(page, 839, 256);
      });
      const bitrates = await page.evaluateHandle(() => {
        const list: number[] = [];
        const convert = clipcropEngine.export;
        clipcropEngine.export = (order) => {
          list.push(JSON.parse(order).bitrate);
          return convert.call(clipcropEngine, order);
        };
        return list;
      });
      await click(page, 875, 318);
      await expect.poll(() => downloads.length, { timeout: 40_000 }).toBe(1);
      const [first, second, third] = await bitrates.jsonValue();
      expect(first).toBeCloseTo((0.2e6 * 8 * 0.97) / 4, 0);
      expect(second).toBeLessThan(first!);
      expect(third).toBeUndefined();
      const path = output('small.mp4');
      await downloads[0]!.saveAs(path);
      expect(readFileSync(path).length < 0.2e6).toBe(isMet);
    });
  }
});
