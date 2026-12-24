// Exports with the app and looks at the files with FFmpeg.
import { execFile } from 'node:child_process';
import { mkdirSync, readFileSync } from 'node:fs';
import { promisify } from 'node:util';
import { expect, test, type Page } from '@playwright/test';
import type { Made } from '../src/exporter.ts';
import type { Order } from '../src/messages.ts';
import { clip, DIGITS } from './clips.ts';
import { drop, start } from './app.ts';

const run = promisify(execFile);
const LARGE = { maxBuffer: 1 << 28 };

/** Opens the app with a clip that does not play, because a test exports it. */
export async function load(page: Page, path: string, address = '/'): Promise<void> {
  await start(page, address);
  await drop(page, path);
  await page.waitForFunction(() => spy.errors.length > 0 || spy.isLoaded);
  await page.evaluate(() => globalThis.clipcropEngine.setPaused(true));
}

/** Exports the open clip and returns the path of the download. */
export async function save(page: Page, wanted: Partial<Order>, name: string): Promise<string> {
  const download = page.waitForEvent('download');
  const saved = await convert(page, wanted);
  expect(saved).toBeDefined();
  await page.evaluate((name) => globalThis.clipcropEngine.download(name), name);
  const target = output(name);
  await (await download).saveAs(target);
  return target;
}

/** Exports the open clip without a download. Returns nothing if it is cancelled. */
export function convert(page: Page, wanted: Partial<Order>): Promise<Made | undefined> {
  return page.evaluate(async (wanted) => {
    const info = globalThis.spy.infos.at(-1)!;
    const order: Order = {
      path: globalThis.spy.path,
      container: 'mp4',
      codec: 'avc',
      crop: { x: 0, y: 0, w: info.width, h: info.height },
      width: wanted.crop?.w ?? info.width,
      height: wanted.crop?.h ?? info.height,
      start: 0,
      end: info.duration,
      fps: null,
      // So high that only mistakes make a difference.
      quality: 6,
      bitrate: null,
      sound: info.sound !== null,
      ...wanted,
    };
    const saved = await globalThis.clipcropEngine.export(JSON.stringify(order));
    return saved && JSON.parse(saved);
  }, wanted);
}

/** The files in the browser's private storage. */
export function stored(page: Page): Promise<string[]> {
  return page.evaluate(async () => {
    const names: string[] = [];
    const list = async (folder: FileSystemDirectoryHandle) => {
      for await (const [name, handle] of folder.entries()) {
        if (handle.kind === 'directory') await list(handle as FileSystemDirectoryHandle);
        else names.push(name);
      }
    };
    await list(await navigator.storage.getDirectory());
    return names;
  });
}

/** A place for files that a test makes. */
export function output(name: string): string {
  mkdirSync(clip('out'), { recursive: true });
  // Tests run at the same time, but not twice with one number.
  return clip(`out/${test.info().testId}-${name}`);
}

interface Stream {
  codec_name: string;
  codec_tag_string: string;
  width: number;
  height: number;
  pix_fmt: string;
  profile: string;
  sample_aspect_ratio: string;
  color_space: string;
  color_primaries: string;
  color_transfer: string;
  color_range: string;
  avg_frame_rate: string;
  start_time: string;
  duration: string;
  sample_rate: string;
  channels: number;
}

/** What ffprobe says about a file. */
export interface Described {
  video: Stream;
  audio: Stream | undefined;
  /** When the pictures are shown, in this order. */
  times: number[];
  /** When the last one ends. */
  end: number;
  duration: number;
}

export async function describe(path: string): Promise<Described> {
  const { stdout } = await run('ffprobe', [
    '-v', 'error', '-show_streams', '-show_format', '-show_entries', 'packet=stream_index,pts_time,duration_time',
    '-of', 'json', path,
  ], LARGE);
  const { streams, packets, format } = JSON.parse(stdout);
  const video = streams.find((stream: { codec_type: string }) => stream.codec_type === 'video');
  // The last packet is not the last picture if the encoder changed their order, as Firefox's
  // does. Then packets have no length, and the average rate is only a guess.
  const isReordered = video.has_b_frames > 0;
  if (isReordered) video.avg_frame_rate = video.r_frame_rate;
  const shown = packets
    .filter((packet: { stream_index: number }) => packet.stream_index === video.index)
    .map((packet: Record<string, string>) => ({ time: Number(packet.pts_time), length: Number(packet.duration_time ?? 0) }))
    .sort((a: { time: number }, b: { time: number }) => a.time - b.time);
  return {
    video,
    audio: streams.find((stream: { codec_type: string }) => stream.codec_type === 'audio'),
    times: shown.map(({ time }: { time: number }) => time),
    end: isReordered && video.duration ? Number(video.duration) : shown.at(-1).time + shown.at(-1).length,
    duration: Number(format.duration),
  };
}

/** How long each picture of a GIF lasts, in 1/100 s. FFmpeg reads short ones as longer. */
export function gifDelays(path: string): number[] {
  const bytes = readFileSync(path);
  const delays: number[] = [];
  for (let at = 0; (at = bytes.indexOf(Uint8Array.of(0x21, 0xf9, 4), at)) >= 0; at++) {
    if (bytes[at + 7] === 0) delays.push(bytes[at + 4]! + 256 * bytes[at + 5]!);
  }
  return delays;
}

/** The numbers that are drawn into the pictures of a file. */
export async function numbers(path: string): Promise<number[]> {
  const { stdout } = await run('ffmpeg', [
    '-v', 'error', '-i', path, '-map', '0:v:0', '-fps_mode', 'passthrough',
    '-vf', `crop=iw:ih/8:0:ih/16,scale=${DIGITS}:1:flags=area`, '-pix_fmt', 'gray', '-f', 'rawvideo', '-',
  ], { ...LARGE, encoding: 'buffer' });
  const found: number[] = [];
  for (let at = 0; at < stdout.length; at += DIGITS) {
    let sum = 0;
    for (let i = 0; i < DIGITS; i++) if (stdout[at + i] > 128) sum += 2 ** i;
    found.push(sum);
  }
  return found;
}

/** The times at which a file gets loud after silence, in seconds. */
export async function bursts(path: string): Promise<number[]> {
  const rate = 48000;
  const { stdout } = await run('ffmpeg', [
    // Samples before 0 only help the decoder to start, and nobody hears them.
    '-v', 'error', '-copyts', '-i', path, '-map', '0:a:0', '-ac', '1', '-af', `aresample=${rate}:first_pts=0`, '-f', 's16le', '-',
  ], { ...LARGE, encoding: 'buffer' });
  const samples = new Int16Array(stdout.buffer.slice(stdout.byteOffset, stdout.byteOffset + stdout.byteLength));
  const found: number[] = [];
  let loud = -Infinity;
  samples.forEach((value, index) => {
    if (Math.abs(value) < 8000) return;
    if (index - loud > rate / 5) found.push(index / rate);
    loud = index;
  });
  return found;
}

/** How similar an export is to the clip after these filters, from 0 to 1. */
export async function similarity(path: string, source: string, filters: string): Promise<number> {
  const same = 'settb=1/25,setpts=N,format=yuv420p';
  const { stdout } = await run('ffmpeg', [
    '-v', 'error', '-i', path, '-i', source,
    '-filter_complex', `[0:v]${same}[a];[1:v]${filters},${same}[b];[a][b]ssim=stats_file=-`, '-f', 'null', '-',
  ], LARGE);
  const scores = [...stdout.matchAll(/All:([\d.]+)/g)].map(([, score]) => Number(score));
  expect(scores.length, stdout).toBeGreaterThan(0);
  return scores.reduce((sum, score) => sum + score) / scores.length;
}

/** The colour of the first picture around a place, read as a player does. */
export async function colour(path: string, x: number, y: number): Promise<number[]> {
  const { video } = await describe(path);
  const guess = video.width >= 1280 || video.height > 576 ? 'bt709' : 'smpte170m';
  const matrix = video.color_space && video.color_space !== 'unknown' ? 'auto' : guess;
  const { stdout } = await run('ffmpeg', [
    '-v', 'error', '-i', path, '-frames:v', '1', '-vf',
    `scale=in_color_matrix=${matrix},format=gbrp,crop=4:4:iw*${x}-2:ih*${y}-2,scale=1:1:flags=area,format=rgb24`, '-f', 'rawvideo', '-',
  ], { ...LARGE, encoding: 'buffer' });
  return [...stdout];
}
