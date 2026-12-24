// Opens clips in the app and looks at what it shows.
import { readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { expect, type Page } from '@playwright/test';
import type { Engine } from '../src/engine.ts';
import type { Info, Reply, Request, Start } from '../src/messages.ts';
import { DIGITS } from './clips.ts';

/**
 * A window for tests that only read the picture itself. Drawing without a graphics card
 * takes so long that a larger one gets half of the refreshes.
 */
export const SMALL = { width: 400, height: 300 };

/** A picture that was put on the screen. */
export interface Shown {
  /** The page's time. */
  at: number;
  /** The number that is drawn into it. */
  number: number;
  position: number;
}

/** A piece of sound that was handed to the browser. */
export interface Piece {
  /** When it starts on the audio device's clock, in samples. */
  start: number;
  channels: Float32Array[];
}

declare global {
  var clipcropEngine: Engine;
  var spy: {
    infos: Info[];
    errors: string[];
    shown: Shown[];
    pieces: Piece[];
    /** What the interface asked to repeat, if a test records it. */
    loops: [number, number][];
    /** The audio device's clock now, in samples, as far as it can be heard. */
    heard(): number;
    /** Whether a clip was loaded since `open` was called. */
    isLoaded: boolean;
    /** The app's name for the clip that was loaded last. */
    path: string;
    /** The colour at a place in the picture, from 0 to 1. */
    colour(x: number, y: number): [number, number, number];
    number(): number;
    size: [number, number];
  };
}

/** Looks over the app's shoulder, without a word about tests in its own code. */
function installSpy(digits: number): void {
  let gl: WebGL2RenderingContext | null = null;
  let texture: WebGLTexture | null = null;
  const colour = (x: number, y: number): [number, number, number] => {
    const pixel = new Uint8Array(4);
    if (!gl) return [0, 0, 0];
    const target = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, target);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
    const [width, height] = globalThis.spy.size;
    gl.readPixels(Math.floor(x * width), Math.floor(y * height), 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.deleteFramebuffer(target);
    return [pixel[0]!, pixel[1]!, pixel[2]!];
  };
  const number = () => {
    let sum = 0;
    for (let i = 0; i < digits; i++) if (colour((i + 0.5) / digits, 0.125)[1] > 128) sum += 2 ** i;
    return sum;
  };
  let context: BaseAudioContext | null = null;
  const heard = () => {
    if (!(context instanceof AudioContext)) return NaN;
    const { contextTime, performanceTime } = context.getOutputTimestamp();
    return (contextTime! + (performance.now() - performanceTime!) / 1000) * context.sampleRate;
  };
  const play = AudioBufferSourceNode.prototype.start;
  AudioBufferSourceNode.prototype.start = function (when = 0, offset = 0) {
    play.call(this, when, offset);
    const { buffer } = this;
    if (!buffer) return;
    context = this.context;
    const start = (when || context.currentTime) * buffer.sampleRate;
    const channels = Array.from({ length: buffer.numberOfChannels }, (_, i) => buffer.getChannelData(i));
    globalThis.spy.pieces.push({ start: start - offset * buffer.sampleRate, channels });
  };
  globalThis.spy = { pieces: [], loops: [], heard, infos: [], errors: [], shown: [], isLoaded: false, path: '', colour, number, size: [0, 0] };
  const upload = WebGL2RenderingContext.prototype.texImage2D;
  WebGL2RenderingContext.prototype.texImage2D = function (this: WebGL2RenderingContext, ...values: unknown[]) {
    (upload as (...values: unknown[]) => void).apply(this, values);
    const frame = values.at(-1);
    if (!(frame instanceof VideoFrame)) return;
    gl = this;
    texture = this.getParameter(this.TEXTURE_BINDING_2D);
    globalThis.spy.size = [frame.displayWidth, frame.displayHeight];
    const shown = { at: performance.now(), number: number(), position: NaN };
    globalThis.spy.shown.push(shown);
    queueMicrotask(() => (shown.position = globalThis.clipcropEngine.position()));
  };
}

export async function start(page: Page, address = '/'): Promise<void> {
  await page.addInitScript(installSpy, DIGITS);
  await page.goto(address);
  await watchEngine(page);
}

/** Waits for the app and looks over the shoulder of its engine. After a reload too. */
export async function watchEngine(page: Page): Promise<void> {
  await page.waitForFunction(() => globalThis.clipcropEngine?.hasScreen());
  await page.evaluate(() => {
    const engine = globalThis.clipcropEngine;
    const { load, probe, takeError } = engine;
    engine.load = (path) => {
      load.call(engine, path);
      globalThis.spy.shown = [];
      globalThis.spy.isLoaded = true;
      globalThis.spy.path = path;
    };
    engine.probe = async (path) => {
      try {
        const info = await probe.call(engine, path);
        globalThis.spy.infos.push(JSON.parse(info));
        return info;
      } catch (error) {
        globalThis.spy.errors.push((error as Error).message);
        throw error;
      }
    };
    engine.takeError = () => {
      const error = takeError.call(engine);
      if (error) globalThis.spy.errors.push(error);
      return error;
    };
  });
}

/** Drops files on the page. */
export async function drop(page: Page, ...paths: string[]): Promise<void> {
  const input = await page.evaluateHandle(() => {
    const input = document.createElement('input');
    input.type = 'file';
    input.multiple = true;
    return input;
  });
  await input.setInputFiles(paths);
  await input.evaluate((input) => {
    const dataTransfer = new DataTransfer();
    for (const file of input.files!) dataTransfer.items.add(file);
    const event = new DragEvent('drop', { dataTransfer, bubbles: true, cancelable: true });
    document.getElementById('clipcrop')!.dispatchEvent(event);
  });
}

/** Opens a clip and waits until it plays. */
export async function open(page: Page, path: string): Promise<Info> {
  await page.evaluate(() => {
    globalThis.spy.infos = [];
    globalThis.spy.errors = [];
    globalThis.spy.isLoaded = false;
  });
  await drop(page, path);
  await page.waitForFunction(() => spy.errors.length > 0 || (spy.isLoaded && spy.shown.length > 0));
  const { infos, errors } = await page.evaluate(() => globalThis.spy);
  // Firefox cannot convert the colours of HDR clips.
  expect(errors.filter((error) => !error.startsWith('Firefox makes the colours of HDR videos too pale'))).toEqual([]);
  return infos[0]!;
}

/** What is on the screen once everything that was asked for is done. */
export async function settled(page: Page): Promise<{ number: number; position: number; isPaused: boolean }> {
  await page.waitForFunction(() => globalThis.clipcropEngine.player.isSettled);
  return page.evaluate(() => {
    const engine = globalThis.clipcropEngine;
    return { number: globalThis.spy.number(), position: engine.position(), isPaused: engine.isPaused() };
  });
}

/** Opens an empty page of the site, for tests that only need a media worker. */
export async function startEmpty(page: Page): Promise<void> {
  await page.route('**/empty', (route) => route.fulfill({ contentType: 'text/html', body: '<!doctype html>' }));
  await page.goto('/empty');
}

/** What a media worker answers. */
export interface Decoded {
  info: Info;
  refused: string | null;
  /** When it gets loud after silence, in seconds from the first sample asked for. */
  bursts: number[];
  /** The channels of the sound if there is little of it. */
  sound: number[][];
  /** The times of the pictures, and how the stream ended. */
  pictures: number[];
  failed: string | null;
}

const WORKER = readdirSync(fileURLToPath(new URL('../dist/assets', import.meta.url))).find((name: string) => name.startsWith('media.worker'));

/**
 * Asks a media worker of its own, without the interface and faster than it plays.
 * `sound` is where to begin and how much, in seconds, and `before` which whole seconds of
 * it are read before that. `meanwhile` is called when the file
 * was chosen but not read.
 */
export async function decode(
  page: Page,
  path: string,
  wanted: { sound?: [number, number]; before?: number[]; pictures?: Start },
  meanwhile = () => {},
): Promise<Decoded> {
  const input = await page.evaluateHandle(() => Object.assign(document.createElement('input'), { type: 'file' }));
  await input.setInputFiles(path);
  // A browser looks at the size when somebody chooses or drops a file.
  await input.evaluate((input) => input.files![0]!.size);
  meanwhile();
  return input.evaluate(async (input, { sound, before = [], pictures: start, worker: name }) => {
    const worker = new Worker(`/assets/${name}`, { type: 'module' });
    const decoded: Decoded = { info: null!, refused: null, bursts: [], sound: [], pictures: [], failed: null };
    const ask = (request: Request, ...last: Reply['type'][]) =>
      new Promise<Reply>((resolve) => {
        worker.onmessage = ({ data }: MessageEvent<Reply>) => {
          if (data.type === 'picture') {
            decoded.pictures.push(data.time);
            data.frame.close();
          }
          if (last.includes(data.type)) resolve(data);
        };
        worker.postMessage(request);
      });
    const answer = await ask({ type: 'probe', path: 'clip', file: input.files![0]! }, 'probed', 'refused');
    if (answer.type === 'refused') return { ...decoded, refused: answer.error };
    if (answer.type === 'probed') decoded.info = answer.info;
    worker.postMessage({ type: 'load', path: 'clip' });
    const rate = decoded.info.sound?.rate ?? 0;
    for (const second of before) {
      await ask({ type: 'sound', id: 1, parts: [{ from: second * rate, count: rate }] }, 'sound');
    }
    // In pieces, as the player asks for them.
    for (let done = 0; sound && done < sound[1]; done += 0.25) {
      const parts = [{ from: Math.round((sound[0] + done) * rate), count: Math.round(rate / 4) }];
      const answer = await ask({ type: 'sound', id: 1, parts }, 'sound');
      if (answer.type !== 'sound') continue;
      answer.channels.forEach((channel, index) => {
        const list = (decoded.sound[index] ??= []);
        for (const value of channel) list.push(value);
      });
    }
    let loud = -Infinity;
    decoded.sound[0]?.forEach((value, index) => {
      if (Math.abs(value) < 0.25) return;
      if (index - loud > rate / 5) decoded.bursts.push(index / rate);
      loud = index;
    });
    if (decoded.sound[0] && decoded.sound[0].length > rate) decoded.sound = [];
    if (start) {
      const answer = await ask({ type: 'open', stream: 1, start, count: 100_000 }, 'ended', 'failed');
      if (answer.type === 'failed') decoded.failed = answer.error;
    }
    worker.terminate();
    return decoded;
  }, { ...wanted, worker: WORKER });
}

/** Makes the graphics card's decoder fail after so many packets. `kind` is the error. */
export async function breakDecoder(page: Page, packets: number, kind = 'EncodingError'): Promise<void> {
  const broken = `{
    const Decoder = VideoDecoder;
    globalThis.VideoDecoder = class extends Decoder {
      constructor(init) { super(init); this.fail = init.error; }
      configure(config) { super.configure(config); this.left = config.hardwareAcceleration === 'prefer-software' ? Infinity : ${packets}; }
      decode(chunk) {
        if (this.left-- > 0) return super.decode(chunk);
        if (this.state !== 'closed') this.close();
        this.fail(new DOMException('Broken for a test.', '${kind}'));
      }
    };
  }\n`;
  await patchWorker(page, 'media', broken);
}

/** Runs some code in a worker before its own. */
export async function patchWorker(page: Page, name: 'media' | 'export', code: string): Promise<void> {
  await page.route(`**/${name}.worker*.js`, async (route) => {
    const response = await route.fetch();
    await route.fulfill({ response, body: code + (await response.text()) });
  });
}
