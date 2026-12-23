// The page's side of the media worker.
import type { Info, Part, Reply, Request, Start } from './messages.ts';

export interface Picture {
  /** When it is shown, in seconds from the start of the clip. */
  time: number;
  frame: VideoFrame;
}

/**
 * How many decoded pictures wait on the page. Some graphics cards only have a few and
 * stop decoding until one is given back.
 */
const QUEUE = 6;

/** Pictures in the order in which they are shown. */
export class Pictures {
  readonly queue: Picture[] = [];
  /** No more pictures will come. */
  ended = false;
  error: string | null = null;
  readonly #ask: (count: number) => void;
  readonly #forget: () => void;

  constructor(ask: (count: number) => void, forget: () => void) {
    this.#ask = ask;
    this.#forget = forget;
  }

  /** The next picture, which the caller has to close. */
  take(): Picture | undefined {
    const picture = this.queue.shift();
    if (picture) this.#ask(1);
    return picture;
  }

  /** Leaves out the next `count` pictures. */
  skip(count: number): void {
    for (const { frame } of this.queue.splice(0, count)) frame.close();
    if (count > 0) this.#ask(count);
  }

  close(): void {
    for (const { frame } of this.queue.splice(0)) frame.close();
    this.#forget();
  }
}

export class Media {
  readonly #worker: Worker;
  /** Called when pictures arrive or a stream ends. */
  readonly #arrived: () => void;
  readonly #probes = new Map<string, { resolve(info: Info): void; reject(error: Error): void }>();
  readonly #streams = new Map<number, Pictures>();
  readonly #sounds = new Map<number, (channels: Float32Array<ArrayBuffer>[]) => void>();
  #count = 0;
  /** The worker answered at least once. */
  #isAlive = false;
  /** Why it never will. */
  #broken: string | null = null;

  constructor(arrived: () => void, failed: (error: string) => void) {
    this.#arrived = arrived;
    this.#worker = new Worker(new URL('./media.worker.ts', import.meta.url), { type: 'module' });
    this.#worker.onmessage = ({ data }: MessageEvent<Reply>) => this.#receive(data);
    this.#worker.onerror = (event) => {
      const text = event.message || 'The part that decodes videos stopped working.';
      // It goes on after an error, unless it could not even start.
      if (!this.#isAlive) this.#broken = text;
      for (const { reject } of this.#probes.values()) reject(new Error(text));
      this.#probes.clear();
      failed(text);
    };
  }

  probe(path: string, file: File): Promise<Info> {
    return new Promise((resolve, reject) => {
      if (this.#broken !== null) return reject(new Error(this.#broken));
      this.#probes.set(path, { resolve, reject });
      this.#send({ type: 'probe', path, file });
    });
  }

  /** Makes a probed clip the one that `open` and `sound` read. */
  load(path: string): void {
    for (const pictures of this.#streams.values()) pictures.close();
    this.#send({ type: 'load', path });
  }

  open(start: Start): Pictures {
    const stream = ++this.#count;
    const pictures = new Pictures(
      (count) => this.#send({ type: 'more', stream, count }),
      () => {
        this.#streams.delete(stream);
        this.#send({ type: 'close', stream });
      },
    );
    this.#streams.set(stream, pictures);
    this.#send({ type: 'open', stream, start, count: QUEUE });
    return pictures;
  }

  sound(parts: Part[]): Promise<Float32Array<ArrayBuffer>[]> {
    return new Promise((resolve) => {
      const id = ++this.#count;
      this.#sounds.set(id, resolve);
      this.#send({ type: 'sound', id, parts });
    });
  }

  #send(message: Request): void {
    this.#worker.postMessage(message);
  }

  #receive(message: Reply): void {
    this.#isAlive = true;
    switch (message.type) {
      case 'probed':
        this.#probes.get(message.path)?.resolve(message.info);
        this.#probes.delete(message.path);
        break;
      case 'refused':
        this.#probes.get(message.path)?.reject(new Error(message.error));
        this.#probes.delete(message.path);
        break;
      case 'picture': {
        const pictures = this.#streams.get(message.stream);
        if (!pictures) return message.frame.close();
        pictures.queue.push({ time: message.time, frame: message.frame });
        this.#arrived();
        break;
      }
      case 'ended':
      case 'failed': {
        const pictures = this.#streams.get(message.stream);
        if (!pictures) return;
        pictures.ended = true;
        if (message.type === 'failed') pictures.error = message.error;
        this.#arrived();
        break;
      }
      case 'sound':
        this.#sounds.get(message.id)?.(message.channels);
        this.#sounds.delete(message.id);
        break;
    }
  }
}
