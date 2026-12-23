// Reads what Mediabunny leaves out: the crop that an MP4, MOV or Matroska file asks
// players for, the exact shape of its pixels, and which sound comes first in a
// transport stream. Only the few bytes around it are read.
import type { Rect } from './messages.ts';

export interface Shape {
  /** The part of the stored picture to show. */
  crop: Rect | null;
  /** Width of a pixel divided by its height, if the file says so. */
  ratio: number | null;
}

/** Enough for the description of any track, and little enough to read at once. */
const MOST_BYTES = 16 * 1024 * 1024;

/** `track` is the file's own number for the video track. */
export async function readShape(file: Blob, track: number, width: number, height: number): Promise<Shape> {
  const start = await read(file, 0, 4);
  const shape =
    start.byteLength === 4 && start.getUint32(0) === 0x1a45dfa3
      ? await readMatroska(file, track, width, height)
      : await readMp4(file, track, width, height);
  return shape ?? { crop: null, ratio: null };
}

async function read(file: Blob, from: number, length: number): Promise<DataView> {
  return new DataView(await file.slice(from, from + length).arrayBuffer());
}

/** Whole pixels inside the picture, or nothing if that is all of it. */
function crop(left: number, top: number, right: number, bottom: number, width: number, height: number): Rect | null {
  const x = Math.max(Math.round(left), 0);
  const y = Math.max(Math.round(top), 0);
  const w = Math.min(Math.round(right), width) - x;
  const h = Math.min(Math.round(bottom), height) - y;
  const isAll = w === width && h === height;
  return isAll || !(w > 0 && h > 0) ? null : { x, y, w, h };
}

// MP4 and MOV

interface Box {
  name: string;
  /** Where the content starts and ends. */
  from: number;
  to: number;
}

async function* boxes(file: Blob, from: number, to: number): AsyncGenerator<Box> {
  for (let at = from; at + 8 <= to; ) {
    const head = await read(file, at, 16);
    if (head.byteLength < 8) return;
    let size = head.getUint32(0);
    let header = 8;
    if (size === 1 && head.byteLength === 16) {
      size = Number(head.getBigUint64(8));
      header = 16;
    } else if (size === 0) {
      size = to - at;
    }
    if (size < header) return;
    const name = String.fromCharCode(...new Uint8Array(head.buffer, 4, 4));
    yield { name, from: at + header, to: Math.min(at + size, to) };
    at += size;
  }
}

/** The first box at the end of this path. */
async function find(file: Blob, parent: Box, path: string[]): Promise<Box | null> {
  let box = parent;
  for (const name of path) {
    let found: Box | null = null;
    for await (const child of boxes(file, box.from, box.to)) {
      if (child.name === name) {
        found = child;
        break;
      }
    }
    if (!found) return null;
    box = found;
  }
  return box;
}

async function readMp4(file: Blob, track: number, width: number, height: number): Promise<Shape | null> {
  const movie = await find(file, { name: '', from: 0, to: file.size }, ['moov']);
  if (!movie) return null;
  for await (const box of boxes(file, movie.from, movie.to)) {
    if (box.name !== 'trak') continue;
    const header = await find(file, box, ['tkhd']);
    if (!header) continue;
    const fields = await read(file, header.from, 96);
    const isLong = fields.byteLength > 0 && fields.getUint8(0) === 1;
    if (fields.byteLength < (isLong ? 96 : 84) || fields.getUint32(isLong ? 20 : 12) !== track) continue;
    const shown = {
      w: fields.getUint32(isLong ? 88 : 76) / 65536,
      h: fields.getUint32(isLong ? 92 : 80) / 65536,
    };
    const descriptions = await find(file, box, ['mdia', 'minf', 'stbl', 'stsd']);
    if (!descriptions) return null;
    // A version, the number of descriptions, and then the first one: its header and 78
    // bytes for every kind of video.
    const first = descriptions.from + 8;
    const size = await read(file, first, 4);
    if (size.byteLength < 4) return null;
    let area: Rect | null = null;
    let ratio: number | null = null;
    for await (const child of boxes(file, first + 86, Math.min(first + size.getUint32(0), descriptions.to))) {
      const data = await read(file, child.from, Math.min(child.to - child.from, 32));
      if (child.name === 'clap' && data.byteLength === 32) {
        // The size and how far its middle is from the middle of the picture.
        const value = (at: number) => data.getInt32(at) / data.getInt32(at + 4);
        const [w, h, right, down] = [value(0), value(8), value(16), value(24)];
        const left = (width - w!) / 2 + right!;
        const top = (height - h!) / 2 + down!;
        area = crop(left, top, left + w!, top + h!, width, height);
      } else if (child.name === 'pasp' && data.byteLength >= 8) {
        const value = data.getUint32(0) / data.getUint32(4);
        if (value > 0 && Number.isFinite(value)) ratio = value;
      }
    }
    if (ratio === null && shown.w > 0 && shown.h > 0) {
      // Then players take the shape from the size of the track. Some programs write that
      // size as it is before the crop or after the rotation.
      const { w, h } = area ?? { w: width, h: height };
      const isUsual = [w / h, width / height, height / width].some(
        (shape) => Math.abs(shown.w / shown.h / shape - 1) < 0.01,
      );
      if (!isUsual) ratio = shown.w / shown.h / (w / h);
    }
    return { crop: area, ratio };
  }
  return null;
}

// Matroska and WebM

const SEGMENT = 0x18538067;
/** Tells where the other elements are. */
const SEEK_HEAD = 0x114d9b74;
const SEEK = 0x4dbb;
const SEEK_ID = 0x53ab;
const SEEK_POSITION = 0x53ac;
const CLUSTER = 0x1f43b675;
const TRACKS = 0x1654ae6b;
const TRACK = 0xae;
const TRACK_NUMBER = 0xd7;
const VIDEO = 0xe0;
const CROP_BOTTOM = 0x54aa;
const CROP_TOP = 0x54bb;
const CROP_LEFT = 0x54cc;
const CROP_RIGHT = 0x54dd;
const DISPLAY_WIDTH = 0x54b0;
const DISPLAY_HEIGHT = 0x54ba;
const DISPLAY_UNIT = 0x54b2;
/** The display size says nothing about the shape. */
const UNIT_UNKNOWN = 4;

interface Element {
  id: number;
  /** Where the content starts and how long it is, `Infinity` if the file does not say. */
  from: number;
  size: number;
}

/** Reads an element's header. */
function element(data: DataView, at: number): Element | null {
  const width = (position: number) =>
    position < data.byteLength ? Math.clz32(data.getUint8(position)) - 23 : 9;
  const idWidth = width(at);
  const sizeWidth = width(at + idWidth);
  if (idWidth > 4 || sizeWidth > 8 || at + idWidth + sizeWidth > data.byteLength) return null;
  let id = 0;
  for (let i = 0; i < idWidth; i++) id = id * 256 + data.getUint8(at + i);
  let size = data.getUint8(at + idWidth) & (0xff >> sizeWidth);
  let isUnknown = size === 0xff >> sizeWidth;
  for (let i = 1; i < sizeWidth; i++) {
    const byte = data.getUint8(at + idWidth + i);
    size = size * 256 + byte;
    isUnknown &&= byte === 0xff;
  }
  return { id, from: at + idWidth + sizeWidth, size: isUnknown ? Infinity : size };
}

function children(data: DataView, from = 0): Map<number, DataView[]> {
  const found = new Map<number, DataView[]>();
  for (let at = from; at < data.byteLength; ) {
    const child = element(data, at);
    if (!child) break;
    const size = Math.min(child.size, data.byteLength - child.from);
    const content = new DataView(data.buffer, data.byteOffset + child.from, size);
    const list = found.get(child.id);
    if (list) list.push(content);
    else found.set(child.id, [content]);
    at = child.from + size;
  }
  return found;
}

async function readMatroska(file: Blob, track: number, width: number, height: number): Promise<Shape | null> {
  const next = async (at: number) => {
    const found = element(await read(file, at, 12), 0);
    return found && { ...found, from: at + found.from };
  };
  let segment = 0;
  let tracksAt: number | null = null;
  let at = 0;
  while (at < file.size) {
    const found = await next(at);
    if (!found) return null;
    if (found.id === SEGMENT) {
      at = segment = found.from;
      continue;
    }
    if (found.id === SEEK_HEAD && found.size <= MOST_BYTES) {
      for (const entry of children(await read(file, found.from, found.size)).get(SEEK) ?? []) {
        const fields = children(entry);
        const position = number(fields, SEEK_POSITION);
        if (number(fields, SEEK_ID) === TRACKS && position !== null) tracksAt = segment + position;
      }
    }
    if (found.id === CLUSTER) {
      // Programs that add a crop later move the tracks to the end of the file.
      if (tracksAt === null || tracksAt <= at) return null;
      at = tracksAt;
      continue;
    }
    if (found.id !== TRACKS) {
      at = found.from + found.size;
      continue;
    }
    if (found.size > MOST_BYTES) return null;
    const tracks = children(await read(file, found.from, found.size)).get(TRACK) ?? [];
    for (const entry of tracks) {
      const fields = children(entry);
      if (number(fields, TRACK_NUMBER) !== track) continue;
      const video = fields.get(VIDEO)?.[0];
      if (!video) return null;
      const values = children(video);
      const area = crop(
        number(values, CROP_LEFT) ?? 0,
        number(values, CROP_TOP) ?? 0,
        width - (number(values, CROP_RIGHT) ?? 0),
        height - (number(values, CROP_BOTTOM) ?? 0),
        width,
        height,
      );
      const [w, h] = area ? [area.w, area.h] : [width, height];
      let ratio: number | null = null;
      if (number(values, DISPLAY_UNIT) !== UNIT_UNKNOWN) {
        const value = (number(values, DISPLAY_WIDTH) ?? w) / (number(values, DISPLAY_HEIGHT) ?? h) / (w / h);
        if (value > 0 && Number.isFinite(value)) ratio = value;
      }
      return { crop: area, ratio };
    }
    return null;
  }
  return null;
}

/** The value of the first element with this id. */
function number(elements: Map<number, DataView[]>, id: number): number | null {
  const data = elements.get(id)?.[0];
  if (!data) return null;
  let value = 0;
  for (let i = 0; i < data.byteLength; i++) value = value * 256 + data.getUint8(i);
  return value;
}

// Transport streams

/** Enough for the list of streams, which comes several times a second. */
const MOST_STREAM_BYTES = 4 * 1024 * 1024;
const SYNC = 0x47;

/** The kinds of sound that Mediabunny reads, by the number in the list of streams. */
const KNOWN = [0x03, 0x04, 0x0f, 0x81, 0x82, 0x87, 0x8a];
/** Those that it leaves out. */
const UNKNOWN: Record<number, string> = { 0x11: 'AAC-LATM', 0x83: 'TrueHD' };
/** On Blu-ray discs, more numbers stand for sound. */
const KNOWN_ON_DISC = [0x85, 0x86];
const UNKNOWN_ON_DISC: Record<number, string> = { 0x80: 'Blu-ray PCM', 0x84: 'E-AC-3' };
/** The same for private streams, whose descriptors say what they are. */
const PRIVATE = 0x06;
const KNOWN_TAGS = [0x6a, 0x7a, 0x7b, 0xcc];
const REGISTRATION = 0x05;
const REGISTERED: Record<string, string> = { 'AC-3': 'AC-3', BSSD: 'PCM', EAC3: 'E-AC-3', Opus: 'Opus', fLaC: 'FLAC' };

/**
 * What the first sound in a transport stream is, if Mediabunny leaves it out. It does not
 * tell, and would play the second one or none.
 */
export async function readUnknownSound(file: Blob): Promise<string | null> {
  const data = new Uint8Array((await read(file, 0, MOST_STREAM_BYTES)).buffer);
  const stride = [188, 192, 204].find((stride) => firstPacket(data, stride) >= 0);
  if (!stride) return null;
  const programs = table(data, stride, 0, 0);
  if (!programs) return null;
  // Number 0 is no program. Mediabunny only reads the first one, too.
  let at = 8;
  while (at + 4 <= programs.length && !programs[at] && !programs[at + 1]) at += 4;
  const list = at + 4 <= programs.length ? table(data, stride, pid(programs, at + 2), 2) : null;
  if (!list || list.length < 12) return null;

  const infoEnd = 12 + (((list[10]! & 0x0f) << 8) | list[11]!);
  const isDisc = descriptors(list, 12, infoEnd).some(({ tag, text }) => tag === REGISTRATION && /^HD(MV|PR)/.test(text));
  for (at = infoEnd; at + 5 <= list.length; ) {
    const type = list[at]!;
    const end = at + 5 + (((list[at + 3]! & 0x0f) << 8) | list[at + 4]!);
    if (KNOWN.includes(type) || (isDisc && KNOWN_ON_DISC.includes(type))) return null;
    const name = UNKNOWN[type] ?? (isDisc ? UNKNOWN_ON_DISC[type] : undefined);
    if (name) return name;
    if (type === PRIVATE) {
      const tags = descriptors(list, at + 5, end);
      const registered = tags.find(({ tag }) => tag === REGISTRATION)?.text.slice(0, 4) ?? '';
      if (registered.startsWith('DTS') || tags.some(({ tag }) => KNOWN_TAGS.includes(tag))) return null;
      if (REGISTERED[registered]) return REGISTERED[registered];
    }
    at = end;
  }
  return null;
}

/** Where the first packet starts if packets are so far apart, or -1. */
function firstPacket(data: Uint8Array, stride: number): number {
  for (let at = 0; at < stride; at++) {
    if ([0, 1, 2, 3, 4].every((index) => data[at + index * stride] === SYNC)) return at;
  }
  return -1;
}

const pid = (data: Uint8Array, at: number) => ((data[at]! & 0x1f) << 8) | data[at + 1]!;

/** Collects a table from the packets of one stream. Leaves out its checksum. */
function table(data: Uint8Array, stride: number, stream: number, id: number): Uint8Array | null {
  let bytes: number[] | null = null;
  for (let at = firstPacket(data, stride); at + 188 <= data.length; at += stride) {
    const flags = data[at + 3]!;
    if (data[at] !== SYNC || pid(data, at + 1) !== stream || !(flags & 0x10)) continue;
    let from = at + 4 + (flags & 0x20 ? 1 + data[at + 4]! : 0);
    if (data[at + 1]! & 0x40) {
      // A table starts here, after what is left of the one before.
      from += 1 + (data[from] ?? 0);
      bytes = [];
    }
    if (!bytes) continue;
    bytes.push(...data.subarray(from, Math.max(at + 188, from)));
    const size = 3 + (((bytes[1]! & 0x0f) << 8) | bytes[2]!);
    if (bytes.length < 3 || bytes.length < size) continue;
    if (bytes[0] === id) return Uint8Array.from(bytes.slice(0, Math.max(size - 4, 0)));
    bytes = null;
  }
  return null;
}

function descriptors(data: Uint8Array, from: number, to: number): { tag: number; text: string }[] {
  const found = [];
  for (let at = from; at + 2 <= Math.min(to, data.length); at += 2 + data[at + 1]!) {
    const content = data.subarray(at + 2, at + 2 + data[at + 1]!);
    found.push({ tag: data[at]!, text: String.fromCharCode(...content) });
  }
  return found;
}
