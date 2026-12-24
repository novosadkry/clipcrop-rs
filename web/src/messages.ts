// What the page and its workers send each other. All times are seconds from the start of
// the clip, as in the interface.

/** For the user, if the browser did not get a file that the app loads later. */
export const NOT_LOADED = 'A part of the app could not be loaded. Check the internet connection and reload the page.';

/** What the interface needs to know about a clip. `src/web/probe.rs` reads it. */
export interface Info {
  /** Position among the file's video tracks. */
  videoIndex: number;
  /** After the file's own crop, rotation and pixel aspect ratio. */
  width: number;
  height: number;
  /** The stored picture, before all of that. */
  storedWidth: number;
  storedHeight: number;
  crop: Rect | null;
  squarePixels: boolean;
  rotated: boolean;
  hdr: boolean;
  alpha: boolean;
  hasMatrix: boolean;
  hasPrimaries: boolean;
  fps: number;
  duration: number;
  firstFrame: number;
  secondFrame: number;
  lastFrame: number;
  nextToLastFrame: number | null;
  sound: Sound | null;
  /** The format of the first audio track if the browser cannot decode it. */
  silent: string | null;
}

export interface Rect {
  x: number;
  y: number;
  w: number;
  h: number;
}

export interface Sound {
  /** Samples per second. */
  rate: number;
  /** As stored. The page gets one or two. */
  channels: number;
}

/** Which picture a stream begins with. */
export type Start =
  /** The first one from `at` on. If that is not before `limit`, the one before it. */
  | { at: number; limit: number }
  /** The last keyframe up to this time. */
  | { key: number }
  /** The last one before this time. */
  | { before: number };

/** Samples in a row, counted from the start of the clip. */
export interface Part {
  from: number;
  count: number;
}

export type Request =
  | { type: 'probe'; path: string; file: File }
  /** Forgets every other clip. */
  | { type: 'load'; path: string }
  /** Starts to decode, and sends up to `count` pictures. */
  | { type: 'open'; stream: number; start: Start; count: number }
  | { type: 'more'; stream: number; count: number }
  | { type: 'close'; stream: number }
  | { type: 'sound'; id: number; parts: Part[] };

export type Reply =
  | { type: 'probed'; path: string; info: Info }
  | { type: 'refused'; path: string; error: string }
  | { type: 'picture'; stream: number; time: number; frame: VideoFrame }
  /** There are no more pictures. */
  | { type: 'ended'; stream: number }
  | { type: 'failed'; stream: number; error: string }
  /** One array for each channel. */
  | { type: 'sound'; id: number; channels: Float32Array<ArrayBuffer>[] };

// Exports

export type Container = 'mp4' | 'mkv' | 'webm' | 'gif';
export type Codec = 'avc' | 'hevc' | 'av1' | 'vp9' | 'gif';

/** What to export. `src/web/export.rs` writes it. */
export interface Order {
  /** The clip. */
  path: string;
  container: Container;
  codec: Codec;
  /** The part of the picture, as it is shown. */
  crop: Rect;
  /** The size of the exported picture. */
  width: number;
  height: number;
  start: number;
  end: number;
  /** A frame rate in place of the clip's own times. */
  fps: number | null;
  /** As FFmpeg's `-crf`. */
  quality: number;
  /** Bits per second for the video, in place of a quality. */
  bitrate: number | null;
  sound: boolean;
}

/** `src/web/export.rs` reads it. */
export interface Progress {
  /** Pictures that are encoded. */
  frames: number;
  /** From 0 to 1. */
  fraction: number;
  /** Times real time. */
  speed: number | null;
  /** Something that the user may want to stop the export for. */
  warning: string | null;
}

export type ExportRequest =
  /** Finds out what the browser can encode. */
  | { type: 'try' }
  /** Writes to a file of this name in the browser's private storage. */
  | { type: 'export'; order: Order; file: File; name: string };

export type ExportReply =
  | { type: 'works'; pairs: [Container, Codec][] }
  | { type: 'progress'; progress: Progress }
  /**
   * The file is complete and closed. `front` is for an MP4: the index from the end, ready to
   * be put after the first `head` bytes, and where it was. `bitrate` is what the encoder was
   * asked for, which can be less than the order says. If the file is too large, the next try
   * has to lower it by the excess to this `power`.
   */
  | {
      type: 'done';
      front: { head: number; tail: number; index: Uint8Array<ArrayBuffer> } | null;
      bitrate: number | null;
      power: number;
      warning: string | null;
    }
  | { type: 'failed'; error: string };
