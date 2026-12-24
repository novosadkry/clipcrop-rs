// Opens and decodes clips, away from the thread that draws the interface.
import './inline.ts';
import { InputDisposedError } from 'mediabunny';
import { openClip, Refusal, type Clip } from './clip.ts';
import type { Reply, Request } from './messages.ts';
import { PictureStream } from './pictures.ts';
import { isDecodingError } from './reading.ts';
import { SoundReader } from './sound.ts';

/** The types of a worker and of a page cannot be used together. */
const scope = self as unknown as {
  postMessage(message: Reply, transfer: Transferable[]): void;
  onmessage: (event: MessageEvent<Request>) => void;
};

/** The clips that were opened and not forgotten. */
const clips = new Map<string, Clip>();
let clip: Clip | null = null;
let sound: SoundReader | null = null;
const streams = new Map<number, PictureStream>();

const NEVER_READ = 'it cannot be read. It may be a folder, or have been moved or changed.';
const NOT_READ_ANY_MORE = 'the file cannot be read any more. It may have been moved or changed.';

function reply(message: Reply, transfer: Transferable[] = []): void {
  scope.postMessage(message, transfer);
}

/** What went wrong, for the user. `unreadable` is for a file that cannot be read. */
function explain(error: unknown, unreadable: string): string {
  if (error instanceof Refusal) return error.message;
  if (isDecodingError(error)) {
    const { name } = error as DOMException;
    return name === 'EncodingError' || name === 'DataError'
      ? 'the browser could not decode it. It may be damaged.'
      : 'this browser cannot play this video on this device. It may be too large for the graphics card.';
  }
  const text = error instanceof Error ? error.message : String(error);
  // The first ones are Chromium's words, and the last one is Firefox's.
  if (/network error|could not be read|not be found|error in input stream/i.test(text)) return unreadable;
  return text;
}

async function probe(path: string, file: File): Promise<void> {
  try {
    const opened = await openClip(file);
    clips.set(path, opened);
    reply({ type: 'probed', path, info: opened.info });
  } catch (error) {
    reply({ type: 'refused', path, error: explain(error, NEVER_READ) });
  }
}

function load(path: string): void {
  for (const stream of streams.values()) stream.close();
  streams.clear();
  clip = clips.get(path) ?? null;
  sound = clip?.audio ? new SoundReader(clip) : null;
  for (const [other, opened] of clips) {
    if (other === path) continue;
    opened.input.dispose();
    clips.delete(other);
  }
}

function open(id: number, request: Extract<Request, { type: 'open' }>): void {
  if (!clip) return;
  streams.set(
    id,
    new PictureStream(clip, request.start, request.count, {
      picture: (time, frame) => reply({ type: 'picture', stream: id, time, frame }, [frame]),
      ended: () => reply({ type: 'ended', stream: id }),
      failed: (error) => {
        if (!(error instanceof InputDisposedError)) {
          reply({ type: 'failed', stream: id, error: explain(error, NOT_READ_ANY_MORE) });
        }
      },
    }),
  );
}

async function read(id: number, parts: Extract<Request, { type: 'sound' }>['parts']): Promise<void> {
  const channels = (await sound?.read(parts)) ?? [];
  const buffers = channels.map((channel) => channel.buffer);
  reply({ type: 'sound', id, channels }, buffers);
}

scope.onmessage = ({ data }: MessageEvent<Request>) => {
  switch (data.type) {
    case 'probe':
      return void probe(data.path, data.file);
    case 'load':
      return load(data.path);
    case 'open':
      return open(data.stream, data);
    case 'more':
      return streams.get(data.stream)?.more(data.count);
    case 'close':
      streams.get(data.stream)?.close();
      streams.delete(data.stream);
      return;
    case 'sound':
      return void read(data.id, data.parts);
  }
};
