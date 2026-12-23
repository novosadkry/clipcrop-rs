// Decodes pictures in order, from anywhere in the clip. Runs in the worker.
import { EncodedPacketSink, type VideoSample } from 'mediabunny';
import { isHidden, Painter, type Clip } from './clip.ts';
import type { Start } from './messages.ts';
import { A_LITTLE, Reading } from './reading.ts';
import { tolerance } from './timeline.ts';

export interface Receiver {
  picture(time: number, frame: VideoFrame): void;
  ended(): void;
  failed(error: unknown): void;
}

export class PictureStream {
  readonly #clip: Clip;
  readonly #painter: Painter;
  readonly #receiver: Receiver;
  #reading: Reading | null = null;
  /** How many pictures the page still has room for. */
  #room: number;
  #wake: (() => void) | null = null;
  #closed = false;

  constructor(clip: Clip, start: Start, room: number, receiver: Receiver) {
    this.#clip = clip;
    this.#painter = new Painter(clip);
    this.#room = room;
    this.#receiver = receiver;
    this.#run(start).catch((error: unknown) => {
      if (!this.#closed) receiver.failed(error);
    });
  }

  more(count: number): void {
    this.#room += count;
    this.#wake?.();
  }

  close(): void {
    this.#closed = true;
    this.#wake?.();
    this.#reading?.close();
  }

  async #run(start: Start): Promise<void> {
    const { zero, frame } = this.#clip;
    // Mediabunny begins with the picture that is on the screen at a time.
    let from: number;
    /** The first picture to send, unless there is none before `limit`. */
    let target = -Infinity;
    let limit = Infinity;
    /** For a step back: the picture must be before this time. */
    let before = Infinity;
    if ('at' in start) {
      target = start.at - tolerance(frame);
      limit = start.limit;
      from = target + zero;
    } else if ('before' in start) {
      before = start.before;
      from = before - A_LITTLE + zero;
    } else {
      const packets = new EncodedPacketSink(this.#clip.source.video);
      const key = await packets.getKeyPacket(start.key + zero, { verifyKeyPackets: true });
      from = key?.timestamp ?? start.key + zero;
    }

    this.#reading = new Reading(this.#clip.source, from);
    let early: VideoSample | null = null;
    try {
      for await (const sample of this.#reading.samples()) {
        const time = sample.timestamp - zero;
        if (this.#closed || isHidden(time)) {
          sample.close();
        } else if (time < target) {
          early?.close();
          early = sample;
        } else {
          // Nothing to show before the limit, so show what is on the screen at the target.
          if (early && time >= limit) await this.#send(early);
          else early?.close();
          early = null;
          target = -Infinity;
          limit = Infinity;
          if (time >= before) {
            // The one before is damaged, so go further back.
            const earlier = await Reading.lastBefore(this.#clip.source, before + zero);
            if (earlier && !isHidden(earlier.timestamp - zero)) await this.#send(earlier);
            else earlier?.close();
          }
          before = Infinity;
          await this.#send(sample);
        }
      }
      if (early) await this.#send(early);
      early = null;
    } finally {
      early?.close();
    }
    if (!this.#closed) this.#receiver.ended();
  }

  async #send(sample: VideoSample): Promise<void> {
    while (this.#room <= 0 && !this.#closed) {
      await new Promise<void>((resolve) => (this.#wake = resolve));
    }
    if (this.#closed) {
      sample.close();
      return;
    }
    this.#room--;
    const time = sample.timestamp - this.#clip.zero;
    this.#receiver.picture(Math.max(time, 0), await this.#painter.paint(sample));
  }
}
