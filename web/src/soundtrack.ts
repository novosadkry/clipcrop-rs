// Encodes the sound of an export, exact to the sample. Runs in the export worker.
import {
  AudioSample,
  AudioSampleSource,
  EncodedAudioPacketSource,
  MkvOutputFormat,
  NullTarget,
  Output,
  Quality,
  type EncodedPacket,
} from 'mediabunny';
import type { Clip } from './clip.ts';
import { NOT_LOADED, type Order } from './messages.ts';
import { patience } from './patience.ts';
import { Resampler } from './resample.ts';
import { SoundReader } from './sound.ts';

/** How much sound is encoded at once, in seconds. */
const PIECE = 0.5;
/** Silence after the end, because some encoders keep the last samples to themselves. */
const PADDING = 4096;
/** The AAC encoder from FFmpeg never finishes some sounds. */
const PATIENCE = 20;
const HANGS = 'The sound could not be encoded. Turn it off with "Mute" and try again.';

interface Format {
  codec: 'aac' | 'opus';
  rate: number;
  channels: number;
  bitrate: number;
}

/**
 * Bitrates that every encoder takes. With more for one channel, FFmpeg's AAC encoder can
 * hang. Chrome's Opus encoder shifts the sound at other rates than 48000 Hz.
 */
function chooseFormat(order: Order, clip: Clip): Format {
  const sound = clip.info.sound!;
  const channels = Math.min(sound.channels, 2);
  if (order.container === 'webm') return { codec: 'opus', rate: 48000, channels, bitrate: 128_000 };
  const bitrate = channels === 1 ? 96_000 : order.bitrate === null ? 192_000 : 128_000;
  return { codec: 'aac', rate: sound.rate === 44100 ? 44100 : 48000, channels, bitrate };
}

export class Soundtrack {
  /** Belongs into the output. */
  readonly source: EncodedAudioPacketSource;
  readonly #format: Format;
  readonly #encoder: SoundEncoder;
  readonly #reader: SoundReader;
  readonly #resampler: Resampler | null;
  /** The first sample of the export in the clip. */
  readonly #from: number;
  readonly #length: number;
  #done = 0;

  /** `start` is where in the clip the export begins, in seconds. */
  static async create(clip: Clip, order: Order, start: number, length: number): Promise<Soundtrack> {
    const format = chooseFormat(order, clip);
    if (format.codec === 'aac' && !(await canEncodeAac(format))) {
      // It takes the place of the browser's own.
      const { registerAacEncoder } = await import('@mediabunny/aac-encoder').catch(() => {
        throw new Error(NOT_LOADED);
      });
      registerAacEncoder();
    }
    return new Soundtrack(clip, format, start, length);
  }

  private constructor(clip: Clip, format: Format, start: number, length: number) {
    const { rate } = clip.info.sound!;
    this.source = new EncodedAudioPacketSource(format.codec);
    this.#format = format;
    this.#reader = new SoundReader(clip);
    this.#resampler = rate === format.rate ? null : new Resampler(rate, format.rate);
    this.#from = Math.round(start * rate);
    this.#length = Math.max(Math.round(length * format.rate), 1);
    this.#encoder = new SoundEncoder(format, this.#length);
  }

  /** Encodes at least up to this time in the export, in seconds. */
  async encode(until: number): Promise<void> {
    const { rate } = this.#format;
    while (this.#done < Math.min(until * rate, this.#length)) {
      const count = Math.min(Math.round(PIECE * rate), this.#length - this.#done);
      const channels = await this.#read(this.#done, count);
      this.#done += count;
      await inTime(this.#encoder.add(channels, this.#done === this.#length));
      await this.#pass();
    }
  }

  async finish(): Promise<void> {
    await this.encode(Infinity);
    await inTime(this.#encoder.finish());
    await this.#pass();
    this.source.close();
  }

  async #pass(): Promise<void> {
    for (const packet of this.#encoder.take()) await this.source.add(packet, this.#encoder.meta);
  }

  async #read(first: number, count: number): Promise<Float32Array<ArrayBuffer>[]> {
    if (!this.#resampler) return this.#reader.read([{ from: this.#from + first, count }]);
    const needed = this.#resampler.needs(first, count);
    const channels = await this.#reader.read([{ from: this.#from + needed.from, count: needed.count }]);
    return channels.map((channel) => this.#resampler!.run(channel, first, count));
  }
}

/**
 * Lets Mediabunny encode for a file that nobody keeps, because it knows by how much each
 * encoder delays the sound. The packets are cut to length and go into the real file.
 */
class SoundEncoder {
  meta: EncodedAudioChunkMetadata | undefined;
  readonly #format: Format;
  readonly #output = new Output({ format: new MkvOutputFormat(), target: new NullTarget() });
  readonly #source: AudioSampleSource;
  #packets: EncodedPacket[] = [];
  #started: Promise<void> | null = null;
  #written = 0;

  /** `length` counts samples. */
  constructor(format: Format, length: number) {
    this.#format = format;
    const end = length / format.rate;
    this.#source = new AudioSampleSource({
      codec: format.codec,
      quality: new Quality({ bitrate: format.bitrate }),
      onEncodedPacket: (packet, meta) => {
        if (meta?.decoderConfig) this.meta ??= meta;
        const rest = end - packet.timestamp;
        // The rest is only padding.
        if (rest < 0.25 / format.rate) return;
        this.#packets.push(packet.duration > rest ? packet.clone({ duration: rest }) : packet);
      },
    });
    this.#output.addAudioTrack(this.#source);
  }

  async add(channels: Float32Array[], isLast: boolean): Promise<void> {
    await (this.#started ??= this.#output.start());
    const count = channels[0]!.length + (isLast ? PADDING : 0);
    const data = new Float32Array(count * channels.length);
    channels.forEach((channel, index) => data.set(channel, index * count));
    const { rate } = this.#format;
    const sample = new AudioSample({
      format: 'f32-planar',
      sampleRate: rate,
      numberOfChannels: channels.length,
      timestamp: this.#written / rate,
      data,
    });
    this.#written += count;
    try {
      await this.#source.add(sample);
    } finally {
      sample.close();
    }
  }

  async finish(): Promise<void> {
    await this.#output.finalize();
  }

  /** What was encoded since the last call. */
  take(): EncodedPacket[] {
    return this.#packets.splice(0);
  }
}

/**
 * Whether the browser's own AAC encoder works. Encodes a second with two clicks and looks
 * whether they come out at the same place.
 */
async function canEncodeAac(format: Format): Promise<boolean> {
  const { rate, channels: numberOfChannels, bitrate } = format;
  try {
    const { supported } = await AudioEncoder.isConfigSupported({
      codec: 'mp4a.40.2',
      sampleRate: rate,
      numberOfChannels,
      bitrate,
    });
    if (!supported) return false;
    const clicks = [Math.round(rate * 0.4), rate - 200];
    const sound = new Float32Array(rate);
    for (const at of clicks) for (let i = 0; i < 12; i++) sound[at + i] = 0.7 * Math.cos(i * 0.9) * (1 - i / 12);
    const encoder = new SoundEncoder(format, rate);
    const encode = async () => {
      await encoder.add(Array.from({ length: numberOfChannels }, () => sound), true);
      await encoder.finish();
      return decode(encoder.meta!.decoderConfig!, encoder.take(), rate);
    };
    const decoded = await inTime(encode(), 3);
    return clicks.every((at) => {
      const part = decoded.subarray(at - 150, at + 150).map(Math.abs);
      const loudest = part.indexOf(Math.max(...part));
      return part[loudest]! > 0.2 && Math.abs(loudest - 150) < 20;
    });
  } catch {
    return false;
  }
}

/** Decodes the first channel of packets. The result begins at the time 0. */
async function decode(config: AudioDecoderConfig, packets: EncodedPacket[], length: number): Promise<Float32Array> {
  const result = new Float32Array(length);
  // Browsers count samples from the first packet, which comes before 0.
  let at = Math.round(packets[0]!.timestamp * config.sampleRate);
  const decoder = new AudioDecoder({
    output: (data) => {
      const part = new Float32Array(data.numberOfFrames);
      data.copyTo(part, { planeIndex: 0, format: 'f32-planar' });
      data.close();
      part.forEach((value, index) => (result[at + index] = value));
      at += part.length;
    },
    error: () => {},
  });
  decoder.configure(config);
  for (const packet of packets) decoder.decode(packet.toEncodedAudioChunk());
  await decoder.flush();
  decoder.close();
  return result;
}

async function inTime<T>(work: Promise<T>, seconds = PATIENCE): Promise<T> {
  let stopWaiting = () => {};
  const limit = new Promise<never>((_, reject) => {
    stopWaiting = patience(seconds, () => reject(new Error(HANGS)));
  });
  try {
    return await Promise.race([work, limit]);
  } finally {
    stopWaiting();
  }
}
