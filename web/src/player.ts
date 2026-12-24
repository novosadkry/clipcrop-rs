// Plays the open clip: which picture is on the screen, and what comes next. The rules
// are those of the desktop player, `src/player.rs`.
import { Picker } from './clock.ts';
import type { Info, Start } from './messages.ts';
import type { Media, Pictures } from './media.ts';
import type { Screen } from './screen.ts';
import { Speaker } from './speaker.ts';
import { Timeline, tolerance, type Loop, type Round } from './timeline.ts';

/** How long before the end of a round the next one is prepared, in seconds. */
const PREPARE = 3;
/** How far pictures may fall behind the sound before both wait. */
const TOO_LATE = 1;
/** The time between two refreshes of most screens, in seconds. */
const REFRESH = 1 / 60;
/** How far the sound may be behind before it starts again in the right place. */
const OUT_OF_STEP = 0.1;
/** How long to wait for sound before playing on without it, in milliseconds. */
const PATIENCE = 500;

interface Seek {
  time: number;
  isExact: boolean;
}

type Job = Seek | 'next' | 'previous';

/** What only exists while the clip plays. */
interface Session {
  timeline: Timeline;
  /** The round that `#stream` belongs to. */
  round: Round;
  /** How many of its pictures were taken, or `NaN` if it began in the middle. */
  taken: number;
  /** The last known time since playback started, in seconds, and when that was. */
  time: number;
  at: number | null;
  startedAt: number;
}

export class Player {
  readonly #media: Media;
  readonly #screen: Screen;
  /** Asks the interface to draw again. */
  readonly #wake: () => void;
  readonly #picker = new Picker();
  #speaker: Speaker | null = null;

  #isPaused = true;
  #error: string | null = null;
  #loop: Loop = { start: 0, end: Infinity };
  /** How long an average picture lasts. */
  #frame = 0.04;

  /** The pictures after the one on the screen, whatever the loop is. */
  #stream: Pictures | null = null;
  /** The pictures from the start of the loop on, for the next round. */
  #next: Pictures | null = null;
  /** When the picture on the screen starts. */
  #shown: number | null = null;
  /** Where playback starts or stopped. That can be later than the picture's start. */
  #cursor = 0;

  /** What the player waits for: a picture from `#stream`. */
  #job: Job | null = null;
  /** The newest seek that came while a keyframe was on its way. */
  #waiting: Seek | null = null;
  /** The steps after that. */
  #steps: boolean[] = [];
  #session: Session | null = null;
  /** Playback waits for pictures because this PC decodes too slowly. */
  #isStarved = false;
  #refreshedAt = -1;
  #isClosed = false;

  constructor(media: Media, screen: Screen, wake: () => void) {
    this.#media = media;
    this.#screen = screen;
    this.#wake = wake;
    // Nobody sees the pictures, and an unseen loop is a nuisance.
    document.addEventListener('visibilitychange', () => {
      if (document.hidden) {
        this.#halt();
      } else {
        this.#proceed();
        // A clip can have been opened in the meantime.
        this.#wake();
      }
    });
    // Otherwise the switch for the ringtone turns off the sound of an iPhone.
    if (navigator.audioSession) navigator.audioSession.type = 'playback';
    // A finger counts only when it is lifted, and Safari may wait for the last of its events.
    for (const type of ['pointerdown', 'pointerup', 'touchend', 'keydown']) {
      addEventListener(type, () => this.#speaker?.allow(), { capture: true });
    }
  }

  // What the interface asks

  /** The start of the picture on the screen, or the target of a seek until it is done. */
  get position(): number {
    const seek = this.#waiting ?? this.#job;
    if (seek && typeof seek === 'object') return seek.time;
    const shown = this.#shown ?? 0;
    const session = this.#session;
    if (!session) return shown;
    // The sound can start long before the first picture. A picture is also shown a
    // little early to fit the screen, which does not count.
    const round = session.timeline.at(session.time);
    const heard = round.from + session.time - round.start;
    return round.index === session.round.index && shown - heard > 0.1 ? heard : shown;
  }

  get isPaused(): boolean {
    return this.#isPaused;
  }

  /** Whether the interface has to draw at every refresh. */
  get isBusy(): boolean {
    return this.#session !== null;
  }

  /** Whether everything that was asked for is done. */
  get isSettled(): boolean {
    return this.#job === null && this.#waiting === null && this.#steps.length === 0;
  }

  /** Returns an error once. */
  takeError(): string | undefined {
    const error = this.#error ?? undefined;
    this.#error = null;
    return error;
  }

  fail(error: string): void {
    this.#error = error;
    this.#isPaused = true;
    this.#halt();
    this.#drop();
    this.#wake();
  }

  /** Stops for good. */
  close(): void {
    this.#halt();
    this.#drop();
    this.#isClosed = true;
    this.#speaker?.close();
    this.#speaker = null;
  }

  // What the interface requests

  /** Replaces the clip and plays it. */
  load(path: string, info: Info): void {
    this.#halt();
    this.#drop();
    this.#speaker?.close();
    this.#speaker = null;
    this.#media.load(path);
    this.#shown = null;
    this.#frame = 1 / info.fps;
    this.#loop = { start: 0, end: info.duration };
    const notices: string[] = [];
    if (info.sound) {
      try {
        this.#speaker = new Speaker(info.sound.rate, (parts) => this.#media.sound(parts));
      } catch {
        notices.push('This browser cannot play the sound of this video.');
      }
    }
    if (info.silent && !('AudioDecoder' in globalThis)) {
      notices.push('This browser cannot play the sound of this video, so it is silent here. On an iPhone or iPad, update the system.');
    } else if (info.silent) {
      notices.push(`ClipCrop cannot play the ${info.silent} sound of this video in a browser, so it is silent here. The ClipCrop app for Windows can.`);
    }
    if (info.hdr && navigator.userAgent.includes('Firefox')) {
      notices.push('Firefox makes the colours of HDR videos too pale, also in exports. Use Chrome, Edge or the ClipCrop app for Windows.');
    }
    this.#error = notices.join(' ') || null;
    this.#isPaused = false;
    this.seek(0, true);
  }

  setPaused(isPaused: boolean): void {
    if (isPaused === this.#isPaused) return;
    this.#isPaused = isPaused;
    if (isPaused) this.#halt();
    else this.#proceed();
  }

  /**
   * Exact: shows the first picture from `time` on, or the last one of the loop if that
   * is after it. Otherwise shows the last keyframe up to `time`, which is fast.
   */
  seek(time: number, isExact: boolean): void {
    this.#halt();
    this.#steps = [];
    const seek = { time: Math.max(time, 0), isExact };
    // While somebody drags, every keyframe should be seen, and only the newest target
    // counts after that.
    const job = this.#job;
    if (!isExact && job && typeof job === 'object' && !job.isExact) this.#waiting = seek;
    else this.#begin(seek);
  }

  setLoop(start: number, end: number): void {
    const { start: oldStart, end: oldEnd } = this.#loop;
    if (start === oldStart && end === oldEnd) return;
    this.#loop = { start, end };
    this.#next?.close();
    this.#next = null;
    const session = this.#session;
    if (!session) return;
    // Go on without a break if nothing that was prepared changes.
    const { start: since, from } = session.round;
    const isInside = from + session.time - since < end - tolerance(this.#frame);
    const timeline = new Timeline(since, from, this.#loop);
    if (isInside && session.timeline.at(session.time).index === session.round.index) {
      if (!this.#speaker || this.#speaker.follow(timeline, session.time)) {
        session.timeline = timeline;
        session.round = timeline.round(0);
        return;
      }
    }
    this.#halt();
    this.#proceed();
  }

  /** Shows the next or the previous picture and pauses. `isRepeat` is for a held key. */
  step(forward: boolean, isRepeat: boolean): void {
    this.#halt();
    this.#isPaused = true;
    // Stepping must stop when the key is let go.
    if (isRepeat && !this.isSettled) return;
    this.#steps.push(forward);
    this.#proceed();
  }

  // Work

  /** Draws the picture for this refresh of the screen. Returns whether it is new. */
  present(): boolean {
    // Every pass of one frame has the same time.
    const now = document.timeline.currentTime as number;
    if (now === this.#refreshedAt || !this.#screen.isReady) return false;
    this.#refreshedAt = now;
    if (this.#job) return this.#finish();
    const stream = this.#stream;
    if (this.#isStarved && stream && (stream.queue.length > 2 || stream.ended)) {
      this.#isStarved = false;
      this.#proceed();
    }
    return this.#play(now);
  }

  /** Does what is next. */
  #proceed(): void {
    if (this.#job) return;
    if (this.#waiting) {
      this.#begin(this.#waiting);
    } else if (this.#steps.length > 0) {
      if (this.#shown === null) this.#steps = [];
      else this.#begin(this.#steps.shift() ? 'next' : 'previous');
    } else if (!this.#isPaused && !this.#isStarved) {
      this.#start();
    }
  }

  #begin(job: Job): void {
    if (job === 'next' && !this.#stream) {
      // Nothing is there after an error.
      this.#steps.unshift(true);
      job = { time: this.#shown ?? 0, isExact: true };
    }
    this.#job = job;
    this.#isStarved = false;
    if (typeof job === 'object') this.#waiting = null;
    if (job !== 'next') {
      this.#stream?.close();
      this.#stream = this.#media.open(this.#beginning(job));
    }
    // The picture can be there already.
    this.#wake();
  }

  #beginning(job: Seek | 'previous'): Start {
    if (job === 'previous') return { before: this.#shown ?? 0 };
    if (!job.isExact) return { key: job.time };
    const limit = this.#loop.end - tolerance(this.#frame);
    return { at: job.time, limit: job.time < limit ? limit : Infinity };
  }

  /** Shows the picture that the job waits for, if it has arrived. */
  #finish(): boolean {
    const job = this.#job;
    const stream = this.#stream;
    const picture = stream?.take();
    if (!picture) {
      if (stream?.error) this.fail(`Could not play the video: ${stream.error}`);
      // A step at the end of the clip changes nothing.
      else if (!stream || stream.ended) {
        this.#job = null;
        this.#proceed();
      }
      return false;
    }
    this.#screen.show(picture.frame);
    this.#shown = picture.time;
    this.#cursor = picture.time;
    if (job && typeof job === 'object' && job.isExact) {
      // Sound goes on from the target if the picture there began earlier. The loop
      // begins at its start, whenever its first picture comes.
      const isStart = job.time <= this.#loop.start + tolerance(this.#frame);
      if (isStart || picture.time < job.time) this.#cursor = job.time;
    }
    this.#job = null;
    this.#proceed();
    // The position changed.
    this.#wake();
    return true;
  }

  #start(): void {
    if (this.#session || this.#shown === null || document.hidden || this.#isClosed) return;
    const { start, end } = this.#loop;
    if (!this.#stream) {
      // Nothing is there after an error, which may be over.
      this.seek(this.#cursor, true);
      return;
    }
    if (this.#cursor >= end - tolerance(this.#frame) && this.#cursor > start) {
      this.seek(start, true);
      return;
    }
    const timeline = new Timeline(0, this.#cursor, this.#loop);
    this.#session = {
      timeline,
      round: timeline.round(0),
      taken: Math.abs(this.#cursor - start) <= tolerance(this.#frame) ? 1 : NaN,
      time: 0,
      at: null,
      startedAt: performance.now(),
    };
    this.#speaker?.play(timeline, () => this.#tell(performance.now()));
    this.#wake();
  }

  /** Stops the clock and keeps the picture. */
  #halt(): void {
    const session = this.#session;
    if (!session) return;
    const time = this.#tell(performance.now());
    const round = session.timeline.at(time);
    this.#session = null;
    this.#speaker?.stop();
    this.#next?.close();
    this.#next = null;
    const isSameRound = round.index === session.round.index;
    this.#cursor = isSameRound ? round.from + time - round.start : (this.#shown ?? 0);
  }

  /** Forgets everything that is on its way. */
  #drop(): void {
    this.#job = null;
    this.#waiting = null;
    this.#steps = [];
    this.#stream?.close();
    this.#stream = null;
  }

  /** How long the clip has played, in seconds. */
  #tell(now: number): number {
    const session = this.#session;
    if (!session) return 0;
    let heard = this.#speaker?.heard(now) ?? null;
    if (heard !== null && session.at !== null && heard < session.time - OUT_OF_STEP) {
      // The sound device started late or stood still, and the pictures went on.
      heard = null;
      this.#speaker?.join();
    }
    if (heard !== null) {
      session.time = heard;
      session.at = now;
    } else if (session.at !== null) {
      session.time += Math.max(now - session.at, 0) / 1000;
      session.at = Math.max(now, session.at);
    } else if (!this.#speaker || now - session.startedAt > PATIENCE) {
      session.at = now;
    }
    return session.time;
  }

  /**
   * Waits at the end of the loop for its first picture. Decoding up to it can take
   * longer than a short loop, and going on without it would leave out pictures.
   */
  #rewind(): void {
    const next = this.#next;
    this.#next = null;
    this.#halt();
    const seek = { time: this.#loop.start, isExact: true };
    this.#stream?.close();
    this.#stream = next ?? this.#media.open(this.#beginning(seek));
    this.#job = seek;
  }

  #play(now: number): boolean {
    const session = this.#session;
    const stream = this.#stream;
    if (!session || !stream) return false;
    if (stream.error) {
      this.fail(`Could not play the video: ${stream.error}`);
      return false;
    }
    const time = this.#tell(now);
    const { timeline } = session;
    const playing = timeline.at(time);
    const limit = this.#loop.end - tolerance(this.#frame);

    // When the pictures that are here start: first the rest of this round, then those
    // of the next one, of which the first is shown at once.
    const starts = (pictures: Pictures, round: Round, isNew: boolean) => {
      const end = pictures.queue.findIndex((picture) => picture.time >= limit);
      const some = end < 0 ? pictures.queue : pictures.queue.slice(0, end);
      return some.map(({ time }, index) => {
        const after = isNew && index === 0 ? 0 : Math.max(time - round.from, 0);
        return (round.start + after) * 1000;
      });
    };
    const times = starts(stream, session.round, false);
    const left = times.length;
    const isWhole = left < stream.queue.length || stream.ended;
    if (isWhole && left === 0 && session.taken === 1) {
      // The loop is a single picture, which stays.
      session.round = playing;
      return false;
    }
    const round = timeline.round(session.round.index + 1);
    if (this.#next) times.push(...starts(this.#next, round, true));
    else if (round.start - time < PREPARE) this.#next = this.#media.open({ at: this.#loop.start, limit });
    if (round.start - time < REFRESH && times.length === left) {
      this.#rewind();
      return false;
    }

    const index = this.#picker.pick(now, time * 1000, times);
    if (index < 0) {
      const isBehind = this.#shown !== null && stream.queue.length === 0 && !stream.ended;
      const shownFor = time - (session.round.start + (this.#shown ?? 0) - session.round.from);
      if (isBehind && playing.index === session.round.index && shownFor > TOO_LATE + this.#frame) {
        this.#halt();
        this.#cursor = this.#shown ?? 0;
        this.#isStarved = true;
      }
      return false;
    }
    if (index >= left && this.#next) {
      stream.close();
      this.#stream = this.#next;
      this.#next = null;
      session.round = round;
      session.taken = 0;
    }
    const skipped = index >= left ? index - left : index;
    this.#stream!.skip(skipped);
    session.taken += skipped + 1;
    const picture = this.#stream!.take()!;
    this.#screen.show(picture.frame);
    this.#shown = picture.time;
    return true;
  }
}
