// Runs exports in a worker of their own, keeps the result in the browser's private storage
// and hands it over as a download.
import { NOT_LOADED, type Container, type ExportReply, type ExportRequest, type Order, type Progress } from './messages.ts';
import { claim, discard, sweep, type Claim } from './storage.ts';

const NOTHING: Progress = { frames: 0, fraction: 0, speed: null, warning: null };
/** Milliseconds until a browser has surely begun to read a download. */
const HAND_OVER = 10_000;
/** The same for closing the page, which is quicker. */
const LEAVE = 1000;

/** Some browsers change the ending of a download if this does not fit. */
const TYPES: Record<Container, string> = {
  mp4: 'video/mp4',
  mkv: 'video/x-matroska',
  webm: 'video/webm',
  gif: 'image/gif',
};

/** What the app gets to know about a file. The rest is as in `ExportReply`. */
export interface Made {
  bytes: number;
  bitrate: number | null;
  power: number;
  warning: string | null;
}

/**
 * Keeps the screen on, if the browser can, until the function that it returns is called. A
 * phone turns its screen off after half a minute, and then the browser stops the page.
 */
function stayAwake(): () => void {
  let lock: Promise<WakeLockSentinel | null> | undefined;
  // The browser takes it back when the page is hidden.
  const ask = () => {
    if (!document.hidden) lock = navigator.wakeLock?.request('screen').catch(() => null);
  };
  ask();
  document.addEventListener('visibilitychange', ask);
  return () => {
    document.removeEventListener('visibilitychange', ask);
    void lock?.then((lock) => lock?.release());
  };
}

/** An export that is complete. */
interface Result {
  claim: Claim;
  /** For the download. */
  url: string;
  /** The page's time of the last download. */
  taken: number;
}

export class Exporter {
  progress = NOTHING;
  readonly #changed: () => void;
  /** Ends the running export without a result. */
  #running: AbortController | null = null;
  #result: Result | null = null;

  /** `changed` is called when there is progress. */
  constructor(changed: () => void) {
    this.#changed = changed;
    // Without storage an export says so.
    sweep().catch(() => {});
    addEventListener('beforeunload', (event) => {
      if (this.#running || performance.now() < (this.#result?.taken ?? -Infinity) + LEAVE) event.preventDefault();
    });
    // Other sites of the same GitHub account could read it for as long as it is there.
    addEventListener('pagehide', ({ persisted }) => {
      const result = this.#result;
      if (result && !persisted && performance.now() > result.taken + HAND_OVER) result.claim.drop();
    });
  }

  get isRunning(): boolean {
    return this.#running !== null;
  }

  /** The pairs of container and codec that work, as JSON. Fails if it could not try them. */
  async tryEncoders(): Promise<string> {
    const answer = await this.#ask({ type: 'try' });
    return JSON.stringify(answer?.type === 'works' ? answer.pairs : []);
  }

  /** Returns nothing if the export was cancelled. */
  async export(order: Order, file: File): Promise<Made | undefined> {
    this.progress = NOTHING;
    // Something from the last export can still be on the screen.
    this.#changed();
    this.#running = new AbortController();
    const { signal } = this.#running;
    const { title } = document;
    const rest = stayAwake();
    let target: Claim | null = null;
    try {
      this.#forget();
      await sweep();
      target = await claim();
      const answer = await this.#ask({ type: 'export', order, file, name: target.name }, signal, title);
      if (answer?.type !== 'done') return undefined;
      const { front, bitrate, power, warning } = answer;
      const stored = await target.file();
      // This only describes the parts, and copies nothing.
      const parts = front ? [stored.slice(0, front.head), front.index, stored.slice(front.head, front.tail)] : [stored];
      const blob = new Blob(parts, { type: TYPES[order.container] });
      this.#result = { claim: target, url: URL.createObjectURL(blob), taken: -Infinity };
      target = null;
      return { bytes: blob.size, bitrate, power, warning };
    } finally {
      this.#running = null;
      rest();
      document.title = title;
      if (target) await discard(target);
    }
  }

  cancel(): void {
    this.#running?.abort();
  }

  /** Hands the last export to the browser, which does not say what becomes of it. */
  download(name: string): void {
    if (!this.#result) throw new Error('The file is gone.');
    const link = document.createElement('a');
    link.href = this.#result.url;
    link.download = name;
    link.click();
    this.#result.taken = performance.now();
  }

  /** Deletes the last export. */
  #forget(): void {
    const result = this.#result;
    this.#result = null;
    if (!result) return;
    const wait = Math.max(result.taken + HAND_OVER - performance.now(), 0);
    setTimeout(() => {
      URL.revokeObjectURL(result.url);
      discard(result.claim).catch(() => {});
    }, wait);
  }

  /** Starts a worker for one request. The answer is `null` if it was cancelled. */
  async #ask(request: ExportRequest, signal?: AbortSignal, title = ''): Promise<ExportReply | null> {
    if (signal?.aborted) return null;
    const worker = new Worker(new URL('./export.worker.ts', import.meta.url), { type: 'module' });
    try {
      return await new Promise((resolve, reject) => {
        signal?.addEventListener('abort', () => resolve(null));
        // There is no message if the browser did not get the file.
        worker.onerror = (event) => reject(new Error(event.message || NOT_LOADED));
        worker.onmessage = ({ data }: MessageEvent<ExportReply>) => {
          if (data.type === 'failed') return reject(new Error(data.error));
          if (data.type !== 'progress') return resolve(data);
          this.progress = data.progress;
          // Browsers do not unload a page in the background if its title changes.
          const percent = `${Math.floor(data.progress.fraction * 100)} % - `;
          if (!document.title.startsWith(percent)) document.title = percent + title;
          this.#changed();
        };
        worker.postMessage(request);
      });
    } finally {
      worker.terminate();
    }
  }
}
