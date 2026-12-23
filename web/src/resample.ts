// Changes the sample rate of sound. Mediabunny and browsers can do that too, but lose the
// high tones or add false ones. Pure.

/** How many waves of the highest tone count on each side of a sample. */
const REACH = 32;
/** The shape of the Kaiser window, for false tones below -80 dB. */
const BETA = 10;

/**
 * Computes any part of the result from the samples around it, so that pieces fit together
 * without a trace. Both sides count from the same moment.
 */
export class Resampler {
  readonly #from: number;
  readonly #to: number;
  /** The highest tone to keep, where 1 is the highest that the source can have. */
  readonly #cut: number;
  readonly #half: number;
  /** A filter for each place between two samples of the source. */
  readonly #filters = new Map<number, Float32Array>();

  /** Both rates are whole numbers. */
  constructor(from: number, to: number) {
    this.#from = from;
    this.#to = to;
    this.#cut = Math.min(1, to / from) * 0.95;
    this.#half = Math.ceil(REACH / this.#cut);
  }

  /** The samples of the source that `run` needs for `count` samples from `first` on. */
  needs(first: number, count: number): { from: number; count: number } {
    const place = (sample: number) => Math.floor((sample * this.#from) / this.#to);
    const from = place(first) - this.#half + 1;
    return { from, count: place(first + count - 1) + this.#half + 1 - from };
  }

  /** `source` is what `needs` asked for. */
  run(source: Float32Array, first: number, count: number): Float32Array<ArrayBuffer> {
    const { from } = this.needs(first, count);
    const result = new Float32Array(count);
    for (let index = 0; index < count; index++) {
      const place = (first + index) * this.#from;
      const whole = Math.floor(place / this.#to);
      const filter = this.#filter(place - whole * this.#to);
      const start = whole - this.#half + 1 - from;
      let sum = 0;
      for (let i = 0; i < filter.length; i++) sum += source[start + i]! * filter[i]!;
      result[index] = sum;
    }
    return result;
  }

  /** `phase` is the distance from a sample of the source, in parts of `#to`. */
  #filter(phase: number): Float32Array {
    let filter = this.#filters.get(phase);
    if (!filter) {
      filter = new Float32Array(2 * this.#half).map((_, index) => {
        const x = index - this.#half + 1 - phase / this.#to;
        const w = x / this.#half;
        if (Math.abs(w) >= 1) return 0;
        const wave = x === 0 ? this.#cut : Math.sin(Math.PI * this.#cut * x) / (Math.PI * x);
        return (wave * bessel(BETA * Math.sqrt(1 - w * w))) / bessel(BETA);
      });
      const sum = filter.reduce((a, b) => a + b);
      for (let i = 0; i < filter.length; i++) filter[i]! /= sum;
      this.#filters.set(phase, filter);
    }
    return filter;
  }
}

/** The function I0 of the Kaiser window. */
function bessel(x: number): number {
  let sum = 1;
  let term = 1;
  for (let k = 1; term > sum * 1e-12; k++) {
    term *= (x / 2 / k) ** 2;
    sum += term;
  }
  return sum;
}
