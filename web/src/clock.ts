// Evens out the clocks of the sound and the screen. Pure. All times are
// milliseconds. The numbers come from recordings of Chromium's audio clock.

/** Turns readings of the audio clock, which are noisy, into an even one. */
export class SmoothClock {
  /** The audio clock minus the page's. */
  #offset: number | null = null;

  /** `heard` is the audio clock at the page's time `now`. */
  read(now: number, heard: number): number {
    const offset = heard - now;
    if (this.#offset === null || Math.abs(offset - this.#offset) > 40) {
      // It just started, stopped for a moment or moved to another device.
      this.#offset = offset;
    } else {
      this.#offset += (offset - this.#offset) * 0.03;
    }
    return now + this.#offset;
  }
}

/** Chooses the picture for each refresh of the screen. */
export class Picker {
  #last: number | null = null;
  #steps: number[] = [];
  #refresh = 1000 / 60;
  /**
   * How much earlier than the clock pictures are shown. If a picture lasts a whole
   * number of refreshes, this keeps its start away from the moment of the refresh.
   * Otherwise noise would show some pictures too long and others too briefly.
   */
  #bias = 0;

  /**
   * The index of the last picture that is due, or -1. `times` says when the pictures
   * after the current one start, `position` what time it is. `now` is the page's time
   * at this refresh.
   */
  pick(now: number, position: number, times: number[]): number {
    if (this.#last !== null) {
      this.#steps.push(now - this.#last);
      if (this.#steps.length > 31) this.#steps.shift();
      const sorted = [...this.#steps].sort((a, b) => a - b);
      this.#refresh = sorted[sorted.length >> 1]!;
    }
    this.#last = now;
    const refresh = this.#refresh;
    let due = -1;
    for (const time of times) {
      if (time > position + this.#bias + refresh / 2) break;
      due++;
    }
    const picked = times[due];
    if (picked === undefined) return -1;
    const next = times[due + 1];
    const length = next === undefined ? refresh : next - picked;
    const refreshes = Math.round(length / refresh);
    if (refreshes >= 1 && Math.abs(refreshes * refresh - length) < 1) {
      this.#bias -= (position + this.#bias - picked) * 0.05;
      // The clocks drifted apart by a refresh. Skip or repeat exactly one picture. If
      // pictures come late, it is more, and they must not stay late after that.
      while (this.#bias > refresh / 2 + 1) this.#bias -= refresh;
      while (this.#bias < -refresh / 2 - 1) this.#bias += refresh;
    } else {
      this.#bias *= 0.95;
    }
    return due;
  }
}
