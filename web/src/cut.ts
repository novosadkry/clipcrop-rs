// Which pictures an export has and when it shows them. Pure.
import { tolerance } from './timeline.ts';

/** When a picture is shown in the export, in seconds. */
export interface Showing {
  time: number;
  duration: number;
}

/**
 * How finely the times of pictures are kept, in steps per second. The same as `tick()` in
 * `src/export.rs`: files such as Matroska round times to 1 ms, and steps of 2.5 to 3.75 ms
 * undo that, so that a constant frame rate stays constant.
 */
export function ticks(fps: number): number {
  // One picture can last for an hour.
  fps = Math.max(fps, 0.01);
  const perFrame = Math.max(Math.floor(400 / fps), 2);
  const ntsc = Math.round(fps * 1.001);
  const isNtsc = Math.abs(fps * 1.001 - ntsc) < 0.0005 && fps % 1 !== 0;
  return isNtsc ? (ntsc * perFrame * 1000) / 1001 : (Math.round(fps * 1000) / 1000) * perFrame;
}

/** The part of the clip to export. All times that go in are seconds in the clip. */
export class Cut {
  /** The first picture starts from here on. The preview has the same rule. */
  readonly from: number;
  /** The last one starts before this. */
  readonly to: number;
  /** Times in the export are multiples of 1 / `ticks`. */
  readonly ticks: number;
  /** Where in the clip the export begins. Known after the first picture. */
  start: number;
  /** The time of the first picture, which can be later. */
  #first = 0;
  readonly #end: number;
  /** A frame rate in place of the clip's own times. */
  readonly #fps: number | null;
  /** How many pictures the export has so far. */
  #count = 0;

  /** `clipFps` is the average frame rate of the clip. */
  constructor(start: number, end: number, clipFps: number, fps: number | null) {
    const early = tolerance(1 / clipFps);
    this.from = start - early;
    this.to = end - early;
    this.start = start;
    this.ticks = fps ?? ticks(clipFps);
    this.#end = end;
    this.#fps = fps;
  }

  get length(): number {
    return this.#end - this.start;
  }

  /**
   * Takes the pictures in order, each with the time of the next one, or with its own end if
   * it is the last one. The first one is on the screen from the beginning, even if it comes
   * later in the clip. With a new frame rate, pictures are repeated or left out.
   */
  add(time: number, end: number, isLast: boolean): Showing[] {
    if (this.#count === 0) {
      this.#first = time;
      // It may be rounded.
      if (Math.abs(time - this.start) <= this.start - this.from) this.start = time;
    }
    const { length } = this;
    if (this.#fps === null) {
      const at = this.#count++ === 0 ? 0 : this.#round(time);
      const until = isLast ? Math.min(end - this.start, length) : this.#round(end);
      return until > at ? [{ time: at, duration: until - at }] : [];
    }
    // As FFmpeg's filter does it: a picture belongs to the nearest place, and of several at
    // the same place only the last one is shown.
    const fps = this.#fps;
    const most = Math.max(Math.round(length * fps - 0.001), 1);
    const until = Math.min(Math.round((end - this.from) * fps), most);
    const showings: Showing[] = [];
    while (this.#count < until || (isLast && this.#count === 0)) {
      const at = this.#count++ / fps;
      showings.push({ time: at, duration: Math.min(1 / fps, length - at) });
    }
    return showings;
  }

  /** All times count from the first picture. A file rounds that one too. */
  #round(time: number): number {
    const late = Math.round((this.#first - this.start) * this.ticks);
    return (late + Math.round((time - this.#first) * this.ticks)) / this.ticks;
  }
}
