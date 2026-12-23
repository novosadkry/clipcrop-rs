// The rules about times. Pure.

/** The part of the clip that repeats, in seconds. `end` is exclusive. */
export interface Loop {
  start: number;
  end: number;
}

/**
 * How far apart two times of the same picture can be, if a picture lasts `frame`
 * seconds. The same as in `src/selection.rs`.
 */
export function tolerance(frame: number): number {
  return Math.min(0.4 * frame, 0.005);
}

/** One pass through the loop. */
export interface Round {
  index: number;
  /** When it starts and ends, in seconds since playback started. */
  start: number;
  end: number;
  /** Where in the clip it starts. */
  from: number;
}

/**
 * Tells what plays when. The first round goes from anywhere to the end of the loop,
 * the others through the whole loop. Every round is counted from the first one, so
 * errors do not add up.
 */
export class Timeline {
  readonly loop: Loop;
  readonly #first: Round;

  constructor(start: number, from: number, loop: Loop) {
    this.loop = loop;
    this.#first = { index: 0, start, end: start + (loop.end - from), from };
  }

  round(index: number): Round {
    if (index <= 0) return this.#first;
    const length = this.loop.end - this.loop.start;
    const start = this.#first.end + (index - 1) * length;
    return { index, start, end: this.#first.end + index * length, from: this.loop.start };
  }

  /** The round that plays at this time. */
  at(time: number): Round {
    if (time < this.#first.end) return this.#first;
    const length = this.loop.end - this.loop.start;
    return this.round(1 + Math.floor((time - this.#first.end) / length));
  }

  /** The samples to play from the `begin`th sample of playback on. */
  *parts(begin: number, count: number, rate: number): Generator<{ from: number; count: number }> {
    const sample = (time: number) => Math.round(time * rate);
    let at = begin;
    // One round earlier, in case rounding moved its end to the right.
    for (let index = Math.max(this.at(at / rate).index - 1, 0); at < begin + count; index++) {
      const round = this.round(index);
      const start = sample(round.start);
      const length = Math.min(sample(round.end), begin + count) - at;
      if (length <= 0) continue;
      yield { from: sample(round.from) + at - start, count: length };
      at += length;
    }
  }
}
