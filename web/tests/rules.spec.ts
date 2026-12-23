// The rules that need no browser.
import { expect, test } from '@playwright/test';
import { Picker, SmoothClock } from '../src/clock.ts';
import { readShape } from '../src/container.ts';
import { mixDown } from '../src/sound.ts';
import { Timeline, tolerance } from '../src/timeline.ts';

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
