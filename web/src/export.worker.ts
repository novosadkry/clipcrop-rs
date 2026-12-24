// Makes one export: decodes, crops and scales, encodes, and writes the file into the
// browser's private storage. The page starts one worker for each export and stops it to
// cancel, so nothing here cleans up after that.
import './inline.ts';
import {
  EncodedPacketSink,
  MkvOutputFormat,
  Mp4OutputFormat,
  Output,
  StreamTarget,
  WebMOutputFormat,
  type StreamTargetChunk,
  type VideoSample,
} from 'mediabunny';
import { isHidden, openClip, Painter, type Clip } from './clip.ts';
import { Cut, type Showing } from './cut.ts';
import { EncoderFailure, PictureEncoder, type Encoding } from './encoder.ts';
import { indexForFront } from './front.ts';
import { Colours, GifWriter, showAt } from './gif.ts';
import type { ExportReply, ExportRequest, Order } from './messages.ts';
import { checkBrowser, encodeFew, encodings, refuse, tryEncoders } from './quality.ts';
import { Reading } from './reading.ts';
import { Renderer } from './render.ts';
import { Soundtrack } from './soundtrack.ts';
import { folder } from './storage.ts';

/** The types of a worker and of a page cannot be used together. */
const scope = self as unknown as {
  postMessage(message: ExportReply): void;
  onmessage: (event: MessageEvent<ExportRequest>) => void;
};

/**
 * The unit of time in an MP4, as a part of a second. All usual frame rates are whole
 * numbers of it, also 29.97 and the like.
 */
const TIMESCALE = 360_000;
/** How far the sound is encoded ahead of the pictures, in seconds. */
const AHEAD = 1;
/** Seconds between two keyframes. Players can only jump to these quickly. */
const KEY_DISTANCE = 4;
/** Milliseconds between two reports. */
const REPORT = 100;
/** From which fraction on the size of the whole file can be told. */
const FIRST_ESTIMATE = 0.05;

const NO_VIDEO = 'The selected part of the clip has no video.';
const DAMAGED = 'A part of the clip is damaged, so some pictures are missing.';
const NEXT_ENCODER = 'The encoder stopped working. This is another try with a different one.';

type Done = Extract<ExportReply, { type: 'done' }>;

scope.onmessage = ({ data }) => {
  const work = data.type === 'try' ? tryEncoders().then((pairs) => ({ type: 'works' as const, pairs })) : run(data);
  work.then(
    (reply) => scope.postMessage(reply),
    (error: unknown) => scope.postMessage({ type: 'failed', error: explain(error) }),
  );
};

/** What went wrong, for the user. */
function explain(error: unknown): string {
  if (error instanceof EncoderFailure) return `The encoder stopped working. ${error.message}`;
  const name = error instanceof DOMException ? error.name : '';
  if (name === 'QuotaExceededError') {
    return (
      'There is not enough room for the file. Make the export smaller or free some space on the disk. ' +
      'A private window has little room, so use a normal one.'
    );
  }
  return error instanceof Error ? error.message : String(error);
}

async function run({ order, file, name }: Extract<ExportRequest, { type: 'export' }>): Promise<Done> {
  const stored = await (await folder()).getFileHandle(name, { create: true });
  const handle = await stored.createSyncAccessHandle();
  try {
    return await tryAll(new Export(await openClip(file), order, handle));
  } catch (error) {
    // Mediabunny only says that the reading failed.
    await file.slice(0, 1).arrayBuffer().catch(() => {
      throw new Error('The clip cannot be read any more. Was it moved or changed?');
    });
    throw error;
  } finally {
    handle.close();
  }
}

/** Begins again with another encoder if one fails, which can happen late. */
async function tryAll(work: Export): Promise<Done> {
  if (work.order.container === 'gif') return work.writeGif();
  checkBrowser(work.order.codec);
  let failure: EncoderFailure | null = null;
  const average = await work.averageRate();
  for await (const encoding of encodings(work.order, work.fps, average, () => work.measure())) {
    try {
      return await work.write(encoding);
    } catch (error) {
      if (!(error instanceof EncoderFailure)) throw error;
      failure = error;
      work.notice = NEXT_ENCODER;
    }
  }
  throw failure ?? refuse(work.order);
}

class Export {
  readonly order: Order;
  /** Pictures per second. Some clips leave many out, and `averageRate` counts them. */
  readonly fps: number;
  readonly #clip: Clip;
  readonly #handle: FileSystemSyncAccessHandle;
  readonly #painter: Painter;
  readonly #renderer: Renderer;
  /** What the user should know while it runs. */
  notice: string | null = null;
  /** Whether the file and its copy may not fit. */
  #warning: string | null = null;
  /** The page's time of the first and the next report. */
  #started = 0;
  #nextReport = 0;
  /** At which fraction to look for room again. */
  #nextEstimate = FIRST_ESTIMATE;

  constructor(clip: Clip, order: Order, handle: FileSystemSyncAccessHandle) {
    this.order = order;
    this.fps = order.fps ?? clip.info.fps;
    this.#clip = clip;
    this.#handle = handle;
    const isGif = order.container === 'gif';
    this.#painter = new Painter(clip, isGif);
    this.#renderer = new Renderer(order.crop, order.width, order.height, isGif);
  }

  async write(encoding: Encoding): Promise<Done> {
    const { order } = this;
    const { container } = order;
    this.#begin();
    const target = new StreamTarget(
      new WritableStream<StreamTargetChunk>({ write: ({ data, position }) => this.#save(data, position) }),
    );
    let front: Done['front'] = null;
    let head = 0;
    const format =
      container === 'mp4'
        ? new Mp4OutputFormat({
            fastStart: false,
            onFtyp: (data) => (head = data.byteLength),
            onMoov: (data, tail) => (front = { head, tail, index: indexForFront(data) }),
          })
        : new (container === 'webm' ? WebMOutputFormat : MkvOutputFormat)();
    const output = new Output({ format, target });
    output.setMetadataTags({ creationTime: null });
    const encoder = new PictureEncoder(encoding);
    const { bitrate, config } = encoding;
    // Some encoders share the bits by the lengths of the pictures. Then those before a pause
    // would get far too few. The file has the true lengths.
    const duration = bitrate === null ? null : 1 / config.framerate!;
    output.addVideoTrack(encoder.source, container === 'mp4' ? { frameRate: TIMESCALE } : {});

    const { cut, reading } = this.#open(order.start, order.end);
    if (order.bitrate !== null) this.#checkSpace((order.bitrate / 8) * cut.length);
    let sound: Soundtrack | null = null;
    let frames = 0;
    let nextKey = 0;
    try {
      for await (const showing of this.#pictures(cut, reading)) {
        const frame = this.#renderer.take({ ...showing, duration: duration ?? showing.duration });
        if (frames === 0) {
          // Only now it is known where in the clip the export begins.
          if (order.sound && this.#clip.audio) {
            sound = await Soundtrack.create(this.#clip, order, cut.start, cut.length);
            output.addAudioTrack(sound.source);
          }
          await output.start();
        }
        await sound?.encode(showing.time + AHEAD);
        const isKey = showing.time >= nextKey;
        if (isKey) nextKey = showing.time + KEY_DISTANCE;
        await encoder.encode(frame, showing, isKey);
        frames++;

        const fraction = (showing.time + showing.duration) / cut.length;
        this.#report(frames, fraction, fraction, cut);
      }
      if (frames === 0) throw new Error(NO_VIDEO);
      await encoder.finish();
      await sound?.finish();
      await output.finalize();
    } finally {
      encoder.close();
    }
    return { type: 'done', front, bitrate, power: encoding.power, warning: reading.hasSkipped ? DAMAGED : null };
  }

  /** Reads the clip twice, because one palette has to fit all pictures. */
  async writeGif(): Promise<Done> {
    const { width, height, start, end } = this.order;
    this.#begin();
    const pixels = new Uint32Array(width * height);
    let isDamaged = false;
    let length = 0;
    /** Goes through all pictures. */
    const read = async (isWriting: boolean, use: (time: number) => void) => {
      const { cut, reading } = this.#open(start, end);
      let frames = 0;
      let last = -Infinity;
      for await (const { time, duration } of this.#pictures(cut, reading)) {
        length = time + duration;
        const fraction = length / cut.length;
        // Some follow faster than a GIF can show them, although the average rate is low.
        const at = showAt(time, length, last);
        if (at !== null) {
          this.#renderer.read(new Uint8Array(pixels.buffer));
          use(at);
          last = at;
          frames++;
        }
        this.#report(frames, (isWriting ? 0.5 : 0) + fraction / 2, isWriting ? fraction : 0, cut);
      }
      if (frames === 0) throw new Error(NO_VIDEO);
      isDamaged ||= reading.hasSkipped;
    };

    const colours = new Colours();
    await read(false, () => colours.add(pixels));
    let size = 0;
    const writer = new GifWriter(width, height, colours.palette(), (bytes) => {
      this.#save(bytes, size);
      size += bytes.byteLength;
    });
    await read(true, (time) => writer.add(pixels, time));
    writer.finish(length);
    return { type: 'done', front: null, bitrate: null, power: 1, warning: isDamaged ? DAMAGED : null };
  }

  /** With a target size it matters how many pictures share the bits. */
  async averageRate(): Promise<number> {
    const { start, end, fps, bitrate } = this.order;
    if (fps !== null || bitrate === null) return this.fps;
    const { cut } = this.#open(start, end);
    const { zero, source } = this.#clip;
    const packets = new EncodedPacketSink(source.video);
    const first = await packets.getKeyPacket(cut.from + zero, { metadataOnly: true });
    let count = 0;
    for await (const { timestamp } of packets.packets(first ?? undefined, undefined, { metadataOnly: true })) {
      const time = timestamp - zero;
      // Files can store pictures in another order, so the first one after the end is not the
      // last of the selection.
      if (time >= cut.to + 1) break;
      if (time >= cut.from && time < cut.to) count++;
    }
    return Math.max(count / cut.length, 1);
  }

  /**
   * The bytes of an average picture if the encoder may use as many as it likes. Tells how
   * much the clip needs. Looks at three places.
   */
  async measure(): Promise<number | null> {
    const { order, fps } = this;
    const { width, height, start, end } = order;
    const length = 12 / fps;
    const config: VideoEncoderConfig = {
      codec: 'avc1.640034',
      width,
      height,
      framerate: fps,
      hardwareAcceleration: 'prefer-software',
      latencyMode: 'quality',
    };
    const means: number[] = [];
    for (const part of [0, 0.5, 1]) {
      const from = start + part * Math.max(end - start - length, 0);
      const { cut, reading } = this.#open(from, Math.min(from + length, end));
      const sizes = await encodeFew(config, {}, this.#frames(cut, reading)).catch(() => null);
      // It would go on beside the export.
      reading.close();
      // The next one would take as long.
      if (!sizes) break;
      // The first ones are larger, and count little in a whole clip.
      const usual = sizes.length > 4 ? sizes.slice(4) : sizes;
      if (usual.length > 0) means.push(usual.reduce((sum, size) => sum + size) / usual.length);
    }
    return means.length > 0 ? means.reduce((sum, mean) => sum + mean) / means.length : null;
  }

  /** Gets ready to read a part of the clip. */
  #open(start: number, end: number): { cut: Cut; reading: Reading } {
    const cut = new Cut(start, end, this.#clip.info.fps, this.order.fps);
    return { cut, reading: new Reading(this.#clip.source, cut.from + this.#clip.zero) };
  }

  /** Draws the pictures, one after the other. The renderer has each one until the next. */
  async *#pictures(cut: Cut, reading: Reading): AsyncGenerator<Showing> {
    for await (const { sample, showings } of choose(this.#clip, cut, reading)) {
      if (showings.length === 0 || reading.isClosed) {
        sample.close();
        continue;
      }
      const picture = await this.#painter.paint(sample);
      this.#renderer.draw(picture);
      picture.close();
      yield* showings;
    }
  }

  /** The same for an encoder. The caller closes them. */
  async *#frames(cut: Cut, reading: Reading): AsyncGenerator<VideoFrame> {
    for await (const showing of this.#pictures(cut, reading)) yield this.#renderer.take(showing);
  }

  /** Begins the file, again if another encoder failed. */
  #begin(): void {
    this.#handle.truncate(0);
    this.#started = performance.now();
    this.#nextReport = 0;
    this.#nextEstimate = FIRST_ESTIMATE;
  }

  #save(data: Uint8Array<ArrayBuffer>, position: number): void {
    if (this.#handle.write(data, { at: position }) !== data.byteLength) {
      throw new DOMException('Only a part was written.', 'QuotaExceededError');
    }
  }

  /** `fraction` tells how much of all work is done, and `written` how much of the file. */
  #report(frames: number, fraction: number, written: number, { length }: Cut): void {
    if (written >= this.#nextEstimate) {
      this.#checkSpace(this.#handle.getSize() / written);
      this.#nextEstimate *= 2;
    }
    const now = performance.now();
    if (now < this.#nextReport) return;
    this.#nextReport = now + REPORT;
    const speed = (fraction * length * 1000) / (now - this.#started);
    scope.postMessage({ type: 'progress', progress: { frames, fraction, speed, warning: this.#warning ?? this.notice } });
  }

  /** Warns if a file of this size does not fit twice, because the download is a copy. */
  #checkSpace(bytes: number): void {
    const size = this.#handle.getSize();
    const needed = Math.max(Math.round(2 * bytes), size);
    let fits = false;
    try {
      // Browsers do not tell how much room there is, but this fails. Chromium 153 does
      // not even tell that, and leaves the file as it is.
      this.#handle.truncate(needed);
      fits = this.#handle.getSize() === needed;
    } catch {
      // It does not fit.
    }
    this.#handle.truncate(size);
    this.#warning = fits
      ? null
      : `There may not be enough room for the file. The export needs about ${(needed / 1e9).toFixed(1)} GB.`;
  }
}

/** The pictures of an export, one after the other. The caller closes them. */
async function* choose(
  { zero, frame }: Clip,
  cut: Cut,
  reading: Reading,
): AsyncGenerator<{ sample: VideoSample; showings: Showing[] }> {
  /** The last one that came, because it lasts until the next one. */
  let sample: VideoSample | null = null;
  let time = 0;
  try {
    for await (const next of reading.samples()) {
      const nextTime = next.timestamp - zero;
      if (isHidden(nextTime)) {
        next.close();
        continue;
      }
      const isEnd = nextTime >= cut.to;
      const last = sample;
      const lastTime = time;
      [sample, time] = [next, nextTime];
      if (last) {
        // One from before the selection only counts if nothing new comes in it.
        if (lastTime >= cut.from || isEnd) yield { sample: last, showings: cut.add(lastTime, nextTime, isEnd) };
        else last.close();
      }
      if (isEnd) return;
    }
    if (!sample) return;
    const last = sample;
    sample = null;
    // The last picture stays if the selection begins after it.
    const end = time < cut.from ? Infinity : time + (last.duration || frame);
    yield { sample: last, showings: cut.add(time, end, true) };
  } finally {
    sample?.close();
  }
}
