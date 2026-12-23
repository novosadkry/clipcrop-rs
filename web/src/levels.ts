// The codec strings of WebCodecs. They name a level, which tells a player what it has to
// cope with. Browsers do not work it out, and some write a wrong one into the file. Pure.
import type { Codec } from './messages.ts';

/** Macroblocks per second and in a picture, and bits per second for the High profile. */
const AVC: [level: number, rate: number, size: number, bitrate: number][] = [
  [10, 1485, 99, 80e3],
  [11, 3000, 396, 240e3],
  [12, 6000, 396, 480e3],
  [13, 11880, 396, 960e3],
  [20, 11880, 396, 2.5e6],
  [21, 19800, 792, 5e6],
  [22, 20250, 1620, 5e6],
  [30, 40500, 1620, 12.5e6],
  [31, 108000, 3600, 17.5e6],
  [32, 216000, 5120, 25e6],
  [40, 245760, 8192, 25e6],
  [41, 245760, 8192, 62.5e6],
  [42, 522240, 8704, 62.5e6],
  [50, 589824, 22080, 168.75e6],
  [51, 983040, 36864, 300e6],
  [52, 2073600, 36864, 300e6],
  [60, 4177920, 139264, 300e6],
  [61, 8355840, 139264, 600e6],
  [62, 16711680, 139264, 1000e6],
];

/** Pixels per second and in a picture, and bits per second for the Main and High tier. */
const HEVC: [level: number, rate: number, size: number, main: number, high: number][] = [
  [30, 552960, 36864, 128e3, 0],
  [60, 3686400, 122880, 1.5e6, 0],
  [63, 7372800, 245760, 3e6, 0],
  [90, 16588800, 552960, 6e6, 0],
  [93, 33177600, 983040, 10e6, 0],
  [120, 66846720, 2228224, 12e6, 30e6],
  [123, 133693440, 2228224, 20e6, 50e6],
  [150, 267386880, 8912896, 25e6, 100e6],
  [153, 534773760, 8912896, 40e6, 160e6],
  [156, 1069547520, 8912896, 60e6, 240e6],
  [180, 1069547520, 35651584, 60e6, 240e6],
  [183, 2139095040, 35651584, 120e6, 480e6],
  [186, 4278190080, 35651584, 240e6, 800e6],
];

/** The same with the longest sides. */
const AV1: [level: number, rate: number, size: number, w: number, h: number, main: number, high: number][] = [
  [0, 4423680, 147456, 2048, 1152, 1.5e6, 0],
  [1, 8363520, 278784, 2816, 1584, 3e6, 0],
  [4, 19975680, 665856, 4352, 2448, 6e6, 0],
  [5, 31950720, 1065024, 5504, 3096, 10e6, 0],
  [8, 70778880, 2359296, 6144, 3456, 12e6, 30e6],
  [9, 141557760, 2359296, 6144, 3456, 20e6, 50e6],
  [12, 267386880, 8912896, 8192, 4352, 30e6, 100e6],
  [13, 534773760, 8912896, 8192, 4352, 40e6, 160e6],
  [14, 1069547520, 8912896, 8192, 4352, 60e6, 240e6],
  [16, 1069547520, 35651584, 16384, 8704, 60e6, 240e6],
  [17, 2139095040, 35651584, 16384, 8704, 100e6, 480e6],
  [18, 4278190080, 35651584, 16384, 8704, 160e6, 800e6],
];

/** One limit for both sides, and one for the bits per second. */
const VP9: [level: number, rate: number, size: number, side: number, bitrate: number][] = [
  [10, 829440, 36864, 512, 200e3],
  [11, 2764800, 73728, 768, 800e3],
  [20, 4608000, 122880, 960, 1.8e6],
  [21, 9216000, 245760, 1344, 3.6e6],
  [30, 20736000, 552960, 2048, 7.2e6],
  [31, 36864000, 983040, 2752, 12e6],
  [40, 83558400, 2228224, 4160, 18e6],
  [41, 160432128, 2228224, 4160, 30e6],
  [50, 311951360, 8912896, 8384, 60e6],
  [51, 588251136, 8912896, 8384, 120e6],
  [52, 1176502272, 8912896, 8384, 180e6],
  [60, 1176502272, 35651584, 16832, 180e6],
  [61, 2353004544, 35651584, 16832, 240e6],
  [62, 4706009088, 35651584, 16832, 480e6],
];

/**
 * Names the lowest level that is enough, or the highest one if none is. A `bitrate` of 0
 * means that it is not known.
 */
export function codecString(codec: Exclude<Codec, 'gif'>, w: number, h: number, fps: number, bitrate = 0): string {
  const size = w * h;
  const rate = size * fps;
  switch (codec) {
    case 'avc': {
      const [across, down] = [Math.ceil(w / 16), Math.ceil(h / 16)];
      const blocks = across * down;
      const [level] =
        AVC.find(
          ([, mostRate, mostSize, mostBits]) =>
            blocks <= mostSize && Math.max(across, down) ** 2 <= 8 * mostSize && blocks * fps <= mostRate && bitrate <= mostBits,
        ) ?? AVC.at(-1)!;
      return `avc1.6400${level.toString(16).padStart(2, '0')}`;
    }
    case 'hevc': {
      const [level, , , main] =
        HEVC.find(
          ([, mostRate, mostSize, main, high]) =>
            size <= mostSize && Math.max(w, h) ** 2 <= 8 * mostSize && rate <= mostRate && bitrate <= Math.max(main, high),
        ) ?? HEVC.at(-1)!;
      return `hvc1.1.6.${bitrate <= main ? 'L' : 'H'}${level}.B0`;
    }
    case 'av1': {
      const [level, , , , , main] =
        AV1.find(
          ([, mostRate, mostSize, mostW, mostH, main, high]) =>
            size <= mostSize && w <= mostW && h <= mostH && rate <= mostRate && bitrate <= Math.max(main, high),
        ) ?? AV1.at(-1)!;
      return `av01.0.${String(level).padStart(2, '0')}${bitrate <= main ? 'M' : 'H'}.08`;
    }
    case 'vp9': {
      const [level] =
        VP9.find(
          ([, mostRate, mostSize, side, mostBits]) =>
            size <= mostSize && rate <= mostRate && Math.max(w, h) <= side && bitrate <= mostBits,
        ) ?? VP9.at(-1)!;
      return `vp09.00.${level}.08`;
    }
  }
}
