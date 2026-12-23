// Opens a clip and finds out what the app has to know about it. Runs in the worker.
import {
  BlobSource,
  EncodedPacketSink,
  Input,
  MATROSKA,
  MP4,
  MPEG_TS,
  QTFF,
  WEBM,
  type InputAudioTrack,
  type InputVideoTrack,
  type VideoSample,
} from 'mediabunny';
import { readShape, readUnknownSound } from './container.ts';
import type { Info, Rect } from './messages.ts';
import { Reading, type Source } from './reading.ts';

/** A clip that is open for decoding. */
export interface Clip {
  input: Input;
  source: Source;
  /** The first audio track, if the browser can decode it. */
  audio: InputAudioTrack | null;
  /** The file's time at which the clip starts. Everything else counts from there. */
  zero: number;
  /** How long an average picture lasts. */
  frame: number;
  draw: Draw;
  info: Info;
}

/** What to do with a stored picture before it is shown. */
interface Draw {
  width: number;
  height: number;
  crop: Rect | null;
  /** Clockwise, in degrees, and before the mirroring. */
  rotation: number;
  mirrored: boolean;
  /** There is something to do. */
  needed: boolean;
}

const DESKTOP = 'The ClipCrop app for Windows can.';
/** How many packets at the end are worth reading. As in `src/probe.rs`. */
const MOST_PACKETS = 3000;

/** Why the app cannot open a file, in words for the user. */
export class Refusal extends Error {}

export async function openClip(file: File): Promise<Clip> {
  const input = new Input({
    formats: [MP4, QTFF, MATROSKA, WEBM, MPEG_TS],
    source: new BlobSource(file),
  });
  try {
    return await describe(file, input);
  } catch (error) {
    input.dispose();
    throw error;
  }
}

async function describe(file: File, input: Input): Promise<Clip> {
  if (!(await input.canRead())) throw new Refusal(await nameFormat(file));
  const video = await chooseVideo(input);
  const format = await input.getFormat();
  const [sound] = await input.getAudioTracks();
  const unknown = format === MPEG_TS ? await readUnknownSound(file) : null;
  const audio = sound && !unknown && (await sound.canDecode()) ? sound : null;

  const matrix = await video.getTransformationMatrix();
  if (Math.min(Math.abs(matrix[0]), Math.abs(matrix[1])) > 0.01) {
    throw new Refusal('it is rotated by an angle that is not a quarter turn.');
  }
  const storedWidth = await video.getCodedWidth();
  const storedHeight = await video.getCodedHeight();
  const colour = await video.getColorSpace();
  const hasMatrix = colour.matrix != null;
  if (!hasMatrix && storedWidth < 1280 && storedHeight < 577) {
    // Players take BT.601 for a picture of this size, but Mediabunny takes BT.709. It
    // hands out the object that it uses itself.
    const config = await video.getDecoderConfig();
    if (config) config.colorSpace = { ...config.colorSpace, matrix: 'smpte170m' };
  }

  const packets = new EncodedPacketSink(video);
  const starts = [await input.getFirstTimestamp()];
  for await (const packet of packets.packets(undefined, undefined, { metadataOnly: true })) {
    starts.push(packet.timestamp);
    // Enough for files that store pictures in another order.
    if (starts.length > 20) break;
  }
  // The sound of an MP4 or Matroska file may start before 0, but only with the silence
  // that its encoder added.
  const zero = format === MPEG_TS ? Math.min(...starts) : Math.max(starts[0]!, 0);

  // Only decoding tells what the browser really shows first, and how large that is.
  const source: Source = { video, isSoftware: false };
  const first = await firstPictures(source, zero, starts);
  if (!first) throw new Refusal('it has no picture that this browser can decode.');
  const width = first.width;
  const height = first.height;

  let { crop, ratio } = await readShape(file, video.id, width, height);
  ratio ??= (await video.getSquarePixelWidth()) / storedWidth / ((await video.getSquarePixelHeight()) / storedHeight);
  const squarePixels = Math.abs(ratio - 1) < 1e-6;
  const [croppedWidth, croppedHeight] = crop ? [crop.w, crop.h] : [width, height];
  let shownWidth = croppedWidth;
  let shownHeight = croppedHeight;
  // Stretch the short side, so that no detail is lost.
  if (!squarePixels && ratio > 1) shownWidth = nearestEven(croppedWidth * ratio);
  else if (!squarePixels) shownHeight = nearestEven(croppedHeight / ratio);
  const rotation = await video.getRotation();
  if (rotation % 180 !== 0) [shownWidth, shownHeight] = [shownHeight, shownWidth];
  const mirrored = await video.getFlip();
  const rotated = rotation !== 0 || mirrored;
  const alpha = await video.canBeTransparent();
  const hdr = await video.hasHighDynamicRange();

  const rates = await video.computeFrameRateMetrics();
  let fps = rates.underlyingFrameRate ?? rates.averageFrameRate;
  const end = await lastPictures(packets, zero);
  // One picture has no rate. Then Mediabunny returns the unit of the file's clock.
  if (first.second === null || !(fps > 0 && Number.isFinite(fps))) fps = 25;
  const frame = 1 / fps;
  const soundEnd = audio ? (await audio.computeDuration()) - zero : 0;
  let duration = end
    ? Math.max(end.last + (end.length || frame), soundEnd)
    : (await video.computeDuration()) - zero;
  duration = Math.max(duration, soundEnd);
  if (!(duration > 0)) throw new Refusal('it does not say how long it is.');
  const lastFrame = Math.max(end?.last ?? duration - frame, first.time);

  return {
    input,
    source,
    audio,
    zero,
    frame,
    draw: {
      width: shownWidth,
      height: shownHeight,
      crop,
      rotation,
      mirrored,
      // Only a canvas turns HDR into colours that a normal screen can show.
      needed: crop !== null || !squarePixels || rotated || alpha || hdr,
    },
    info: {
      videoIndex: (await input.getVideoTracks()).indexOf(video),
      width: shownWidth,
      height: shownHeight,
      storedWidth: width,
      storedHeight: height,
      crop,
      squarePixels,
      rotated,
      hdr,
      alpha,
      hasMatrix,
      hasPrimaries: colour.primaries != null,
      fps,
      duration,
      firstFrame: first.time,
      secondFrame: first.second ?? first.time + frame,
      lastFrame,
      nextToLastFrame: end ? end.previous : lastFrame - frame > first.time - 0.4 * frame ? lastFrame - frame : null,
      sound: audio && { rate: await audio.getSampleRate(), channels: await audio.getNumberOfChannels() },
      silent: unknown ?? (sound && !audio ? await nameCodec(sound) : null),
    },
  };
}

/** The first video track that is not cover art. */
async function chooseVideo(input: Input): Promise<InputVideoTrack> {
  const tracks = await input.getVideoTracks();
  for (const track of tracks) {
    const codec = await track.getCodec();
    const id = await track.getInternalCodecId();
    if (codec === null && (id === 'jpeg' || id === 'V_MJPEG') && tracks.length > 1) continue;
    if (await track.canDecode()) return track;
    const name = await nameCodec(track);
    throw new Refusal(
      codec === 'hevc'
        ? 'this browser cannot play HEVC video on this PC. Chrome and Edge need a graphics card that decodes it.'
        : `browsers cannot play its ${name} video. ${DESKTOP}`,
    );
  }
  throw new Refusal('it has no video that a browser can play.');
}

/**
 * When the first two pictures are shown and how large they are. `starts` has the times of
 * the first packets. Also finds out whether the graphics card can decode the clip.
 */
async function firstPictures(
  source: Source,
  zero: number,
  starts: number[],
): Promise<{ time: number; second: number | null; width: number; height: number } | null> {
  const reading = new Reading(source, zero);
  let first: { time: number; second: number | null; width: number; height: number } | null = null;
  for await (const sample of reading.samples()) {
    const time = sample.timestamp - zero;
    const { width, height } = sample.visibleRect;
    sample.close();
    if (isHidden(time)) continue;
    if (first) {
      first.second = time;
      break;
    }
    first = { time: Math.max(time, 0), second: null, width, height };
  }
  if (reading.hasSkipped && first) {
    // The second one can be far away then, although the first one does not stay so long.
    const { time } = first;
    const later = starts.map((start) => start - zero).filter((start) => start > time + 0.0005);
    if (later.length > 0) first.second = Math.min(...later);
  }
  source.isSoftware = reading.isSoftware && !reading.hasSkipped;
  return first;
}

/** Cutting a file without encoding leaves pictures before the start. Players skip them. */
export function isHidden(time: number): boolean {
  return time < -0.0005;
}

/** When the last two pictures are shown and how long the last one lasts, 0 if unknown. */
async function lastPictures(
  packets: EncodedPacketSink,
  zero: number,
): Promise<{ last: number; length: number; previous: number | null } | null> {
  const options = { metadataOnly: true };
  const from = async (time: number) => {
    const key = await packets.getKeyPacket(time, options);
    if (!key) return null;
    const found: { time: number; length: number }[] = [];
    for await (const packet of packets.packets(key, undefined, options)) {
      found.push({ time: packet.timestamp - zero, length: packet.duration });
      if (found.length >= MOST_PACKETS) return null;
    }
    return found.filter(({ time }) => !isHidden(time)).sort((a, b) => a.time - b.time);
  };
  let found = await from(Infinity);
  const last = found?.at(-1);
  if (!found || !last) return null;
  if (found.length === 1) {
    // The last picture is a keyframe.
    found = (await from(last.time + zero - 0.0005)) ?? found;
  }
  const earlier = found.filter(({ time }) => time < last.time - 0.0005);
  return { last: last.time, length: last.length, previous: earlier.at(-1)?.time ?? null };
}

function nearestEven(value: number): number {
  return Math.round(value / 2) * 2;
}

/**
 * The picture as it is to be shown. Closes the sample. One that needs no change stays
 * as the decoder made it, which is the fastest.
 */
export class Painter {
  readonly #draw: Draw;
  #context: OffscreenCanvasRenderingContext2D | null = null;

  constructor(clip: Clip) {
    this.#draw = clip.draw;
  }

  paint(sample: VideoSample): VideoFrame {
    const stored = sample.toVideoFrame();
    const timestamp = stored.timestamp;
    const { width, height } = sample.visibleRect;
    sample.close();
    const { needed, crop, rotation, mirrored, ...shown } = this.#draw;
    if (!needed) return stored;

    this.#context ??= new OffscreenCanvas(shown.width, shown.height).getContext('2d', { alpha: false })!;
    const context = this.#context;
    // Transparent parts are black, as on the desktop.
    context.resetTransform();
    context.fillStyle = 'black';
    context.fillRect(0, 0, shown.width, shown.height);
    context.translate(shown.width / 2, shown.height / 2);
    if (mirrored) context.scale(-1, 1);
    context.rotate((rotation * Math.PI) / 180);
    const area = crop ?? { x: 0, y: 0, w: width, h: height };
    // A canvas measures a frame in square pixels.
    const [right, down] = [stored.displayWidth / width, stored.displayHeight / height];
    const [w, h] = rotation % 180 === 0 ? [shown.width, shown.height] : [shown.height, shown.width];
    context.drawImage(stored, area.x * right, area.y * down, area.w * right, area.h * down, -w / 2, -h / 2, w, h);
    stored.close();
    return new VideoFrame(context.canvas, { timestamp });
  }
}

// Names for messages

async function nameCodec(track: InputVideoTrack | InputAudioTrack): Promise<string> {
  const names: Record<string, string> = {
    ac3: 'AC-3',
    alac: 'ALAC',
    dts: 'DTS',
    eac3: 'E-AC-3',
    ffv1: 'FFV1',
    hevc: 'HEVC',
    jpeg: 'Motion JPEG',
    mp4v: 'MPEG-4 Part 2',
    prores: 'ProRes',
    truehd: 'TrueHD',
    v_ffv1: 'FFV1',
    v_mjpeg: 'Motion JPEG',
    v_mpeg1: 'MPEG-1',
    v_mpeg2: 'MPEG-2',
    'v_mpeg4/iso/asp': 'MPEG-4 Part 2',
  };
  const codec = (await track.getCodec()) ?? (await track.getInternalCodecId());
  if (typeof codec !== 'string') return 'unknown';
  return names[codec.toLowerCase()] ?? codec.trim().toUpperCase();
}

/** Names the format of a file that Mediabunny does not read. */
async function nameFormat(file: Blob): Promise<string> {
  const bytes = new Uint8Array(await file.slice(0, 16).arrayBuffer());
  const text = String.fromCharCode(...bytes);
  const starts = (...wanted: number[]) => wanted.every((byte, index) => bytes[index] === byte);
  let name: string | null = null;
  if (text.startsWith('RIFF') && text.slice(8, 11) === 'AVI') name = 'AVI';
  else if (text.startsWith('FLV')) name = 'FLV';
  else if (text.startsWith('GIF8')) name = 'GIF';
  else if (text.startsWith('OggS')) name = 'OGV';
  else if (starts(0x30, 0x26, 0xb2, 0x75)) name = 'WMV';
  else if (starts(0, 0, 1, 0xba) || starts(0, 0, 1, 0xb3)) name = 'MPG';
  return name
    ? `ClipCrop cannot open ${name} files in a browser. ${DESKTOP}`
    : 'it is not a video, or not one that a browser can open.';
}
