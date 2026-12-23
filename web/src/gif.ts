// Turns pictures into a GIF: one palette for the whole clip, an ordered dither, and only
// the part of each picture that changed. Pure. `gifenc` compresses and packs.
import { GIFEncoder } from 'gifenc/dist/gifenc.esm.js';

/** Stands for a transparent pixel, or one that stays as it is. Not a colour. */
const CLEAR = 255;
/** Pixels with less opacity become transparent. As in FFmpeg's `paletteuse`. */
const OPAQUE = 128;
/** How far red, green and blue can be from a colour of the palette that is as good. */
const CLOSE = 3;
/** Players slow down a picture that lasts only 1/100 s. */
const SHORTEST = 2;
/** The longest time that a picture can last, in 1/100 s. */
const LONGEST = 0xffff;

/** A GIF counts in 1/100 s. Rounds times and not lengths, so that errors do not add up. */
function hundredths(time: number): number {
  return Math.round(time * 100);
}

/**
 * When a GIF shows a picture that begins and ends at these times, after one that begins at
 * `before`. One that follows too soon has to wait, and is left out if the next one is due by
 * then.
 */
export function showAt(time: number, end: number, before: number): number | null {
  const soonest = hundredths(before) + SHORTEST;
  if (hundredths(time) >= soonest) return time;
  return hundredths(end) >= soonest + SHORTEST ? soonest / 100 : null;
}

type Colour = [number, number, number];

/** How many bits of red, green and blue tell colours apart. */
const DEPTH = 6;
const DROPPED = 8 - DEPTH;
const CELLS = 1 << (3 * DEPTH);

function cellOf(red: number, green: number, blue: number): number {
  return ((red >> DROPPED) << (2 * DEPTH)) | ((green >> DROPPED) << DEPTH) | (blue >> DROPPED);
}

/** Pass 1: counts colours and chooses the palette. */
export class Colours {
  readonly #counts = new Float64Array(CELLS);
  /** What the colours of each cell add up to. */
  readonly #sums = new Float64Array(3 * CELLS);
  #before: Uint32Array | null = null;

  /** Takes a picture in RGBA. Only what changed since the last one counts. */
  add(pixels: Uint32Array): void {
    const counts = this.#counts;
    const sums = this.#sums;
    const before = this.#before;
    for (let i = 0; i < pixels.length; i++) {
      const pixel = pixels[i]!;
      if ((before && pixel === before[i]) || pixel >>> 24 < OPAQUE) continue;
      const red = pixel & 255;
      const green = (pixel >>> 8) & 255;
      const blue = (pixel >>> 16) & 255;
      const cell = cellOf(red, green, blue);
      counts[cell]!++;
      sums[3 * cell]! += red;
      sums[3 * cell + 1]! += green;
      sums[3 * cell + 2]! += blue;
    }
    if (before) before.set(pixels);
    else this.#before = pixels.slice();
  }

  /** At most 255 colours, because one place is taken by `CLEAR`. */
  palette(): Colour[] {
    const cells: Cell[] = [];
    this.#counts.forEach((count, cell) => {
      if (count === 0) return;
      const mean = (channel: number) => this.#sums[3 * cell + channel]! / count;
      cells.push({ count, lab: toOklab(mean(0), mean(1), mean(2)) });
    });
    if (cells.length === 0) return [[0, 0, 0]];
    // Divides the box with the largest error, again and again.
    const boxes = [new Box(cells)];
    while (boxes.length < CLEAR) {
      const worst = boxes.reduce((a, b) => (b.error > a.error ? b : a));
      const parts = worst.divide();
      if (parts.length < 2) break;
      boxes.splice(boxes.indexOf(worst), 1, ...parts);
    }
    return boxes.map((box) => fromOklab(box.mean));
  }
}

interface Cell {
  count: number;
  lab: Colour;
}

/** Colours that become one. */
class Box {
  readonly #cells: Cell[];
  readonly #count: number;
  /** The direction in which the colours differ most. */
  readonly #axis: number;
  readonly mean: Colour;
  /** How far the colours are from the mean in that direction, squared and added up. */
  readonly error: number;

  constructor(cells: Cell[]) {
    let count = 0;
    const sums: Colour = [0, 0, 0];
    const squares: Colour = [0, 0, 0];
    for (const { count: weight, lab } of cells) {
      count += weight;
      for (const i of [0, 1, 2] as const) {
        sums[i] += lab[i] * weight;
        squares[i] += lab[i] ** 2 * weight;
      }
    }
    const errors = squares.map((square, i) => square - sums[i]! ** 2 / count);
    this.#cells = cells;
    this.#count = count;
    this.mean = sums.map((sum) => sum / count) as Colour;
    this.error = cells.length < 2 ? 0 : Math.max(...errors);
    this.#axis = errors.indexOf(Math.max(...errors));
  }

  /** Divides it where the errors of both parts are smallest, or not if all are the same. */
  divide(): Box[] {
    const axis = this.#axis;
    const mean = this.mean[axis]!;
    let [low, high] = [Infinity, -Infinity];
    for (const { lab } of this.#cells) {
      low = Math.min(low, lab[axis]!);
      high = Math.max(high, lab[axis]!);
    }
    if (low === high) return [this];
    const steps = 256;
    const step = ({ lab }: Cell) => Math.floor(((lab[axis]! - low) / (high - low)) * (steps - 1));
    const counts = new Float64Array(steps);
    const sums = new Float64Array(steps);
    for (const cell of this.#cells) {
      counts[step(cell)]! += cell.count;
      sums[step(cell)]! += (cell.lab[axis]! - mean) * cell.count;
    }
    let [best, border, count, sum] = [-1, 0, 0, 0];
    for (let i = 0; i < steps - 1; i++) {
      count += counts[i]!;
      sum += sums[i]!;
      const gain = sum ** 2 / count + sum ** 2 / (this.#count - count);
      if (gain > best) [best, border] = [gain, i];
    }
    return [
      new Box(this.#cells.filter((cell) => step(cell) <= border)),
      new Box(this.#cells.filter((cell) => step(cell) > border)),
    ];
  }
}

// Oklab: distances in it are close to what the eye sees. By Björn Ottosson.

const LINEAR = Float64Array.from({ length: 256 }, (_, i) => {
  const value = i / 255;
  return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
});

function linear(value: number): number {
  const below = Math.floor(value);
  const rest = value - below;
  return rest === 0 ? LINEAR[below]! : LINEAR[below]! * (1 - rest) + LINEAR[below + 1]! * rest;
}

function toOklab(red: number, green: number, blue: number): Colour {
  const [r, g, b] = [linear(red), linear(green), linear(blue)];
  const l = Math.cbrt(0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b);
  const m = Math.cbrt(0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b);
  const s = Math.cbrt(0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b);
  return [
    0.2104542553 * l + 0.793617785 * m - 0.0040720468 * s,
    1.9779984951 * l - 2.428592205 * m + 0.4505937099 * s,
    0.0259040371 * l + 0.7827717662 * m - 0.808675766 * s,
  ];
}

function fromOklab([light, a, b]: Colour): Colour {
  const l = (light + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (light - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (light - 0.0894841775 * a - 1.291485548 * b) ** 3;
  const rgb = [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
  return rgb.map((value) => {
    const encoded = value <= 0.0031308 ? value * 12.92 : 1.055 * value ** (1 / 2.4) - 0.055;
    return Math.round(255 * Math.min(Math.max(encoded, 0), 1));
  }) as Colour;
}

/** What to add to a pixel, by its place. The same as `bayer_scale=2` in FFmpeg. */
const BAYER = Int8Array.from({ length: 64 }, (_, i) => {
  const [x, y] = [i & 7, i >> 3];
  const both = x ^ y;
  const bit = (value: number, from: number, to: number) => ((value >> from) & 1) << to;
  const value = bit(x, 2, 0) | bit(both, 2, 1) | bit(x, 1, 2) | bit(both, 1, 3) | bit(x, 0, 4) | bit(both, 0, 5);
  return (value >> 2) - 8;
});

/** Finds the colours of the palette that take the place of a picture's own. */
class Mapper {
  readonly #palette: Colour[];
  readonly #labs: Colour[];
  /** The nearest colour for every cell, `CLEAR` where nobody asked yet. */
  readonly #nearest = new Uint8Array(CELLS).fill(CLEAR);

  constructor(palette: Colour[]) {
    this.#palette = palette;
    this.#labs = palette.map((colour) => toOklab(...colour));
    // Otherwise the middle of black's cell can be nearer to another dark colour.
    palette.forEach((colour, index) => (this.#nearest[cellOf(...colour)] = index));
  }

  /** Writes the index of every pixel's colour. Returns whether some are transparent. */
  map(pixels: Uint32Array, width: number, indices: Uint8Array): boolean {
    const reds = Uint8Array.from(this.#palette, (colour) => colour[0]);
    const greens = Uint8Array.from(this.#palette, (colour) => colour[1]);
    const blues = Uint8Array.from(this.#palette, (colour) => colour[2]);
    let hasHoles = false;
    for (let i = 0, y = 0; i < pixels.length; y++) {
      const row = (y & 7) << 3;
      for (let x = 0; x < width; x++, i++) {
        const pixel = pixels[i]!;
        if (pixel >>> 24 < OPAQUE) {
          indices[i] = CLEAR;
          hasHoles = true;
          continue;
        }
        const red = pixel & 255;
        const green = (pixel >>> 8) & 255;
        const blue = (pixel >>> 16) & 255;
        let index = this.#find(red, green, blue);
        // A dither would only add noise to a colour that the palette has. Without it a
        // plain area stays plain, which also takes less space.
        if (
          Math.abs(red - reds[index]!) > CLOSE ||
          Math.abs(green - greens[index]!) > CLOSE ||
          Math.abs(blue - blues[index]!) > CLOSE
        ) {
          const add = BAYER[row | (x & 7)]!;
          index = this.#find(clamp(red + add), clamp(green + add), clamp(blue + add));
        }
        indices[i] = index;
      }
    }
    return hasHoles;
  }

  #find(red: number, green: number, blue: number): number {
    const cell = cellOf(red, green, blue);
    const index = this.#nearest[cell]!;
    return index === CLEAR ? (this.#nearest[cell] = this.#search(red, green, blue)) : index;
  }

  /** The nearest colour for the middle of a cell. */
  #search(red: number, green: number, blue: number): number {
    const middle = (value: number) => ((value >> DROPPED) + 0.5) * (1 << DROPPED) - 0.5;
    const [light, a, b] = toOklab(middle(red), middle(green), middle(blue));
    let best = 0;
    let least = Infinity;
    this.#labs.forEach((lab, index) => {
      const distance = (lab[0] - light) ** 2 + (lab[1] - a) ** 2 + (lab[2] - b) ** 2;
      if (distance < least) [least, best] = [distance, index];
    });
    return best;
  }
}

function clamp(value: number): number {
  return value < 0 ? 0 : value > 255 ? 255 : value;
}

/** Pass 2: writes the file, picture by picture. */
export class GifWriter {
  readonly #width: number;
  readonly #height: number;
  readonly #palette: Colour[];
  readonly #mapper: Mapper;
  readonly #write: (bytes: Uint8Array<ArrayBuffer>) => void;
  readonly #encoder = GIFEncoder({ auto: false });
  /** What a player shows, `CLEAR` where nothing is. */
  readonly #shown: Uint8Array;
  readonly #next: Uint8Array;
  /** The changes that make up the last picture, `CLEAR` where nothing changes. */
  readonly #changes: Uint8Array;
  readonly #packed: Uint8Array;
  /** Where the changes of the last picture are. It waits until its length is known. */
  #waiting: Area | null = null;
  /** When it begins, in 1/100 s. */
  #start = 0;
  #isFirst = true;

  /** `write` has to use the bytes at once, because they are overwritten later. */
  constructor(width: number, height: number, palette: Colour[], write: (bytes: Uint8Array<ArrayBuffer>) => void) {
    this.#width = width;
    this.#height = height;
    this.#palette = palette;
    this.#mapper = new Mapper(palette);
    this.#write = write;
    const size = width * height;
    this.#shown = new Uint8Array(size).fill(CLEAR);
    this.#next = new Uint8Array(size);
    this.#changes = new Uint8Array(size);
    this.#packed = new Uint8Array(size);
  }

  /** Takes a picture in RGBA that is shown from `time` on, in seconds. */
  add(pixels: Uint32Array, time: number): void {
    const hasHoles = this.#mapper.map(pixels, this.#width, this.#next);
    const start = hundredths(time);
    if (this.#waiting) this.#finishPicture(this.#waiting, start - this.#start, hasHoles ? this.#newHoles() : null);
    this.#waiting = this.#compare();
    this.#start = start;
  }

  /** `end` is when the last picture ends, in seconds. */
  finish(end: number): void {
    if (this.#waiting) this.#finishPicture(this.#waiting, Math.max(hundredths(end) - this.#start, SHORTEST), null);
    this.#encoder.finish();
    this.#send();
  }

  /** Notes what the next picture changes. */
  #compare(): Area {
    const [width, height] = [this.#width, this.#height];
    const shown = this.#shown;
    const next = this.#next;
    const changes = this.#changes;
    const area = { left: width, top: height, right: 0, bottom: 0 };
    for (let i = 0, y = 0; y < height; y++) {
      let first = width;
      let last = -1;
      for (let x = 0; x < width; x++, i++) {
        const index = next[i]!;
        if (index === shown[i]) {
          changes[i] = CLEAR;
        } else {
          changes[i] = shown[i] = index;
          if (last < 0) first = x;
          last = x;
        }
      }
      if (last >= 0) grow(area, first, y, last);
    }
    // Players take the size of the first picture for the file's, and none can be empty.
    if (this.#isFirst) return { left: 0, top: 0, right: width, bottom: height };
    return area.right === 0 ? POINT : area;
  }

  /** Where the next picture is transparent and the last one is not. */
  #newHoles(): Area | null {
    const area = { left: this.#width, top: this.#height, right: 0, bottom: 0 };
    for (let i = 0, y = 0; y < this.#height; y++) {
      for (let x = 0; x < this.#width; x++, i++) {
        if (this.#next[i] === CLEAR && this.#shown[i] !== CLEAR) grow(area, x, y, x);
      }
    }
    return area.right === 0 ? null : area;
  }

  /** A GIF can only make pixels transparent by clearing a whole picture's area after it. */
  #finishPicture(changed: Area, length: number, holes: Area | null): void {
    let area = changed;
    while (length > LONGEST) {
      // Never leaves a rest that is too short.
      const part = LONGEST - SHORTEST;
      this.#writePicture(area, part, false);
      this.#changes.fill(CLEAR);
      area = POINT;
      length -= part;
    }
    if (!holes) return this.#writePicture(area, length, false);
    area = {
      left: Math.min(area.left, holes.left),
      top: Math.min(area.top, holes.top),
      right: Math.max(area.right, holes.right),
      bottom: Math.max(area.bottom, holes.bottom),
    };
    this.#writePicture(area, length, true);
    for (let y = area.top; y < area.bottom; y++) {
      this.#shown.fill(CLEAR, y * this.#width + area.left, y * this.#width + area.right);
    }
  }

  #writePicture({ left, top, right, bottom }: Area, length: number, clearsAfter: boolean): void {
    const width = right - left;
    const height = bottom - top;
    for (let y = 0; y < height; y++) {
      const from = (top + y) * this.#width + left;
      this.#packed.set(this.#changes.subarray(from, from + width), y * width);
    }
    const isFirst = this.#isFirst;
    if (isFirst) this.#encoder.writeHeader();
    this.#encoder.writeFrame(this.#packed.subarray(0, width * height), width, height, {
      first: isFirst,
      // One for the whole file. The rest is black.
      palette: isFirst ? Array.from({ length: 256 }, (_, i) => this.#palette[i] ?? [0, 0, 0]) : null,
      repeat: 0,
      delay: 10 * length,
      transparent: true,
      transparentIndex: CLEAR,
      dispose: clearsAfter ? 2 : 1,
    });
    this.#isFirst = false;
    if (!isFirst) {
      // `gifenc` puts every picture at the top left. The place follows 8 bytes about the
      // picture's length and one that marks the picture.
      const { buffer, byteOffset } = this.#encoder.bytesView();
      const view = new DataView(buffer, byteOffset);
      view.setUint16(9, left, true);
      view.setUint16(11, top, true);
    }
    this.#send();
  }

  #send(): void {
    this.#write(this.#encoder.bytesView());
    this.#encoder.reset();
  }
}

/** A part of a picture. `right` and `bottom` are exclusive. */
interface Area {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

/** For a picture that changes nothing. */
const POINT: Area = { left: 0, top: 0, right: 1, bottom: 1 };

/** Adds the pixels from `first` to `last` in a row. */
function grow(area: Area, first: number, y: number, last: number): void {
  area.left = Math.min(area.left, first);
  area.top = Math.min(area.top, y);
  area.right = Math.max(area.right, last + 1);
  area.bottom = Math.max(area.bottom, y + 1);
}
