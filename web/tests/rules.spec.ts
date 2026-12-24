// The rules that need no browser.
import { readFileSync } from 'node:fs';
import { expect, test } from '@playwright/test';
import { Picker, SmoothClock } from '../src/clock.ts';
import { readShape } from '../src/container.ts';
import { Cut, ticks, type Showing } from '../src/cut.ts';
import { nameColours } from '../src/encoder.ts';
import { indexForFront } from '../src/front.ts';
import { codecString } from '../src/levels.ts';
import { POLICY } from '../src/policy.ts';
import { guessBitrate, quantizer, withoutOverflow } from '../src/quality.ts';
import { mixDown } from '../src/sound.ts';
import { Timeline, tolerance } from '../src/timeline.ts';
import { clip } from './clips.ts';

test('own servers send the same policy', () => {
  expect(readFileSync('../Caddyfile', 'utf8')).toContain(`header Content-Security-Policy "${POLICY}"`);
});

test('two times of the same picture are close', () => {
  expect(tolerance(1 / 30)).toBe(0.005);
  expect(tolerance(1 / 240)).toBeCloseTo(0.4 / 240, 9);
});

test('counts rounds from the first one, which can begin anywhere', () => {
  const timeline = new Timeline(0, 1.2, { start: 1, end: 1.5 });
  expect(timeline.at(0).index).toBe(0);
  expect(timeline.at(0.299).index).toBe(0);
  expect(timeline.at(0.301)).toEqual({ index: 1, start: expect.closeTo(0.3), end: expect.closeTo(0.8), from: 1 });
  const later = timeline.at(0.3 + 1000.25);
  expect(later.index).toBe(2001);
  expect(later.start).toBeCloseTo(1000.3, 9);
});

test('leaves out no sample and plays none twice', () => {
  const rate = 44100;
  // Neither length is a whole number of samples.
  const timeline = new Timeline(0, 0.123456, { start: 0.1, end: 0.2345678 });
  const samples: number[] = [];
  let begin = 0;
  for (const count of [1, 5000, 11025, 30000, 7]) {
    const parts = [...timeline.parts(begin, count, rate)];
    expect(parts.reduce((sum, part) => sum + part.count, 0)).toBe(count);
    for (const part of parts) for (let i = 0; i < part.count; i++) samples.push(part.from + i);
    begin += count;
  }
  let seams = 0;
  let largest = 0;
  for (const [index, sample] of samples.entries()) {
    const wanted = timeline.at(index / rate);
    const time = wanted.from + index / rate - wanted.start;
    const isSeam = index > 0 && sample !== samples[index - 1]! + 1;
    if (isSeam) {
      seams++;
      largest = Math.max(largest, Math.abs(sample - 0.1 * rate));
    } else if (time < 0.2345 && time > 0.1001) {
      largest = Math.max(largest, Math.abs(sample - time * rate));
    }
  }
  expect(largest).toBeLessThanOrEqual(1);
  expect(seams).toBe(Math.floor((samples.length / rate - 0.1111118) / 0.1345678) + 1);
});

/** Plays pictures of a steady clip on a screen and returns how many refreshes each stays. */
function play(fps: number, refresh: number, noise: number, seconds = 20): number[] {
  const picker = new Picker();
  const clock = new SmoothClock();
  const stays: number[] = [];
  let next = 1;
  let random = 1;
  for (let now = 0; now < seconds * 1000; now += refresh) {
    // An audio clock moves in steps and is read at odd moments.
    random = (random * 16807) % 2147483647;
    const position = clock.read(now, now + (random / 2147483647 - 0.5) * noise);
    const times = Array.from({ length: 4 }, (_, i) => ((next + i) * 1000) / fps);
    const index = picker.pick(now, position, times);
    if (index >= 0) {
      next += index + 1;
      for (let i = 0; i < index; i++) stays.push(0);
      stays.push(1);
    } else if (stays.length > 0) {
      stays[stays.length - 1]!++;
    }
  }
  // Without the start, where the clock is still unsteady, and the last picture.
  return stays.slice(fps, -1);
}

test('is on time again after pictures came late', () => {
  const picker = new Picker();
  const refresh = 1000 / 60;
  let now = 0;
  // For a second, each picture is half a second late.
  for (let i = 0; i < 60; i++) picker.pick((now += refresh), now + 500, [now, now + refresh]);
  for (let i = 0; i < 10; i++) {
    now += refresh;
    expect(picker.pick(now, now, [now - refresh, now + 2 * refresh])).toBe(0);
  }
});

test('shows every picture equally long if the screen allows it', () => {
  for (const [fps, hertz, refreshes] of [[60, 60, 1], [30, 60, 2], [60, 120, 2], [30, 144, null], [24, 60, null], [120, 60, null]] as const) {
    const stays = play(fps, 1000 / hertz, 6);
    const uneven = stays.filter((stay) => (refreshes ? stay !== refreshes : Math.abs(stay - hertz / fps) >= 1)).length;
    expect(uneven / stays.length, `${fps} fps at ${hertz} Hz`).toBeLessThan(0.01);
  }
});

test('mixes many channels into two as FFmpeg does', () => {
  const mix = (values: number[], wanted = 2) =>
    mixDown(values.map((value) => Float32Array.of(value)), wanted).map(([value]) => value);
  expect(mix([0.5], 1)).toEqual([0.5]);
  expect(mix([0.5, -0.25])).toEqual([0.5, -0.25]);
  // 5.1: left, right, middle, bass, and the two at the back.
  const half = expect.closeTo(Math.SQRT1_2, 5);
  expect(mix([1, 0, 0, 0, 0, 0])).toEqual([1, 0]);
  expect(mix([0, 0, 1, 0, 0, 0])).toEqual([half, half]);
  expect(mix([0, 0, 0, 1, 0, 0])).toEqual([0, 0]);
  expect(mix([0, 0, 0, 0, 0, 1])).toEqual([0, half]);
});

test('reads a file with very many small parts quickly', async () => {
  // A Matroska file whose list of tracks has a million empty elements.
  const tracks = new Uint8Array(2_000_000).map((_, index) => (index % 2 ? 0x80 : 0xec));
  const size = 0x10000000 + tracks.length;
  const head = [0x1a, 0x45, 0xdf, 0xa3, 0x80, 0x18, 0x53, 0x80, 0x67, 0x01, 255, 255, 255, 255, 255, 255, 255, 0x16, 0x54, 0xae, 0x6b];
  const file = new Blob([Uint8Array.from([...head, size >> 24, size >> 16, size >> 8, size]), tracks]);
  const start = performance.now();
  await readShape(file, 1, 320, 180);
  expect(performance.now() - start).toBeLessThan(3000);
});

/** Exports pictures with these times, and returns the number and time of each one in it. */
function cut(times: number[], start: number, end: number, fps: number, newFps: number | null = null) {
  const cut = new Cut(start, end, fps, newFps);
  const chosen = times.map((time, number) => ({ time, number })).filter(({ time }) => time >= cut.from && time < cut.to);
  const shown: (Showing & { number: number })[] = [];
  chosen.forEach(({ time, number }, index) => {
    const isLast = index === chosen.length - 1;
    const next = times[number + 1] ?? time + 1 / fps;
    for (const showing of cut.add(time, next, isLast)) shown.push({ ...showing, number });
  });
  return { cut, shown };
}
const steady = (count: number, fps: number, digits = 9) =>
  Array.from({ length: count }, (_, index) => Number((index / fps).toFixed(digits)));

test('keeps the times of pictures', () => {
  const { cut: part, shown } = cut(steady(60, 30), 0.5, 1, 30);
  expect(shown.map(({ number }) => number)).toEqual(Array.from({ length: 15 }, (_, i) => 15 + i));
  shown.forEach(({ time, duration }, index) => {
    expect(time).toBeCloseTo(index / 30, 9);
    expect(duration).toBeCloseTo(1 / 30, 9);
  });
  expect(part.length).toBeCloseTo(0.5, 9);
});

test('evens out times that a file rounded to 1 ms', () => {
  for (const fps of [24, 30000 / 1001, 30, 50, 60, 120]) {
    const times = steady(200, fps, 3);
    for (const first of [0, 1, 2, 50]) {
      const { shown } = cut(times, times[first]!, times[100]!, fps);
      expect(shown.length).toBe(100 - first);
      shown.forEach(({ time }, index) => expect(time * fps).toBeCloseTo(index, 6));
    }
  }
});

test('evens them out too if the first picture comes after the start', () => {
  // The sound of the file begins 21 ms earlier.
  const times = steady(200, 60, 9).map((time) => Number((time + 0.021).toFixed(3)));
  const { shown } = cut(times, 0, 3, 60);
  expect(shown[0]!.time).toBe(0);
  for (let i = 2; i < shown.length; i++) expect(shown[i]!.time - shown[i - 1]!.time).toBeCloseTo(1 / 60, 6);
});

test('ends the last picture with the selection', () => {
  // The third picture stays for 2 s, of which half a second is selected.
  const { shown } = cut([0, 0.1, 0.2, 2.2, 2.3], 0, 0.7, 10);
  expect(shown.map(({ number }) => number)).toEqual([0, 1, 2]);
  expect(shown[2]!.time + shown[2]!.duration).toBeCloseTo(0.7, 9);
});

test('shows the first picture from the beginning', () => {
  const { cut: part, shown } = cut([0, 1, 2, 3], 0.4, 2.5, 1);
  expect(shown).toEqual([
    { number: 1, time: 0, duration: expect.closeTo(1.6, 2) },
    { number: 2, time: expect.closeTo(1.6, 2), duration: expect.closeTo(0.5, 2) },
  ]);
  expect(part.start).toBe(0.4);
});

test('repeats and leaves out pictures for a new frame rate', () => {
  const numbers = (from: number, to: number, count: number, end = count / from) =>
    cut(steady(count, from), 0, end, from, to).shown.map(({ number }) => number);
  expect(numbers(30, 60, 3)).toEqual([0, 0, 1, 1, 2, 2]);
  // What FFmpeg's filter gives for the same pictures.
  expect(numbers(30, 15, 6)).toEqual([0, 2, 4]);
  expect(numbers(60, 24, 10)).toEqual([0, 3, 5, 8]);
  expect(numbers(24, 60, 5)).toEqual([0, 0, 0, 1, 1, 2, 2, 2, 3, 3, 4, 4]);
  expect(numbers(25, 30, 8)).toEqual([0, 1, 1, 2, 3, 4, 5, 6, 6, 7]);
  expect(numbers(30, 24, 13)).toEqual([0, 1, 2, 4, 5, 6, 7, 9, 10, 11]);
  expect(numbers(50, 15, 20)).toEqual([1, 4, 8, 11, 14, 18]);
  // One picture is not lost, however short it is.
  expect(numbers(60, 15, 1)).toEqual([0]);
  expect(numbers(60, 15, 60, 1 / 60)).toEqual([0]);
});

test('counts time in the same steps as the desktop app', () => {
  expect(ticks(30)).toBe(390);
  expect(ticks(60)).toBe(360);
  expect(ticks(240)).toBe(480);
  expect(ticks(30000 / 1001)).toBeCloseTo(389.61, 2);
  // One picture that is shown for 40 minutes.
  expect(ticks(1 / 2400)).toBe(400);
});

/** The boxes at the top of an MP4, by name. */
function boxes(bytes: Uint8Array): Map<string, Uint8Array> {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const found = new Map<string, Uint8Array>();
  for (let at = 0; at < bytes.length; at += view.getUint32(at)) {
    found.set(String.fromCharCode(...bytes.subarray(at + 4, at + 8)), bytes.subarray(at, at + view.getUint32(at)));
  }
  return found;
}

test('moves the index of an MP4 to the front as FFmpeg does', () => {
  const [atEnd, atFront] = ['plain.mp4', 'plain-front.mp4'].map((name) => boxes(readFileSync(clip(name))).get('moov')!);
  expect([...indexForFront(atEnd!)]).toEqual([...atFront!]);
});

test('makes room for positions above 4 GiB', () => {
  const list = Uint8Array.of(0, 0, 0, 24, 0x73, 0x74, 0x63, 0x6f, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 32, 255, 255, 255, 240);
  const head = Uint8Array.of(0, 0, 0, 40, 0x6d, 0x6f, 0x6f, 0x76, 0, 0, 0, 8, 0x66, 0x72, 0x65, 0x65);
  const moved = indexForFront(Uint8Array.from([...head, ...list]));
  // The box is 8 bytes longer, so everything is 48 bytes further behind.
  expect(moved.length).toBe(48);
  expect(String.fromCharCode(...moved.subarray(20, 24))).toBe('co64');
  const view = new DataView(moved.buffer);
  expect([view.getBigUint64(32), view.getBigUint64(40)]).toEqual([80n, 0xfffffff0n + 48n]);
});

test('hands Windows no bitrate that overflows', () => {
  expect(withoutOverflow(5_000_000, 60)).toBe(5_000_000);
  for (const [bitrate, fps] of [[7.63e6, 60], [15.39e6, 30], [77.47e6, 60], [100e6, 120], [100e6, 24]] as const) {
    const lower = withoutOverflow(bitrate, fps);
    const kept = (value: number) => ((value * fps) % 2 ** 32) / fps;
    expect(lower).toBeLessThanOrEqual(bitrate);
    expect(kept(lower)).toBeCloseTo(lower, 3);
    expect(kept(10 * lower)).toBeGreaterThanOrEqual(lower);
  }
  expect(withoutOverflow(7.63e6, 60)).toBeGreaterThan(0.9 * 7.63e6);
});

test('names the colours in keyframes of VP9 if they are unknown', () => {
  const named = (...bytes: number[]) => [...(nameColours((data = Uint8Array.from(bytes))), data)];
  let data: Uint8Array;
  // As Firefox writes it, already named, another picture, and H.264.
  expect(named(0x82, 0x49, 0x83, 0x42, 0x00, 0x13)).toEqual([0x82, 0x49, 0x83, 0x42, 0x40, 0x13]);
  expect(named(0x82, 0x49, 0x83, 0x42, 0x20)).toEqual([0x82, 0x49, 0x83, 0x42, 0x20]);
  expect(named(0x86, 0x49, 0x83, 0x42, 0x00)).toEqual([0x86, 0x49, 0x83, 0x42, 0x00]);
  expect(named(0, 0, 0, 1, 0x65)).toEqual([0, 0, 0, 1, 0x65]);
});

test('names a level that is enough for the size, the rate and the bitrate', () => {
  for (const [w, h, fps, bitrate, ...wanted] of [
    [1280, 720, 60, 0, 'avc1.640020', 'hvc1.1.6.L120.B0', 'av01.0.08M.08', 'vp09.00.40.08'],
    [1920, 1080, 30, 0, 'avc1.640028', 'hvc1.1.6.L120.B0', 'av01.0.08M.08', 'vp09.00.40.08'],
    [1920, 1080, 60, 0, 'avc1.64002a', 'hvc1.1.6.L123.B0', 'av01.0.09M.08', 'vp09.00.41.08'],
    [1920, 1080, 60, 50e6, 'avc1.64002a', 'hvc1.1.6.H123.B0', 'av01.0.09H.08', 'vp09.00.50.08'],
    [3840, 2160, 30, 0, 'avc1.640033', 'hvc1.1.6.L150.B0', 'av01.0.12M.08', 'vp09.00.50.08'],
    [3840, 2160, 60, 0, 'avc1.640034', 'hvc1.1.6.L153.B0', 'av01.0.13M.08', 'vp09.00.51.08'],
    [7680, 4320, 60, 0, 'avc1.64003d', 'hvc1.1.6.L183.B0', 'av01.0.17M.08', 'vp09.00.61.08'],
    [16, 16, 25, 0, 'avc1.64000a', 'hvc1.1.6.L30.B0', 'av01.0.00M.08', 'vp09.00.10.08'],
    // Nothing is enough for these.
    [16384, 16384, 240, 0, 'avc1.64003e', 'hvc1.1.6.L186.B0', 'av01.0.18M.08', 'vp09.00.62.08'],
  ] as const) {
    const names = (['avc', 'hevc', 'av1', 'vp9'] as const).map((codec) => codecString(codec, w, h, fps, bitrate));
    expect(names, `${w}x${h} at ${fps}`).toEqual(wanted);
  }
});

test('the slider stays within what the encoders take', () => {
  expect([1, 21, 51].map((quality) => quantizer('avc', quality))).toEqual([6, 26, 51]);
  expect([1, 30, 63].map((quality) => quantizer('av1', quality))).toEqual([4, 120, 252]);
  const rate = (quality: number, width = 1920, height = 1080) => guessBitrate('avc', quality, width, height, 30, null);
  expect(rate(21) / 1e6).toBeCloseTo(11.5, 1);
  expect(rate(30)).toBeCloseTo(rate(21) / 4, 0);
  expect(rate(1, 7680, 4320)).toBe(100e6);
  expect(rate(51, 16, 16)).toBe(100e3);
});
