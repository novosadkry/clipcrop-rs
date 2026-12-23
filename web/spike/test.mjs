// Checks the measurement pages in headless Chromium. Speed means nothing here:
// there is no graphics card. Usage: node test.mjs [part]...
import { execFileSync } from 'node:child_process';
import { existsSync, readFileSync, unlinkSync, writeFileSync } from 'node:fs';
import { extname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import assert from 'node:assert/strict';
import { chromium } from '@playwright/test';
import { makeSmallClips } from './clips.mjs';
import { TYPES, serve } from './serve.mjs';
import { Schedule, framesPossible } from './site/schedule.js';

const out = fileURLToPath(new URL('./test-output', import.meta.url));
const clips = join(out, 'clips');
makeSmallClips(clips);
const server = await serve(0);
const browser = await chromium.launch();

async function open() {
  const page = await browser.newPage({ viewport: { width: 1100, height: 700 } });
  page.on('console', (message) => message.type() === 'error' && console.log('page:', message.text()));
  page.on('pageerror', (error) => console.log('page error:', error.message));
  await page.goto(`http://localhost:${server.address().port}/`);
  await page.evaluate(() => spikeTest.ready);
  await page.evaluate((names) => Promise.all(names.map(async ([name, data]) => {
    const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
    (globalThis.files ??= {})[name] = new File([bytes], name);
  })), ['small.mp4', 'redblue.mp4'].map((name) => [name, readFileSync(join(clips, name)).toString('base64')]));
  return page;
}

/** Colours of points on the screen, given in CSS pixels. */
async function colours(page, points) {
  const png = (await page.screenshot()).toString('base64');
  return page.evaluate(async ([data, spots]) => {
    const image = await createImageBitmap(await (await fetch(`data:image/png;base64,${data}`)).blob());
    const context = new OffscreenCanvas(image.width, image.height).getContext('2d');
    context.drawImage(image, 0, 0);
    return spots.map(([x, y]) => [...context.getImageData(x, y, 1, 1).data].slice(0, 3));
  }, [png, points]);
}
const isClose = (a, b) => a.every((value, i) => Math.abs(value - b[i]) < 40);

async function preview(path) {
  const page = await open();
  await page.evaluate((path) => (spikeTest.showPage(false), spikeTest.play(files['redblue.mp4'], path)), path);
  await page.waitForFunction(() => spikeTest.peek().position > 0.3, null, { timeout: 15000 });
  const { crop, preview: [x, y, w, h] } = await page.evaluate(() => spikeTest.peek());
  assert.deepEqual(crop, { x: 0, y: 0, w: 640, h: 480 });
  const [top, bottom] = await colours(page, [[x + w * 0.4, y + h * 0.25], [x + w * 0.4, y + h * 0.75]]);
  assert(isClose(top, [255, 0, 0]) && isClose(bottom, [0, 0, 255]), `path ${path}: ${top} over ${bottom}`);

  // The wheel, then a drag, as a person does it.
  const centre = [x + w / 2, y + h / 2];
  await page.mouse.move(...centre);
  for (let i = 0; i < 4; i++) await page.mouse.wheel(0, 100);
  await page.waitForFunction(() => spikeTest.peek().crop.w < 500, null, { timeout: 20000 });
  await page.waitForTimeout(800);
  const zoomed = await page.evaluate(() => spikeTest.peek().crop);
  await page.mouse.down();
  await page.mouse.move(centre[0] + 40, centre[1] + 30, { steps: 6 });
  await page.waitForTimeout(500);
  await page.screenshot({ path: join(out, `path-${path}.png`) });
  await page.mouse.up();
  const moved = await page.evaluate(() => spikeTest.peek().crop);
  const scale = 640 / w;
  assert(Math.abs(moved.x - zoomed.x - 40 * scale) <= 4 && Math.abs(moved.y - zoomed.y - 30 * scale) <= 4, `path ${path}: ${JSON.stringify([zoomed, moved, scale])}`);
  assert.equal(moved.w, zoomed.w);
  const [outside] = await colours(page, [[x + 6, y + h * 0.25]]);
  assert(outside[0] < 160 && outside[0] > 40, `path ${path}: not dimmed: ${outside}`);
  console.log(`preview ${path}: picture, wheel and drag are right`);
  await page.close();
}

// The scheduler on simulated screens, with a decoder that is always in time.
function schedule() {
  for (const [hz, fps] of [[59.94, 60], [59.95, 60], [60, 60], [60, 59.94], [120, 60], [144, 60], [165, 60], [60, 30], [59.94, 30], [75, 60]]) {
    for (const jitter of [0, 0.3, 0.8]) {
      const plan = new Schedule();
      const seconds = 60;
      let next = 0;
      let shown = 0;
      let seed = 1;
      const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647 - 0.5;
      for (let i = 0; i < seconds * hz; i++) {
        while (plan.queue.length < 4) plan.push({ time: next++ / fps });
        if (plan.pick(1000 + (i * 1000) / hz + random() * 2 * jitter).item) shown += 1;
      }
      const due = Math.min(seconds * fps, seconds * hz);
      const missed = 100 * (1 - shown / due);
      // Where time 0 has moved to says whether the video ran too fast or slow.
      const drift = (plan.start - 1000) / seconds / 10;
      assert(Math.abs(missed) < 0.3 && Math.abs(drift) < 0.15, `${fps} fps at ${hz} Hz, jitter ${jitter}: ${missed.toFixed(2)} % missed, speed ${drift.toFixed(2)} % off`);
    }
  }
  // The count of missed frames. Clips: exact, times 3 ms off, a game at 90 fps
  // recorded at 60, and one that changes from 30 to 60 fps.
  const seconds = 28;
  let seed = 7;
  const random = () => (seed = (seed * 16807) % 2147483647) / 2147483647;
  const list = (count, time) => [...Array(count)].map((_, i) => time(i)).sort((a, b) => a - b);
  const recordings = {
    exact: list(seconds * 60, (i) => i / 60),
    uneven: list(seconds * 60, (i) => i / 60 + (random() + random() - 1) * 0.0073),
    'game at 90 fps': list(seconds * 60, (i) => Math.round((i / 60) * 90) / 90),
    changing: list(14 * 30, (i) => i / 30).concat(list(14 * 60, (i) => 14 + i / 60)),
  };
  // How a browser fails, and the least and most percent it must read.
  const browsers = {
    perfect: [() => true, () => true, 0, 0.9],
    'loses 2 of 100 refreshes': [(i) => i % 50 !== 0, () => true, 1, 6],
    'gets every second refresh': [(i) => i % 2 === 0, () => true, 25, 60],
    'has no frame for 150 ms each second': [() => true, (now) => now % 1000 > 150, 2, 25],
  };
  for (const [clip, times] of Object.entries(recordings)) {
    for (const [browser, [refreshes, hasFrames, least, most]] of Object.entries(browsers)) {
      for (const hz of [59.94, 60]) {
        const plan = new Schedule();
        const ticks = [];
        const shown = [];
        let next = 0;
        for (let i = 0; i < 26 * hz; i++) {
          const now = 5000 + (i * 1000) / hz + random() * 0.4;
          if (!refreshes(i + 1)) continue;
          ticks.push(now);
          while (hasFrames(now) && plan.queue.length < 4) plan.push({ time: times[next++] });
          if (plan.pick(now).item) shown.push(now);
        }
        // The page judges the worst phase: where a clip has only 30 fps, a lost
        // refresh costs nothing.
        const missed = Math.max(...[6500, 14900, 22300].map((start) => {
          const count = shown.filter((time) => time >= start && time < start + 8000).length;
          const possible = framesPossible(times, seconds, ticks.filter((time) => time >= shown[0]), hz, start, start + 8000) - 1;
          return Math.max(0, 100 * (1 - count / possible));
        }));
        assert(missed >= least && missed <= most, `${clip} clip at ${hz} Hz, browser ${browser}: ${missed.toFixed(2)} %`);
      }
    }
  }
  console.log('schedule: speed and missed frames are right');
}

const parts = {
  schedule,
  previewA: () => preview('A'),
  previewB: () => preview('B'),
  async export() {
    const page = await open();
    const result = await page.evaluate(async () => {
      const crop = { x: 200, y: 100, w: 640, h: 360 };
      const options = { file: files['small.mp4'], crop, width: 640, height: 360, keep: true, quality: { bitrate: 12e6 } };
      const { buffer, ...rest } = await spikeTest.exportOnce(options);
      if (!buffer) return rest;
      let text = '';
      for (const byte of new Uint8Array(buffer)) text += String.fromCharCode(byte);
      return { ...rest, data: btoa(text) };
    });
    assert(!result.error, result.error);
    const file = join(out, 'export.mp4');
    writeFileSync(file, Buffer.from(result.data, 'base64'));
    delete result.data;
    console.log('export', JSON.stringify(result));
    const probe = JSON.parse(execFileSync('ffprobe', ['-v', 'error', '-count_frames', '-show_streams', '-of', 'json', file]));
    const { nb_read_frames, width, height, codec_name, duration } = probe.streams[0];
    assert.deepEqual([nb_read_frames, width, height, codec_name], ['90', 640, 360, 'h264']);
    const similar = execFileSync('ffmpeg', ['-v', 'error', '-i', file, '-i', join(clips, 'small.mp4'), '-filter_complex', '[0:v]settb=1/25,setpts=N,format=yuv420p[a];[1:v]crop=640:360:200:100,settb=1/25,setpts=N,format=yuv420p[b];[a][b]ssim=stats_file=-', '-f', 'null', '-']).toString();
    const scores = [...similar.matchAll(/All:([\d.]+)/g)].map((match) => +match[1]);
    const mean = scores.reduce((a, b) => a + b) / scores.length;
    console.log(`export: ${scores.length} frames, ${duration} s, SSIM ${mean.toFixed(4)}, worst ${Math.min(...scores)}`);
    assert(mean > 0.95);
    await page.close();
  },
  async encoders() {
    const page = await open();
    console.log(JSON.stringify(await page.evaluate(() => spikeTest.encoderReport()), null, 1));
    await page.close();
  },
  async measure() {
    const page = await open();
    for (const path of ['A', 'B']) {
      const phases = await page.evaluate((path) => (spikeTest.showPage(false), spikeTest.measure(files['small.mp4'], path, 2)), path);
      console.log(`measure ${path}`, JSON.stringify(phases));
      for (const phase of Object.values(phases)) assert(phase.shownFps > 0 && phase.eguiMs.median > 0, path);
    }
    await page.close();
  },
  // The real clip, briefly: finds errors that only 4K shows.
  async big() {
    const page = await open();
    const result = await page.evaluate(async () => {
      const file = new File([await (await fetch('./clips/generated-4k60.mp4')).blob()], 'big.mp4');
      const once = await spikeTest.exportOnce({ file, seconds: 0.5, quality: { quantizer: 23, bitrate: 20e6 } });
      spikeTest.showPage(false);
      return { once, A: await spikeTest.measure(file, 'A', 2), B: await spikeTest.measure(file, 'B', 2) };
    });
    console.log('big', JSON.stringify(result));
    assert.equal(result.once.frames, 30);
    for (const path of ['A', 'B']) assert(result[path].playing.shownFps > 0, path);
    await page.close();
  },
  // The button that the owner presses, with a small clip in place of the big one.
  async button() {
    const page = await browser.newPage({ viewport: { width: 1100, height: 700 } });
    page.on('pageerror', (error) => console.log('page error:', error.message));
    await page.route('**/generated-4k60.mp4', (route) => route.fulfill({ path: join(clips, 'steady.mp4') }));
    await page.goto(`http://localhost:${server.address().port}/?seconds=0.8`);
    await page.setInputFiles('#file', join(clips, 'small.mp4'));
    await page.getByText('but the test needs at least').waitFor();
    // Changes from 30 to 60 fps.
    await page.setInputFiles('#file', join(clips, 'changing.mp4'));
    await page.getByText('changing.mp4: 320x180, 60 fps, avc1').waitFor();
    await page.click('#run:enabled');
    // Must not bring the page back over the video.
    await page.keyboard.press('Escape');
    await page.waitForTimeout(300);
    assert(await page.locator('#page').isHidden());
    await page.getByText('Saved as results/').waitFor({ timeout: 100000 });
    await page.screenshot({ path: join(out, 'button.png') });
    const [saved] = (await page.locator('#results').innerText()).match(/results\/\S+/);
    const report = JSON.parse(readFileSync(new URL(saved, import.meta.url)));
    unlinkSync(new URL(saved, import.meta.url));
    assert.deepEqual(Object.keys(report.clips), ['generated', 'own']);
    assert.equal(report.hidden, false);
    const notes = await page.locator('#results').innerText();
    assert(notes.includes('Your clip is not 4K60 H.264'));
    assert.equal(notes.includes('Playback counts only at 60 Hz'), Math.abs(report.refreshRate - 60) > 1);
    assert(notes.includes('no constant quality here'));
    assert.deepEqual([report.clips.generated.clip.isConstant, report.clips.own.clip.isConstant], [true, false]);
    for (const clip of Object.values(report.clips)) {
      const lengths = Object.values(clip.export).map((result) => result.error ?? Math.round(result.videoSeconds));
      assert.deepEqual(lengths, [3, 1]);
      for (const path of ['A', 'B']) {
        for (const phase of Object.values(clip.playback[path])) assert(phase.shownFps > 0 && phase.pageFps > 0, path);
      }
    }
    assert(report.encoders.video['H.264']);
    console.log('button', report.refreshRate, 'Hz', await page.locator('#results table').innerText());
    await page.close();
  },
  // As GitHub Pages serves it: another address, and in a subfolder.
  async published() {
    const home = 'https://pages.test/clipcrop/';
    const page = await browser.newPage({ viewport: { width: 1100, height: 700 } });
    page.on('pageerror', (error) => console.log('page error:', error.message));
    const strange = [];
    await page.context().route('**/*', (route) => {
      const request = route.request();
      const name = new URL(request.url()).pathname.replace('/clipcrop/', '') || 'index.html';
      const file = name.startsWith('clips/') ? join(clips, 'steady.mp4') : fileURLToPath(new URL(`./site/${name}`, import.meta.url));
      if (request.method() !== 'GET' || !request.url().startsWith(home) || !existsSync(file)) {
        strange.push(`${request.method()} ${request.url()}`);
        return route.abort();
      }
      return route.fulfill({ body: readFileSync(file), contentType: TYPES[extname(file)] });
    });
    await page.goto(`${home}?seconds=0.4`);
    await page.click('#run:enabled');
    const link = page.getByText('Save the results as a file');
    await link.waitFor({ timeout: 100000 });
    const waiting = page.waitForEvent('download');
    await link.click();
    const download = await waiting;
    assert.match(download.suggestedFilename(), /^clipcrop-chrome-\d+\.json$/);
    const report = JSON.parse(readFileSync(await download.path()));
    for (const path of ['A', 'B']) assert(report.clips.generated.playback[path].playing.shownFps > 0, path);
    assert.equal(report.clips.generated.export['20 Mbit/s'].error, undefined);
    assert(!page.url().includes('licenses'));
    assert((await (await page.goto(`${home}licenses.txt`)).text()).includes('Mozilla Public License'));
    assert.deepEqual(strange.filter((request) => !request.endsWith('/favicon.ico')), []);
    console.log('published: works in a subfolder, sends nothing, and the results can be saved');
    await page.close();
  },
};

try {
  const names = process.argv.slice(2);
  for (const name of names.length > 0 ? names : Object.keys(parts)) await parts[name]();
} finally {
  await browser.close();
  server.close();
}
