// Finds an encoder that works, and turns the quality of the interface into its settings.
// Runs in the export worker.
import { EncoderFailure, type Encoding } from './encoder.ts';
import { codecString } from './levels.ts';
import type { Codec, Container, Order } from './messages.ts';
import { patience } from './patience.ts';

type VideoCodec = Exclude<Codec, 'gif'>;

/** What the export panel offers, if the codec works. */
const PAIRS: [Container, VideoCodec][] = [
  ['mp4', 'avc'],
  ['mp4', 'hevc'],
  ['mp4', 'av1'],
  ['mkv', 'avc'],
  ['mkv', 'hevc'],
  ['mkv', 'av1'],
  ['mkv', 'vp9'],
  ['webm', 'av1'],
  ['webm', 'vp9'],
];
/** Seconds for a few pictures. Some encoders neither answer nor fail. */
const PATIENCE = 10;
/** Software encodes a small picture for the test. It is slow, and the size changes nothing. */
const [SMALL_WIDTH, SMALL_HEIGHT] = [320, 180];
/** More is never needed, and encoders refuse much higher ones. As in `src/settings.rs`. */
const [LEAST_BITS, MOST_BITS] = [100_000, 100_000_000];

/** Chromium brings OpenH264 for H.264 in software. Other browsers have something else. */
const HAS_OPENH264 = 'userAgentData' in navigator;
/** What OpenH264 counts at most. */
const OPENH264_FPS = 60;

const NAMES: Record<VideoCodec, string> = { avc: 'H.264', hevc: 'HEVC', av1: 'AV1', vp9: 'VP9' };

/** The pairs of container and codec that work in a usual size. */
export async function tryEncoders(): Promise<[Container, Codec][]> {
  const codecs = [...new Set(PAIRS.map(([, codec]) => codec))];
  const works = await Promise.all(
    codecs.map(async (codec) => {
      const picture = { codec, width: 1280, height: 720, quality: 30, bitrate: null };
      return !(await encodings(picture, 30, 30, async () => null).next()).done;
    }),
  );
  // A GIF needs no encoder of the browser.
  return [...PAIRS.filter(([, codec]) => works[codecs.indexOf(codec)]), ['gif', 'gif']];
}

/** The version of Firefox, or 0 in other browsers. */
const FIREFOX = Number(/Firefox\/(\d+)/.exec(navigator.userAgent)?.[1] ?? 0);
/** With less bitrate, its AV1 files shrink less than in proportion. Measured. */
const FIREFOX_AV1_POWER = 1.5;
/** Older ones store H.264 with wrong times and a wrong description. */
const FIRST_FIREFOX = 164;

/** Refuses what the browser makes wrong without saying so. */
export function checkBrowser(codec: Codec): void {
  if (codec === 'avc' && FIREFOX && FIREFOX < FIRST_FIREFOX) {
    throw new Error(`Firefox makes correct H.264 videos only from version ${FIRST_FIREFOX} on. Update Firefox or choose another codec.`);
  }
}

/** Why there is no encoder at all for an export. */
export function refuse({ codec, width, height }: Pick<Order, 'codec' | 'width' | 'height'>): Error {
  const name = NAMES[codec as VideoCodec];
  return new Error(`This browser cannot encode ${name} with ${width}x${height} pixels on this device. Choose another codec or size.`);
}

/**
 * The encoders that work for an export, the best one first. What a browser says about its
 * encoders is not always true, so each one has to encode a few pictures.
 *
 * `fps` is the rate of the clip where it is fastest, and `average` that of the whole export.
 * `measure` returns the bytes of an average picture without a limit, from H.264 in software.
 */
export async function* encodings(
  order: Pick<Order, 'codec' | 'width' | 'height' | 'quality' | 'bitrate'>,
  fps: number,
  average: number,
  measure: () => Promise<number | null>,
): AsyncGenerator<Encoding> {
  const { width, height, quality } = order;
  const codec = order.codec as VideoCodec;
  for (const hardwareAcceleration of ['prefer-hardware', 'prefer-software'] as const) {
    const isHardware = hardwareAcceleration === 'prefer-hardware';
    // No browser has HEVC in software.
    if (codec === 'hevc' && !isHardware) return;
    const base: VideoEncoderConfig = {
      codec: codecString(codec, width, height, fps),
      width,
      height,
      hardwareAcceleration,
      latencyMode: 'quality',
      ...(codec === 'avc' && { avc: { format: 'avc' } }),
      ...(codec === 'hevc' && { hevc: { format: 'hevc' } }),
    };
    if (order.bitrate === null) {
      const options = { [codec]: { quantizer: quantizer(codec, quality) } };
      // Chrome refuses more than 30 with some graphics cards that can do it.
      for (const framerate of isHardware && fps > 30 ? [fps, 30] : [fps]) {
        const config: VideoEncoderConfig = { ...base, framerate, bitrateMode: 'quantizer' };
        if (!(await keepsQuality(config, codec))) continue;
        yield { codec, config, options, bitrate: null, power: 1 };
        break;
      }
    }
    const isOpenH264 = codec === 'avc' && !isHardware && HAS_OPENH264;
    const measured = isOpenH264 && order.bitrate === null ? await measure() : null;
    const bitrate = Math.round(order.bitrate ?? guessBitrate(codec, quality, width, height, fps, measured));
    const most = isOpenH264 ? OPENH264_FPS : Infinity;
    const power = codec === 'av1' && FIREFOX ? FIREFOX_AV1_POWER : 1;
    for (const framerate of isHardware && average > 30 ? [average, 30] : [Math.min(average, most)]) {
      // An encoder shares the bits of a second among so many pictures, however many there are.
      const factor = framerate / average;
      const lowered = isHardware ? withoutOverflow(factor * bitrate, framerate) : factor * bitrate;
      const config: VideoEncoderConfig = {
        ...base,
        codec: codecString(codec, width, height, fps, bitrate),
        framerate,
        bitrateMode: 'variable',
        bitrate: Math.round(lowered),
      };
      if (!(await works(config))) continue;
      yield { codec, config, options: {}, bitrate: lowered / factor, power };
      break;
    }
  }
}

/**
 * The slider has the values of FFmpeg's `-crf`. Graphics cards need a little less quality
 * for the same size of the file, and AV1 and VP9 count in steps of a quarter. 0 is no
 * quality but lossless.
 */
export function quantizer(codec: VideoCodec, quality: number): number {
  if (codec === 'avc' || codec === 'hevc') return Math.min(quality + 5, 51);
  return Math.min(4 * quality, 255);
}

/**
 * Bits per second for encoders that know no quality. `measured` is what `encodings` got
 * from its `measure`. Without it the result only fits an average clip. The numbers come from
 * comparisons with x264 `-crf`.
 */
export function guessBitrate(
  codec: VideoCodec,
  quality: number,
  width: number,
  height: number,
  fps: number,
  measured: number | null,
): number {
  /** The quality on the scale of H.264. */
  const level = { avc: quality, hevc: quality - 3, av1: 24 + (quality - 30) * 0.6, vp9: 24 + (quality - 30) * 0.6 }[codec];
  const factor = { avc: 1, hevc: 0.65, av1: 0.5, vp9: 0.65 }[codec];
  const average =
    5.53e6 * factor * ((width * height) / 921_600) ** 0.9 * (fps / 30) ** 0.7 * 2 ** ((21 - level) / 4.5);
  const bitrate =
    measured === null ? average : 1.25 * (measured * 8 * fps * 2 ** ((23 - level) / 4.5)) ** 0.7 * average ** 0.3;
  return Math.min(Math.max(bitrate, LEAST_BITS), MOST_BITS);
}

/**
 * The highest bitrate up to this one that Chromium hands to Windows unchanged. It multiplies
 * the bitrate, and ten times of it as the upper limit, by the frame rate, and keeps only 32
 * bits of the result. The encoder could get an upper limit far below the bitrate.
 */
export function withoutOverflow(bitrate: number, fps: number): number {
  const limit = 2 ** 32 / Math.max(Math.floor(fps), 1);
  if (bitrate < limit && (10 * bitrate) % limit >= bitrate) return bitrate;
  return Math.round((Math.min(Math.floor((10 * bitrate) / limit), 9) * limit) / 10 - 1000);
}

/** Whether an encoder follows the quality of each picture. Some browsers only say so. */
async function keepsQuality(config: VideoEncoderConfig, codec: VideoCodec): Promise<boolean> {
  const [fine, coarse] = codec === 'avc' || codec === 'hevc' ? [20, 40] : [60, 180];
  const large = await test(config, { [codec]: { quantizer: fine } });
  if (large === null) return false;
  const small = await test(config, { [codec]: { quantizer: coarse } });
  return small !== null && large > 2 * small;
}

async function works(config: VideoEncoderConfig): Promise<boolean> {
  return (await test(config, {})) !== null;
}

/** Encodes four pictures. Returns the bytes, or `null` if anything is wrong. */
async function test(config: VideoEncoderConfig, options: VideoEncoderEncodeOptions): Promise<number | null> {
  try {
    if (!(await VideoEncoder.isConfigSupported(config)).supported) return null;
    const isSmall = config.hardwareAcceleration === 'prefer-software';
    const [width, height] = isSmall ? [SMALL_WIDTH, SMALL_HEIGHT] : [config.width, config.height];
    const sizes = await encodeFew({ ...config, width, height }, options, texture(width, height));
    return sizes.length === 4 ? sizes.reduce((sum, size) => sum + size) : null;
  } catch {
    return null;
  }
}

/** Four pictures with fine detail that moves. The size of flat ones would tell nothing. */
function* texture(width: number, height: number): Generator<VideoFrame> {
  const bytes = new Uint8Array((width * height * 3) / 2).fill(128);
  let noise = 1;
  for (let index = 0; index < 4; index++) {
    for (let y = 0, at = 0; y < height; y++) {
      for (let x = 0; x < width; x++) {
        noise = (Math.imul(noise, 1103515245) + 12345) & 0x7fffffff;
        bytes[at++] = 60 + ((x + index * 3) & 63) + ((y >> 1) & 31) + ((noise >> 16) % 24);
      }
    }
    yield new VideoFrame(bytes, {
      format: 'I420',
      codedWidth: width,
      codedHeight: height,
      timestamp: Math.round((index * 1e6) / 30),
      duration: Math.round(1e6 / 30),
    });
  }
}

/** Encodes pictures only to look at them. Closes them, and returns the bytes of each. */
export async function encodeFew(
  config: VideoEncoderConfig,
  options: VideoEncoderEncodeOptions,
  frames: Iterable<VideoFrame> | AsyncIterable<VideoFrame>,
): Promise<number[]> {
  const sizes: number[] = [];
  let stopWaiting = () => {};
  let encoder: VideoEncoder | null = null;
  try {
    const failed = new Promise<never>((_, reject) => {
      stopWaiting = patience(PATIENCE, () => reject(new EncoderFailure('It does not answer.')));
      const output = (chunk: EncodedVideoChunk, meta?: EncodedVideoChunkMetadata) => {
        // On some phones, sides that are no multiple of 16 are cut off, without an error.
        const { codedWidth = config.width, codedHeight = config.height } = meta?.decoderConfig ?? {};
        if (codedWidth < config.width || codedHeight < config.height) {
          reject(new EncoderFailure('It cuts off a part of the picture.'));
        }
        sizes.push(chunk.byteLength);
      };
      encoder = new VideoEncoder({ output, error: reject });
    });
    const work = async (encoder: VideoEncoder) => {
      encoder.configure(config);
      for await (const frame of frames) {
        try {
          encoder.encode(frame, options);
        } finally {
          frame.close();
        }
      }
      await encoder.flush();
    };
    await Promise.race([work(encoder!), failed]);
  } finally {
    stopWaiting();
    if (encoder!.state !== 'closed') encoder!.close();
  }
  return sizes;
}
