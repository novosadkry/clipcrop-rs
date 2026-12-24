// Encodes the pictures of an export. Runs in the export worker.
import { EncodedPacket, EncodedVideoPacketSource, type VideoCodec } from 'mediabunny';
import type { Showing } from './cut.ts';
import { patience } from './patience.ts';
import { COLOURS } from './render.ts';

/** How many pictures wait for the encoder. More would only take memory. */
const MOST_WAITING = 4;
/** Seconds without any result. Some encoders neither go on nor fail. */
const PATIENCE = 20;

/** The encoder itself failed, so another one may do better. */
export class EncoderFailure extends Error {}

/** How to encode. */
export interface Encoding {
  codec: VideoCodec;
  config: VideoEncoderConfig;
  /** For every picture. */
  options: VideoEncoderEncodeOptions;
  /** Bits per second of the export, unless the encoder follows a quality. */
  bitrate: number | null;
  /** By which power of the excess to lower it if the file gets too large. */
  power: number;
}

export class PictureEncoder {
  /** Belongs into the output. */
  readonly source: EncodedVideoPacketSource;
  readonly #options: VideoEncoderEncodeOptions;
  readonly #encoder: VideoEncoder;
  /** The exact times by those of the browser, which counts whole microseconds. */
  readonly #showings = new Map<number, Showing>();
  /** The end of the last picture, in seconds. */
  #end = 0;
  /** A packet that waits for the next one, because the last one is special. */
  #held: { packet: EncodedPacket; meta: EncodedVideoChunkMetadata | undefined } | null = null;
  #adding: Promise<void> = Promise.resolve();
  #error: unknown = null;
  #wake: () => void = () => {};

  constructor({ codec, config, options }: Encoding) {
    this.source = new EncodedVideoPacketSource(codec);
    this.#options = options;
    this.#encoder = new VideoEncoder({
      output: (chunk, meta) => this.#receive(chunk, meta),
      error: (error) => this.#fail(new EncoderFailure(error.message)),
    });
    this.#encoder.addEventListener('dequeue', () => this.#wake());
    this.#encoder.configure(config);
  }

  /** Closes the frame. Returns when there is room for the next one. */
  async encode(frame: VideoFrame, showing: Showing, isKey: boolean): Promise<void> {
    try {
      this.#check();
      this.#showings.set(frame.timestamp, showing);
      this.#end = showing.time + showing.duration;
      this.#encoder.encode(frame, { ...this.#options, keyFrame: isKey });
    } finally {
      frame.close();
    }
    await this.#wait(() => this.#encoder.encodeQueueSize <= MOST_WAITING);
    await this.#adding;
    this.#check();
  }

  async finish(): Promise<void> {
    this.#check();
    let isFlushed = false;
    const flushed = () => {
      isFlushed = true;
      this.#wake();
    };
    // An error also arrives where all errors do.
    this.#encoder.flush().then(flushed, flushed);
    await this.#wait(() => isFlushed);
    if (this.#showings.size > 0) this.#fail(new EncoderFailure('It left out pictures.'));
    this.#check();
    this.close();
    if (this.#held) {
      // Players add up lengths in the order of the file. If the encoder changed the order,
      // the last packet is not the last picture, but it has to reach the end too.
      const { packet, meta } = this.#held;
      this.#add(packet.clone({ duration: this.#end - packet.timestamp }), meta);
    }
    await this.#adding;
    this.#check();
    this.source.close();
  }

  close(): void {
    if (this.#encoder.state !== 'closed') this.#encoder.close();
  }

  /** Waits until something is true, as long as the encoder still does something. */
  async #wait(isDone: () => boolean): Promise<void> {
    while (this.#error === null && !isDone()) {
      const isAlive = await new Promise<boolean>((resolve) => {
        const stopWaiting = patience(PATIENCE, () => resolve(false));
        this.#wake = () => {
          stopWaiting();
          resolve(true);
        };
      });
      if (!isAlive) this.#fail(new EncoderFailure('It does not answer.'));
    }
    this.#check();
  }

  #receive(chunk: EncodedVideoChunk, meta: EncodedVideoChunkMetadata | undefined): void {
    this.#wake();
    const showing = this.#showings.get(chunk.timestamp);
    if (!showing) return this.#fail(new EncoderFailure('It mixed up the times of the pictures.'));
    this.#showings.delete(chunk.timestamp);
    // Not every encoder says which colours it was given.
    if (meta?.decoderConfig) meta.decoderConfig.colorSpace = COLOURS;
    if (this.#held) this.#add(this.#held.packet, this.#held.meta);
    const { time: timestamp, duration } = showing;
    const packet = EncodedPacket.fromEncodedChunk(chunk);
    nameColours(packet.data);
    this.#held = { packet: packet.clone({ timestamp, duration }), meta };
  }

  #add(packet: EncodedPacket, meta: EncodedVideoChunkMetadata | undefined): void {
    this.#adding = this.source.add(packet, meta).catch((error: unknown) => this.#fail(error));
  }

  #fail(error: unknown): void {
    this.#error ??= error;
    this.#wake();
  }

  #check(): void {
    if (this.#error !== null) throw this.#error;
  }
}

/**
 * Keyframes of VP9 name the colours too, and Firefox says "unknown" there. Players believe
 * that more than the file. Does nothing to other packets.
 */
export function nameColours(data: Uint8Array): void {
  const isKeyframe = (data[0]! & 0b1111_1100) === 0b1000_0000;
  const isVp9 = isKeyframe && data[1] === 0x49 && data[2] === 0x83 && data[3] === 0x42;
  const [unknown, bt709] = [0, 2];
  if (isVp9 && data[4]! >> 5 === unknown) data[4]! |= bt709 << 5;
}
