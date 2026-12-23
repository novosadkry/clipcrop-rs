// What the page and the media worker send each other. All times are seconds from
// the start of the clip, as in the interface.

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
