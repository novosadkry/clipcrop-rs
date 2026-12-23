// Reads the clip's sound as plain numbers, any part of it. Runs in the worker.
import { AudioSample, AudioSampleSink, EncodedPacketSink, PCM_AUDIO_CODECS, type EncodedPacket } from 'mediabunny';
import type { Clip } from './clip.ts';
import type { Part } from './messages.ts';

/** Decoded sound is kept in pages of a second. */
type Page = Float32Array<ArrayBuffer>[];

/** Enough for loops of a minute and a half, about 35 MB in stereo. */
const MOST_PAGES = 90;
/**
 * How long before a page decoding starts, in seconds, or longer if the format needs it.
 * In some AAC files the high tones are only there after a while.
 */
const RUN_UP = 0.5;
/**
 * How far the times in the file may be from what the samples add up to, in seconds.
 * Files round them, and browsers record pieces of 60 ms with times that jump by 10 ms. If
 * it is more, sound is missing or a clock was slow. Half a piece is always too much for
 * one that is missing.
 */
const DRIFT = { least: 0.01, most: 0.03 };

export class SoundReader {
  readonly #clip: Clip;
  readonly #rate: number;
  readonly #channels: number;
  /** The last one used is at the end. */
  readonly #pages = new Map<number, Page>();
  /**
   * The piece that reaches into a page from the one before it: its time in the file, and
   * where it was put. Both pages must have it at the same sample, or there is a click.
   */
  readonly #joins = new Map<number, { time: number; at: number }>();
  /** Reading is done one after the other. */
  #last: Promise<unknown> = Promise.resolve();

  constructor(clip: Clip) {
    this.#clip = clip;
    this.#rate = clip.info.sound!.rate;
    this.#channels = Math.min(clip.info.sound!.channels, 2);
  }

  /** Silence where there is no sound. */
  read(parts: Part[]): Promise<Page> {
    const result = this.#last.then(() => this.#read(parts));
    this.#last = result.catch(() => {});
    return result;
  }

  async #read(parts: Part[]): Promise<Page> {
    const length = parts.reduce((sum, { count }) => sum + count, 0);
    const result = this.#silence(length);
    let written = 0;
    for (const { from, count } of parts) {
      for (let done = 0; done < count; ) {
        const at = from + done;
        const number = Math.floor(at / this.#rate);
        const offset = at - number * this.#rate;
        const some = Math.min(this.#rate - offset, count - done);
        const page = await this.#page(number);
        result.forEach((channel, index) => {
          channel.set(page[index]!.subarray(offset, offset + some), written);
        });
        done += some;
        written += some;
      }
    }
    return result;
  }

  async #page(number: number): Promise<Page> {
    let page = this.#pages.get(number);
    if (page) {
      this.#pages.delete(number);
    } else {
      page = this.#silence(this.#rate);
      if (number >= 0 && number < this.#clip.info.duration) {
        try {
          await this.#fill(number, page);
        } catch {
          // The file cannot be read right now. That may change, so forget this page.
          return page;
        }
      }
      const [oldest] = this.#pages.keys();
      if (this.#pages.size >= MOST_PAGES && oldest !== undefined) this.#pages.delete(oldest);
    }
    this.#pages.set(number, page);
    return page;
  }

  /** Puts every piece where its time in the file says. */
  async #fill(number: number, page: Page): Promise<void> {
    const rate = this.#rate;
    const [start, end] = [number * rate, (number + 1) * rate];
    let layout: string[] | undefined;
    let expected: number | null = null;
    for await (const { sample, places } of this.#decode(number)) {
      layout ??= places;
      const time = sample.timestamp;
      const length = Math.round((sample.numberOfFrames * rate) / sample.sampleRate);
      let at = Math.round((time - this.#clip.zero) * rate);
      const drift = Math.min(Math.max(length / 2, DRIFT.least * rate), DRIFT.most * rate);
      if (expected !== null && Math.abs(at - expected) <= drift) at = expected;
      const before = this.#joins.get(number);
      if (before?.time === time) at = before.at;
      if (at <= end && end < at + length) {
        const after = this.#joins.get(number + 1);
        // After a seek back, the next page was read before this one. Then it does not fit.
        if (after?.time !== time || after.at !== at) this.#pages.delete(number + 1);
        this.#joins.set(number + 1, { time, at });
      }
      this.#write(sample, page, at - start, layout);
      sample.close();
      expected = at + length;
    }
  }

  /**
   * Decodes a page and a little more on both sides. Mediabunny could do it, but it
   * trusts the times of the browser's decoder, which counts samples and does not notice
   * when some are missing.
   */
  async *#decode(number: number): AsyncGenerator<{ sample: AudioSample; places?: string[] }> {
    const audio = this.#clip.audio!;
    const from = number + this.#clip.zero;
    const codec = await audio.getCodec();
    if (codec && (PCM_AUDIO_CODECS as readonly string[]).includes(codec)) {
      for await (const sample of new AudioSampleSink(audio).samples(from)) {
        const time = sample.timestamp;
        yield { sample };
        if (time >= from + 1) return;
      }
      return;
    }

    const sink = new EncodedPacketSink(audio);
    const runUp = Math.max((await audio.getPreRollDuration()) ?? 0, RUN_UP);
    const first = (await sink.getPacket(from - runUp)) ?? (await sink.getFirstPacket());
    const config = await audio.getDecoderConfig();
    if (!first || !config) return;
    const packets: EncodedPacket[] = [];
    for await (const packet of sink.packets(first)) {
      packets.push(packet);
      if (packet.timestamp >= from + 1) break;
    }
    const places = codec === 'aac' && hasMiddle(config.description, first.data) ? ['L', 'R', 'C', 'B'] : undefined;
    // At the beginning, Vorbis gives nothing for the first packet, and Opus less.
    const silent = codec === 'vorbis' ? 1 : 0;
    let failures = 0;
    for (let rest = packets; rest.length > 0 && failures < 3; ) {
      const { pieces, isDamaged } = await decodeAll(config, rest);
      for (const [index, piece] of pieces.entries()) {
        const packet = rest[index + silent];
        const sample = new AudioSample(piece);
        if (packet) {
          const missing = codec === 'opus' && index === 0 ? Math.max(packet.duration - sample.duration, 0) : 0;
          sample.setTimestamp(packet.timestamp + missing);
          yield { sample, places };
        } else {
          sample.close();
        }
      }
      if (!isDamaged) return;
      // Go on after the packet that the decoder did not like.
      failures = pieces.length > 0 ? 0 : failures + 1;
      rest = rest.slice(pieces.length + silent + 1);
    }
  }

  /** `at` counts from the start of the page and can be before it. */
  #write(sample: AudioSample, page: Page, at: number, places?: string[]): void {
    const count = sample.numberOfFrames;
    // The rate can change in the middle of a transport stream.
    const step = sample.sampleRate / this.#rate;
    const from = Math.max(at, 0);
    const to = Math.min(at + Math.round(count / step), page[0]!.length);
    if (from >= to) return;
    const channels = Array.from({ length: sample.numberOfChannels }, (_, planeIndex) => {
      const plane = new Float32Array(count);
      sample.copyTo(plane, { planeIndex, format: 'f32-planar' });
      return plane;
    });
    const mixed = mixDown(channels, page.length, places);
    page.forEach((channel, index) => {
      const source = mixed[index]!;
      if (step === 1) channel.set(source.subarray(from - at, to - at), from);
      else for (let i = from; i < to; i++) channel[i] = source[Math.min(Math.floor((i - at) * step), count - 1)]!;
    });
  }

  #silence(length: number): Page {
    return Array.from({ length: this.#channels }, () => new Float32Array(length));
  }
}

/** Decodes packets in a row, up to the first one that is damaged. */
async function decodeAll(
  config: AudioDecoderConfig,
  packets: EncodedPacket[],
): Promise<{ pieces: AudioData[]; isDamaged: boolean }> {
  const pieces: AudioData[] = [];
  const decoder = new AudioDecoder({ output: (piece) => pieces.push(piece), error: () => {} });
  let isDamaged = false;
  try {
    decoder.configure(config);
    for (const packet of packets) decoder.decode(packet.toEncodedAudioChunk());
    await decoder.flush();
  } catch {
    isDamaged = true;
  }
  if (decoder.state !== 'closed') decoder.close();
  return { pieces, isDamaged };
}

/**
 * Whether 4 channels of AAC are left, right, middle and back. That is what the standard
 * means by "channel configuration 4". Files with other places have another number.
 */
function hasMiddle(description: AllowSharedBufferSource | undefined, packet: Uint8Array): boolean {
  if (!description) {
    // Every packet has a header, called ADTS.
    return (((packet[2]! & 1) << 2) | (packet[3]! >> 6)) === 4;
  }
  const bytes = ArrayBuffer.isView(description)
    ? new Uint8Array(description.buffer, description.byteOffset, description.byteLength)
    : new Uint8Array(description);
  return ((bytes[1] ?? 0) >> 3 & 15) === 4;
}

/** Where the channels go in stereo. The orders are those of WebCodecs. */
const LAYOUTS: Record<number, string[]> = {
  3: ['L', 'R', 'C'],
  4: ['L', 'R', 'SL', 'SR'],
  5: ['L', 'R', 'C', 'SL', 'SR'],
  6: ['L', 'R', 'C', 'LFE', 'SL', 'SR'],
  7: ['L', 'R', 'C', 'LFE', 'B', 'SL', 'SR'],
  8: ['L', 'R', 'C', 'LFE', 'SL', 'SR', 'SL', 'SR'],
};

/**
 * Mixes channels down to `wanted`, 1 or 2. Chrome only does so for 4 and 6 channels,
 * and otherwise drops everything after the second one. `places` replaces the usual
 * places of 4 channels.
 */
export function mixDown(channels: Float32Array[], wanted: number, places?: string[]): Float32Array[] {
  const [first, second] = channels;
  if (!first) return [];
  if (channels.length <= 2) return wanted === 1 ? [first] : [first, second ?? first];
  const layout = (channels.length === 4 && places) || (LAYOUTS[channels.length] ?? ['L', 'R']);
  return ['L', 'R'].slice(0, wanted).map((side) => {
    const mix = new Float32Array(first.length);
    channels.forEach((channel, index) => {
      const place = layout[index];
      const gain = place === side ? 1 : place === 'C' || place === 'B' || place === `S${side}` ? Math.SQRT1_2 : 0;
      if (gain) for (let i = 0; i < mix.length; i++) mix[i]! += channel[i]! * gain;
    });
    return mix;
  });
}
