// Opens a clip and decodes its first video track in order.
import { ALL_FORMATS, BlobSource, EncodedPacketSink, Input, VideoSampleSink } from './vendor/mediabunny.min.mjs';

/** Seconds from the start for which the time of every frame is read. */
const LISTED = 45;

export async function openClip(file) {
  const input = new Input({ source: new BlobSource(file), formats: ALL_FORMATS });
  const [track] = await input.getVideoTracks();
  if (!track) throw new Error('This file has no video track.');
  const config = await track.getDecoderConfig();
  if (!(await track.canDecode())) {
    throw new Error(`This browser cannot decode ${config?.codec ?? 'this video'}.`);
  }
  const stats = await track.computePacketStats(1800);
  const first = await track.getFirstTimestamp();
  // Recordings of games and phones often change their frame rate, so count real
  // frames instead of trusting an average.
  const times = [];
  for await (const packet of new EncodedPacketSink(track).packets(undefined, undefined, { metadataOnly: true })) {
    if (packet.timestamp - first > LISTED) break;
    times.push(packet.timestamp - first);
  }
  times.sort((a, b) => a - b);
  const gaps = times.slice(1).map((time, i) => time - times[i]).sort((a, b) => a - b);
  const gap = gaps[gaps.length >> 1];
  // MKV rounds times to milliseconds, so only the average gives the frame rate.
  const usual = gaps.filter((other) => Math.abs(other - gap) < gap * 0.2);
  const info = {
    megabytes: +(file.size / 1e6).toFixed(1),
    codec: config.codec,
    width: await track.getDisplayWidth(),
    height: await track.getDisplayHeight(),
    fps: +(usual.length / usual.reduce((sum, other) => sum + other, 0)).toFixed(2),
    isConstant: usual.length === gaps.length,
    megabitsPerSecond: +(stats.averageBitrate / 1e6).toFixed(1),
    first,
    length: (await track.computeDuration()) - first,
  };
  return { input, track, info, times, sink: new VideoSampleSink(track) };
}
