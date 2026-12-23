// Decodes a clip's pictures in order and gets over trouble on the way. Runs in the
// worker.
import { EncodedPacketSink, VideoSampleSink, type InputVideoTrack, type VideoSample } from 'mediabunny';

/** Less than the distance of two pictures, more than any rounding. */
export const A_LITTLE = 1e-4;

/** The video track and how to decode it. */
export interface Source {
  video: InputVideoTrack;
  /**
   * The graphics card cannot decode it although the browser says so, as with
   * interlaced video in transport streams.
   */
  isSoftware: boolean;
}

/** Whether the decoder failed, and not the reading of the file. */
export function isDecodingError(error: unknown): boolean {
  // The names stand for damage, a damaged keyframe, and a video that the decoder does
  // not support, which can turn out late.
  const names = ['EncodingError', 'DataError', 'OperationError', 'NotSupportedError'];
  return error instanceof DOMException && names.includes(error.name);
}

export class Reading {
  /** The software decoder took over. */
  isSoftware: boolean;
  /** Something was damaged and left out. */
  hasSkipped = false;
  readonly #video: InputVideoTrack;
  readonly #needsSoftware: boolean;
  readonly #from: number;
  #samples: AsyncGenerator<VideoSample, void, unknown> | null = null;
  #isClosed = false;

  /** Begins with the picture that is on the screen at a time in the file. */
  constructor(source: Source, from: number) {
    this.#video = source.video;
    this.isSoftware = this.#needsSoftware = source.isSoftware;
    this.#from = from;
  }

  get isClosed(): boolean {
    return this.#isClosed;
  }

  /** Closes the decoder at once, even while it works. */
  close(): void {
    this.#isClosed = true;
    void this.#samples?.return();
  }

  async *samples(): AsyncGenerator<VideoSample, void, unknown> {
    /** The last picture that came out. */
    let last = -Infinity;
    let firstError: unknown = null;
    /** How often it failed since then. */
    let failures = 0;
    for (let next: number | null = this.#from; next !== null && !this.#isClosed; ) {
      const options = this.isSoftware ? ({ hardwareAcceleration: 'prefer-software' } as const) : {};
      this.#samples = new VideoSampleSink(this.#video, options).samples(next);
      try {
        for (;;) {
          const { value, done } = await this.#samples.next();
          if (done || !value) return;
          if (value.timestamp <= last) {
            // Decoding began again before this one.
            value.close();
            continue;
          }
          last = value.timestamp;
          failures = 0;
          yield value;
        }
      } catch (error) {
        if (this.#isClosed) return;
        // Browsers take decoders away from pages in the background.
        const isTaken = error instanceof DOMException && error.name === 'QuotaExceededError';
        if (!isTaken && !isDecodingError(error)) throw error;
        failures++;
        next = Math.max(last, next);
        if (isTaken) {
          if (failures > 1) throw error;
          continue;
        }
        firstError ??= error;
        if (failures === 1 && !this.isSoftware) {
          // Without a software decoder, as for HEVC, the graphics card gets a second try.
          this.isSoftware = await this.#hasSoftware();
          continue;
        }
        // It is damaged, so go on at the next keyframe.
        this.hasSkipped = true;
        const packets = new EncodedPacketSink(this.#video);
        const packet = await packets.getPacket(next, { verifyKeyPackets: true });
        const key = packet && (await packets.getNextKeyPacket(packet, { verifyKeyPackets: true }));
        if (!key && last === -Infinity) throw firstError;
        next = key && key.timestamp;
        failures = 0;
        // It was not the fault of the graphics card, which is faster.
        this.isSoftware = this.#needsSoftware;
      } finally {
        // Also when nobody wants more pictures. A graphics card has few decoders.
        void this.#samples.return();
      }
    }
  }

  async #hasSoftware(): Promise<boolean> {
    const config = await this.#video.getDecoderConfig();
    if (!config) return false;
    const { supported } = await VideoDecoder.isConfigSupported({ ...config, hardwareAcceleration: 'prefer-software' });
    return supported === true;
  }

  /** The last picture before a time that can be decoded, however much is damaged. */
  static async lastBefore(source: Source, time: number): Promise<VideoSample | null> {
    const packets = new EncodedPacketSink(source.video);
    for (let limit = time; ; ) {
      const key = await packets.getKeyPacket(limit - A_LITTLE, { verifyKeyPackets: true });
      if (!key) return null;
      let last: VideoSample | null = null;
      try {
        const options = source.isSoftware ? ({ hardwareAcceleration: 'prefer-software' } as const) : {};
        for await (const sample of new VideoSampleSink(source.video, options).samples(key.timestamp, time - A_LITTLE)) {
          last?.close();
          last = sample;
        }
      } catch (error) {
        if (!isDecodingError(error)) {
          last?.close();
          throw error;
        }
      }
      if (last) return last;
      limit = key.timestamp;
    }
  }
}
