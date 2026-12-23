// Chooses the frame for each refresh of the screen. The page uses it for path A
// and the worker for path B. Pure, so that it can be tested without a screen.
export class Schedule {
  queue = [];
  /** When the video's time 0 is on the screen, on the clock of `now`. */
  start = null;
  #last = null;

  push(item) {
    this.queue.push(item);
  }

  clear() {
    this.start = this.#last = null;
    return this.queue.splice(0);
  }

  /** `now` in ms, `time` of the items in seconds. */
  pick(now) {
    const { queue } = this;
    const step = this.#last === null ? 0 : now - this.#last;
    this.#last = now;
    if (queue.length === 0) return { item: null, late: [], starved: this.start !== null };
    this.start ??= now - queue[0].time * 1000;
    const gap = queue.length > 1 ? (queue[1].time - queue[0].time) * 1000 : 0;
    // Half a frame early, so that small differences between the clock and the
    // screen do not matter.
    const position = now - this.start + gap / 2;
    let due = -1;
    while (due + 1 < queue.length && queue[due + 1].time * 1000 <= position) due += 1;
    if (due < 0) return { item: null, late: [], starved: false };
    const late = queue.splice(0, due);
    const item = queue.shift();
    // A 60 fps clip on a 59.94 Hz screen drifts to the point between two frames,
    // where any jitter loses frames. So follow the screen, but only if it is as
    // fast as the clip: elsewhere this would change the speed.
    const error = now - this.start - item.time * 1000;
    if (Math.abs(step - gap) < 1 && Math.abs(error) < 8) this.start += error * 0.05;
    return { item, late, starved: false };
  }
}

/** How many frames a perfect browser would have shown between `start` and `end`.
 * It never waits for a frame and misses no refresh of the screen. Not every
 * frame of a recording can be seen: with uneven times, two can fall into one
 * refresh.
 * `times` are the clip's frames in seconds, and the clip repeats after `length`.
 * `ticks` are the refreshes that the browser did get, in ms, from the first
 * shown frame on. */
export function framesPossible(times, length, ticks, refreshRate, start, end) {
  const perfect = new Schedule();
  let next = 0;
  let count = 0;
  const refresh = (now) => {
    while (perfect.queue.length < 4) {
      perfect.push({ time: times[next % times.length] + Math.floor(next / times.length) * length });
      next += 1;
    }
    if (perfect.pick(now).item && now >= start && now < end) count += 1;
  };
  ticks.forEach((tick, i) => {
    if (i > 0) {
      // Refreshes that the browser missed. The rate is from before the
      // measurement: a slow browser must not lower its own target.
      const gap = tick - ticks[i - 1];
      const steps = Math.round((gap * refreshRate) / 1000);
      for (let step = 1; step < steps; step++) refresh(ticks[i - 1] + (gap * step) / steps);
    }
    refresh(tick);
  });
  return count;
}
