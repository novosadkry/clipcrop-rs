// Plays the clip's sound and tells what is heard right now.
import { SmoothClock } from './clock.ts';
import type { Part } from './messages.ts';
import type { Timeline } from './timeline.ts';

/** How much sound is prepared at a time and in advance, in seconds. */
const PIECE = 0.25;
const AHEAD = 1;
/** The time from now to the first sound. Shorter, and it may come too late. */
const DELAY = 0.05;
/** A cut makes a click, so sound fades out. */
const FADE = 0.01;
/** Without sound for this long, the audio device may rest. In milliseconds. */
const REST = 5000;

/** Sound that is playing or about to. */
interface Run {
  timeline: Timeline;
  gain: GainNode;
  nodes: Set<AudioBufferSourceNode>;
  /** The next sample to prepare, counted from the start of playback. */
  next: number;
  /** The first one that sounds, and what to add to get the device's count. */
  first: number;
  base: number | null;
  clock: SmoothClock;
  /** Playback goes on without sound until this is heard. */
  isJoining: boolean;
}

export class Speaker {
  readonly #rate: number;
  readonly #read: (parts: Part[]) => Promise<Float32Array<ArrayBuffer>[]>;
  #context: AudioContext;
  #run: Run | null = null;
  #rest: ReturnType<typeof setTimeout> | undefined;
  #isClosed = false;

  constructor(rate: number, read: (parts: Part[]) => Promise<Float32Array<ArrayBuffer>[]>) {
    this.#rate = rate;
    this.#read = read;
    this.#context = this.#open();
  }

  /** The device plays the clip's own rate, so nothing has to be converted here. */
  #open(): AudioContext {
    const context = new AudioContext({ sampleRate: this.#rate });
    // The device is gone. A new context finds another one.
    context.addEventListener('error', () => {
      if (this.#isClosed || context !== this.#context) return;
      void context.close();
      setTimeout(() => {
        if (this.#isClosed) return;
        this.#context = this.#open();
        // Whatever should play by now.
        this.join();
      }, 500);
    });
    return context;
  }

  /** Where playback is, in seconds since it started. */
  #where: () => number = () => 0;

  /** Plays from there on. `where` counts on even if no sound can be heard. */
  play(timeline: Timeline, where: () => number): void {
    this.stop();
    this.#where = where;
    this.#start(timeline, false);
  }

  /** Starts the sound again where playback is, which goes on in the meantime. */
  join(): void {
    const timeline = this.#run?.timeline;
    if (!timeline) return;
    this.stop();
    this.#start(timeline, true);
  }

  #start(timeline: Timeline, isJoining: boolean): void {
    clearTimeout(this.#rest);
    const gain = this.#context.createGain();
    gain.connect(this.#context.destination);
    const next = Math.round(this.#where() * this.#rate);
    this.#run = {
      timeline,
      gain,
      nodes: new Set(),
      next,
      first: next,
      base: null,
      clock: new SmoothClock(),
      isJoining,
    };
    void this.#fill(this.#run);
  }

  /** Changes the loop from the next round on. Returns whether that was still possible. */
  follow(timeline: Timeline, now: number): boolean {
    const run = this.#run;
    if (!run) return true;
    // One piece may be on its way.
    const prepared = run.next / this.#rate + PIECE;
    const isSame = (of: Timeline) => of.at(prepared).index === of.at(now).index;
    if (!isSame(run.timeline) || !isSame(timeline)) return false;
    run.timeline = timeline;
    return true;
  }

  stop(): void {
    const run = this.#run;
    this.#run = null;
    if (!run) return;
    const now = this.#context.currentTime;
    run.gain.gain.setValueAtTime(1, now);
    run.gain.gain.linearRampToValueAtTime(0, now + FADE);
    for (const node of run.nodes) node.stop(now + FADE + 0.001);
    clearTimeout(this.#rest);
    this.#rest = setTimeout(() => this.#context.suspend().catch(() => {}), REST);
  }

  /** What is heard at the page's time `now`, or `null` if nothing is. */
  heard(now: number): number | null {
    const run = this.#run;
    if (!run || run.base === null) return null;
    const audible = this.#audible(now);
    if (audible === null) return null;
    const time = run.clock.read(now, audible * 1000) / 1000 - run.base / this.#rate;
    const first = run.first / this.#rate;
    if (time >= first) run.isJoining = false;
    return run.isJoining ? null : Math.max(time, first);
  }

  /** What the device's clock was when the sound was sent out that is heard now. */
  #audible(now: number): number | null {
    if (this.#context.state !== 'running') return null;
    const { contextTime = 0, performanceTime = 0 } = this.#context.getOutputTimestamp();
    // Right after a start it can be old, and it stops when the device is gone.
    if (contextTime === 0 || Math.abs(now - performanceTime) > 200) return null;
    return contextTime + (now - performanceTime) / 1000;
  }

  /** Browsers allow sound only after a click or a key. */
  allow(): void {
    // iPhones have one more state, "interrupted", for example after a call.
    if (this.#run && this.#context.state !== 'running') this.#context.resume().catch(() => {});
  }

  close(): void {
    this.#isClosed = true;
    this.stop();
    clearTimeout(this.#rest);
    void this.#context.close();
  }

  /** Prepares sound until playback stops. */
  async #fill(run: Run): Promise<void> {
    const context = this.#context;
    const count = Math.round(PIECE * this.#rate);
    const isOver = () => run !== this.#run;
    while (!isOver()) {
      const channels = await this.#read([...run.timeline.parts(run.next, count, this.#rate)]);
      if (isOver()) return;
      if (run.base === null) {
        if (!(await this.#wake(context)) || isOver()) return;
        if (run.isJoining || this.#where() - run.next / this.#rate > 0.02) {
          // Playback goes on without sound. Join it where it is once this is heard.
          run.isJoining = true;
          const audible = await this.#settle(context);
          if (isOver()) return;
          run.base = Math.round((audible - this.#where()) * this.#rate);
          run.next = run.first = Math.round((context.currentTime + 0.1) * this.#rate) - run.base;
          continue;
        }
        run.base = Math.ceil((context.currentTime + DELAY) * this.#rate) - run.next;
      }
      this.#schedule(context, run, channels, count);
      run.next += count;
      while (!isOver() && (run.base + run.next) / this.#rate - context.currentTime > AHEAD) {
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
    }
  }

  /** Waits until the device runs, which can be never. */
  async #wake(context: AudioContext): Promise<boolean> {
    const isRunning = () => context.state === 'running';
    if (!isRunning()) await context.resume().catch(() => {});
    return isRunning();
  }

  /** The same as `#audible` now. A device that just started does not know its delay yet. */
  async #settle(context: AudioContext): Promise<number> {
    for (let i = 0; i < 20; i++) {
      const audible = this.#audible(performance.now());
      if (audible !== null) return audible;
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
    return context.currentTime;
  }

  #schedule(context: AudioContext, run: Run, channels: Float32Array<ArrayBuffer>[], count: number): void {
    if (channels.length === 0) return;
    const buffer = context.createBuffer(channels.length, count, this.#rate);
    channels.forEach((channel, index) => buffer.copyToChannel(channel, index));
    const node = context.createBufferSource();
    node.buffer = buffer;
    node.connect(run.gain);
    node.onended = () => run.nodes.delete(node);
    run.nodes.add(node);
    // Whole samples, or the pieces would not join.
    const start = (run.base! + run.next) / this.#rate;
    const late = context.currentTime - start;
    if (late < 0) node.start(start);
    else node.start(0, late);
  }
}
