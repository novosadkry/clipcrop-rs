// Makes the test clips with FFmpeg, because videos are not kept in Git.
import { execFile } from 'node:child_process';
import { appendFileSync, existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { promisify } from 'node:util';

const run = promisify(execFile);
const FOLDER = fileURLToPath(new URL('clips/', import.meta.url));

export const clip = (name: string) => FOLDER + name;

/** How many binary digits of a picture's number are drawn into it. */
export const DIGITS = 10;

/** A picture with its number at the top, as white and black boxes, lowest digit first. */
export function numbered(size: string, rate: number | string): string {
  const boxes = Array.from(
    { length: DIGITS },
    (_, i) => `drawbox=x=iw*${i}/${DIGITS}:y=0:w=iw/${DIGITS}:h=ih/4:t=fill:color=white:enable='mod(floor(n/${2 ** i}),2)'`,
  );
  return `testsrc2=size=${size}:rate=${rate},drawbox=x=0:y=0:w=iw:h=ih/4:t=fill:color=black,${boxes.join()}`;
}

const lavfi = (source: string) => ['-f', 'lavfi', '-i', source];
const TONE = lavfi('sine=frequency=440:sample_rate=48000');
/** The value of each sample tells its time: a tenth of the seconds. */
const RAMP = lavfi("aevalsrc='t/10':sample_rate=48000");
/**
 * Short tones at `BURSTS`. Their distance is no whole number of seconds, so that sound
 * from another second does not look right.
 */
const BURST = lavfi("aevalsrc='if(lt(mod(t-0.3,1.07),0.03)*gte(t,0.3),0.8*sin(2*PI*1500*t),0)':sample_rate=48000");
export const BURSTS = Array.from({ length: 12 }, (_, index) => 0.3 + 1.07 * index);
const BT709 = ['-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709'];
const X264 = ['-c:v', 'libx264', '-preset', 'veryfast', '-crf', '14', '-pix_fmt', 'yuv420p'];
const H264 = [...X264, ...BT709];
/** Pictures at 60 fps for half a second every second, then one that stays. */
const UNEVEN = `${numbered('160x96', 60)},select='not(mod(n,60))+between(n,250,290)'`;
/** Red, green, blue and yellow, from the top left to the bottom right. */
export const QUARTERS =
  'color=red:size=160x90:rate=30[a];color=lime:size=160x90:rate=30[b];[a][b]hstack[top];' +
  'color=blue:size=160x90:rate=30[c];color=yellow:size=160x90:rate=30[d];[c][d]hstack[bottom];[top][bottom]vstack';
const quarters = [...lavfi(QUARTERS), '-t', '0.5', ...H264];

const SMALL = lavfi(numbered('160x96', 30));
const SIX = ['-t', '6', ...H264];
/** Overwrites one packet. */
const damage = (packet: number) => `noise=amount='if(eq(n,${packet}),1,0)'`;

type Make = string[] | ((made: (name: string) => Promise<string>) => Promise<string[] | void>);

/** FFmpeg's arguments, or a function that returns them or makes the clip itself. */
const CLIPS: Record<string, Make> = {
  // 30 fps with B-frames and a tone.
  'plain.mp4': [...lavfi(numbered('320x180', 30)), ...TONE, '-t', '4', ...H264, '-bf', '3', '-g', '45', '-c:a', 'aac'],
  // With its index at the front.
  'plain-front.mp4': async (made) => ['-i', await made('plain.mp4'), '-c', 'copy', '-movflags', '+faststart'],
  'silent.mp4': [...lavfi(numbered('320x180', 30)), '-t', '4', ...H264, '-bf', '3', '-g', '45'],
  // Uncompressed sound that tells its time.
  'ramp.mov': [...lavfi(numbered('320x180', 30)), ...RAMP, '-t', '4', ...H264, '-g', '30', '-c:a', 'pcm_f32le'],
  // Few keyframes, so that a seek takes a while.
  'slow.mp4': [...lavfi(numbered('640x360', 60)), ...TONE, '-t', '6', ...H264, '-g', '200', '-c:a', 'aac'],
  'two.mp4': [...lavfi(numbered('160x96', 2)), '-t', '8', ...H264],
  'ntsc.mp4': [...lavfi(numbered('320x180', '30000/1001')), ...TONE, '-t', '4', ...H264, '-bf', '3', '-c:a', 'aac'],
  'fast120.mp4': [...lavfi(numbered('160x96', 120)), '-t', '3', ...H264],
  'fast240.mp4': [...lavfi(numbered('160x96', 240)), '-t', '3', ...H264],
  'uneven.mp4': [...lavfi(UNEVEN), ...TONE, '-t', '8', '-fps_mode', 'passthrough', ...H264, '-c:a', 'aac'],
  'uneven-silent.mp4': [...lavfi(UNEVEN), '-t', '8', '-fps_mode', 'passthrough', ...H264],
  // A quarter of 60 pictures a second, and twice as many. Noise needs many bits.
  'sparse.mp4': [
    ...lavfi("testsrc2=size=640x360:rate=60,noise=alls=20:allf=t,select='lt(random(0),0.25)'"), '-t', '6', '-fps_mode', 'passthrough', ...H264,
  ],
  // Half a second of pictures at 60 fps, then a pause of 1.5 s.
  'pauses.mp4': [
    ...lavfi("testsrc2=size=640x360:rate=60,noise=alls=20:allf=t,select='lt(mod(n,120),30)'"), '-t', '8', '-fps_mode', 'passthrough', ...H264,
  ],
  'fast.mp4': [...lavfi('testsrc2=size=640x360:rate=120,noise=alls=20:allf=t'), '-t', '2', ...H264],
  // Every other step is 19 ms, with 45 fps on average.
  'too-fast.mp4': [
    ...lavfi(`${numbered('160x96', 48)},settb=1/90000,setpts='(floor(N/2)*0.044+mod(N\\,2)*0.019)/TB'`), '-t', '2',
    '-fps_mode', 'passthrough', '-enc_time_base', '1:90000', ...H264,
  ],
  // Six pictures at 60 fps, and the next one after 3 s.
  'pause.mp4': [
    ...lavfi(`${numbered('160x96', 60)},settb=1/90000,setpts='if(lt(N\\,6)\\,N/60\\,3)/TB'`), '-frames:v', '7',
    '-fps_mode', 'passthrough', '-enc_time_base', '1:90000', ...H264,
  ],
  'dark.mp4': [...lavfi('color=black:size=320x180:rate=30,drawbox=x=iw/2:color=0x0a0a0a:t=fill'), '-t', '0.5', ...H264],
  'one.mp4': [...lavfi(numbered('160x96', 25)), '-frames:v', '1', ...H264],
  'half.mp4': [...lavfi(numbered('160x96', 30)), ...TONE, '-t', '0.5', ...H264, '-c:a', 'aac'],
  // The sound goes on after the last picture.
  'long-sound.mp4': [...lavfi(`${numbered('160x96', 25)},trim=end_frame=100`), ...TONE, '-t', '4.5', ...H264, '-c:a', 'aac'],
  'long-sound.mkv': [...lavfi(`${numbered('160x96', 25)},trim=end_frame=100`), ...TONE, '-t', '4.5', ...H264, '-c:a', 'aac'],
  'late.mp4': ['-itsoffset', '1', ...lavfi(numbered('160x96', 30)), ...lavfi('sine=duration=4'), '-t', '4', '-fps_mode', 'passthrough', ...H264, '-c:a', 'aac'],
  'plain.mkv': async (made) => ['-i', await made('plain.mp4'), '-c', 'copy'],
  'silent.mkv': async (made) => ['-i', await made('silent.mp4'), '-c', 'copy'],
  'plain.ts': async (made) => ['-i', await made('plain.mp4'), '-c', 'copy'],
  // The clock starts at 20 s.
  'starts-at-20.mkv': async (made) => ['-i', await made('plain.mp4'), '-c', 'copy', '-output_ts_offset', '20'],
  'late-by-20ms.mkv': [
    ...lavfi(numbered('160x96', 30)), ...TONE, '-t', '4', '-vf', 'settb=1/1000,setpts=PTS+20',
    '-fps_mode', 'passthrough', '-enc_time_base', '1:1000', ...H264, '-c:a', 'pcm_s16le',
  ],
  'live.webm': [...lavfi(numbered('160x96', 30)), '-t', '1', '-c:v', 'libvpx-vp9', '-deadline', 'realtime', '-cpu-used', '8', '-live', '1'],
  // Cut without encoding, so that it keeps pictures that must not be seen.
  'cut.mp4': async (made) => ['-ss', '0.2', '-i', await made('plain.mp4'), '-c', 'copy'],
  // The default flags are on the second tracks.
  'two-tracks.mkv': [
    ...lavfi(numbered('160x96', 30)), ...lavfi('color=red:size=320x240:rate=30'),
    ...lavfi('sine=frequency=440'), ...lavfi('sine=frequency=1760'),
    '-map', '0', '-map', '1', '-map', '2', '-map', '3', '-t', '3', ...H264, '-c:a', 'aac',
    '-disposition:v:0', '0', '-disposition:v:1', 'default', '-disposition:a:0', '0', '-disposition:a:1', 'default',
  ],
  // 2 s of sound are missing after 1 s. The tone is 440 Hz before and 880 Hz after.
  'gap.mkv': async () => {
    const sound = lavfi("aevalsrc='0.5*sin(2*PI*t*if(lt(t,3),440,880))':sample_rate=48000:duration=6");
    const whole = await helper('gap-whole.mkv', [...lavfi(numbered('160x96', 30)), ...sound, '-t', '6', ...H264, '-c:a', 'aac']);
    return ['-i', whole, '-c', 'copy', '-bsf:a', "noise=drop='between(pts*tb,1,3)'"];
  },
  // The same with short tones, in every format.
  'gap-aac.mkv': (made) => withGap(made, 'aac.mkv'),
  'gap-aac.mp4': (made) => withGap(made, 'aac.mp4'),
  'gap-aac.ts': (made) => withGap(made, 'aac.ts'),
  'gap-opus.mkv': (made) => withGap(made, 'opus.mkv'),
  'gap-opus.webm': (made) => withGap(made, 'opus.webm'),
  'gap-mp3.mkv': (made) => withGap(made, 'mp3.mkv'),
  'gap-mp3.mp4': (made) => withGap(made, 'mp3.mp4'),
  'gap-mp3.ts': (made) => withGap(made, 'mp3.ts'),
  'gap-vorbis.mkv': (made) => withGap(made, 'vorbis.mkv'),
  'gap-flac.mkv': (made) => withGap(made, 'flac.mkv'),
  'aac.mkv': [...SMALL, ...BURST, ...SIX, '-c:a', 'aac'],
  'aac.mp4': [...SMALL, ...BURST, ...SIX, '-c:a', 'aac'],
  'aac.ts': [...SMALL, ...BURST, ...SIX, '-c:a', 'aac'],
  'opus.mkv': [...SMALL, ...BURST, ...SIX, '-c:a', 'libopus'],
  'opus.webm': [...SMALL, ...BURST, '-t', '6', '-c:v', 'libvpx-vp9', '-deadline', 'realtime', '-cpu-used', '8', '-c:a', 'libopus'],
  'mp3.mkv': [...SMALL, ...BURST, ...SIX, '-c:a', 'libmp3lame'],
  'mp3.mp4': [...SMALL, ...BURST, ...SIX, '-c:a', 'libmp3lame'],
  'mp3.ts': [...SMALL, ...BURST, ...SIX, '-c:a', 'libmp3lame'],
  'vorbis.mkv': [...SMALL, ...BURST, ...SIX, '-c:a', 'libvorbis'],
  'flac.mkv': [...SMALL, ...BURST, ...SIX, '-c:a', 'flac'],
  // The recording's sound card was 1 % too slow, so its packets are too far apart.
  'slow-card.mp4': async (made) => ['-i', await made('aac.mp4'), '-c', 'copy', '-bsf:a', 'setts=ts=TS*1.01'],
  // The sound of each part is a little longer than its pictures.
  'joined.mp4': async () => {
    const part = await helper('joined-part.mp4', [...SMALL, ...BURST, '-t', '1.2', ...H264, '-c:a', 'aac']);
    const list = clip('joined.txt');
    writeFileSync(list, `file '${part}'\n`.repeat(12));
    return ['-f', 'concat', '-safe', '0', '-i', list, '-c', 'copy'];
  },
  // Half as large after a second.
  'resized.ts': async () => {
    const parts = ['640x360', '320x180'].map((size) =>
      helper(`resized-${size}.ts`, [...lavfi(QUARTERS), '-t', '1', '-vf', `scale=${size.replace('x', ':')}`, ...H264]),
    );
    const list = clip('resized.txt');
    writeFileSync(list, (await Promise.all(parts)).map((part) => `file '${part}'\n`).join(''));
    return ['-f', 'concat', '-safe', '0', '-i', list, '-c', 'copy'];
  },
  'damaged-aac.mp4': async (made) => ['-i', await made('ramp-aac.mp4'), '-c', 'copy', '-bsf:a', damage(100)],
  'ramp-aac.mp4': [...SMALL, ...TONE, '-t', '4', ...H264, '-c:a', 'aac'],
  // The times of the sound jump from piece to piece, as in recordings of a browser.
  'jumpy.mkv': [
    ...SMALL, ...TONE, '-t', '4', ...H264, '-c:a', 'libopus', '-frame_duration', '60',
    '-bsf:a', 'setts=ts=PTS+if(N\\,if(mod(N\\,2)\\,576\\,-576)\\,0)',
  ],
  // 440 Hz in the middle, 1000 Hz at the back.
  'middle.mp4': [
    ...SMALL, ...lavfi("aevalsrc='0|0|0.4*sin(2*PI*440*t)|0.4*sin(2*PI*1000*t)':channel_layout=4.0:sample_rate=48000"),
    '-t', '2', ...H264, '-c:a', 'aac',
  ],
  'surround.mkv': [
    ...lavfi(numbered('160x96', 30)),
    // Speech is in the middle.
    ...lavfi("aevalsrc='0|0|0.5*sin(2*PI*440*t)':channel_layout=3.0:sample_rate=48000"),
    '-t', '2', ...H264, '-c:a', 'pcm_s16le',
  ],
  // Mediabunny leaves out the first sound of these.
  'latm.ts': [
    ...SMALL, ...TONE, ...lavfi('sine=frequency=1760'), '-map', '0', '-map', '1', '-map', '2', '-t', '1', ...H264,
    '-c:a:0', 'aac', '-c:a:1', 'mp2', '-mpegts_flags', 'latm',
  ],
  'opus.ts': [...SMALL, ...TONE, '-t', '1', ...H264, '-c:a', 'libopus'],
  'truehd.m2ts': [...SMALL, ...TONE, '-t', '1', ...H264, '-c:a', 'truehd', '-strict', '-2'],
  'ac3.ts': [...SMALL, ...TONE, '-t', '1', ...H264, '-c:a', 'ac3'],
  'ac3.mp4': [...lavfi(numbered('160x96', 30)), ...TONE, '-t', '2', ...H264, '-c:a', 'ac3'],

  // Pictures that players have to change.
  'quarters.mp4': quarters,
  'rotated90.mp4': async (made) => ['-display_rotation', '90', '-i', await made('quarters.mp4'), '-c', 'copy'],
  'rotated180.mp4': async (made) => ['-display_rotation', '180', '-i', await made('quarters.mp4'), '-c', 'copy'],
  'rotated270.mkv': async (made) => ['-display_rotation', '-90', '-i', await made('quarters.mp4'), '-c', 'copy'],
  'rotated45.mp4': async (made) => ['-display_rotation', '45', '-i', await made('quarters.mp4'), '-c', 'copy'],
  'mirrored.mp4': async (made) => ['-display_hflip', '-i', await made('quarters.mp4'), '-c', 'copy'],
  'flipped.mp4': async (made) => ['-display_vflip', '-i', await made('quarters.mp4'), '-c', 'copy'],
  'mirrored-rotated.mp4': async (made) => ['-display_rotation', '90', '-display_hflip', '-i', await made('quarters.mp4'), '-c', 'copy'],
  'wide-pixels.mp4': [...lavfi(QUARTERS), '-t', '0.5', '-vf', 'scale=720:480,setsar=32/27', ...H264],
  'tall-pixels.mkv': [...lavfi(QUARTERS), '-t', '0.5', '-vf', 'scale=720:480,setsar=8/9', ...H264],
  'wide-pixels.ts': [...lavfi(QUARTERS), '-t', '0.5', '-vf', 'scale=720:480,setsar=32/27', ...H264],
  // Half of it is see-through, the other half is not.
  'transparent.webm': [
    ...lavfi("color=white:size=160x96:rate=30,format=yuva420p,geq=lum='p(X,Y)':cb='p(X,Y)':cr='p(X,Y)':a='if(lt(X,W/2),0,255)'"),
    '-t', '0.5', '-c:v', 'libvpx-vp9', '-lossless', '1', '-auto-alt-ref', '0',
  ],
  'untagged.mp4': [...lavfi(QUARTERS), '-t', '0.5', '-vf', 'scale=640:360:out_color_matrix=bt601,setparams=colorspace=unknown', ...X264],
  'hdr.mp4': [
    // Firefox has no decoder for 10-bit H.264.
    ...lavfi(numbered('160x96', 30)), '-t', '0.5', '-c:v', 'libvpx-vp9', '-lossless', '1', '-pix_fmt', 'yuv420p10le',
    '-colorspace', 'bt2020nc', '-color_primaries', 'bt2020', '-color_trc', 'smpte2084',
  ],
  // The white of a normal picture, 203 cd/m2.
  'hdr-usual.mp4': [
    ...lavfi('testsrc2=size=640x360:rate=30'), '-t', '0.5',
    '-vf', 'format=gbrp,zscale=pin=bt709:tin=bt709:p=bt2020:t=smpte2084:m=bt2020nc:r=tv:npl=203,format=yuv420p10le',
    '-c:v', 'libvpx-vp9', '-crf', '10', '-b:v', '0', '-colorspace', 'bt2020nc', '-color_primaries', 'bt2020', '-color_trc', 'smpte2084',
  ],
  'hdr-turned.mp4': async (made) => ['-display_rotation', '180', '-i', await made('hdr.mp4'), '-c', 'copy'],
  'interlaced.ts': [
    ...lavfi(numbered('320x192', 30)), '-t', '3', ...H264, '-flags', '+ildct+ilme', '-x264-params', 'tff=1:keyint=30',
  ],
  // One keyframe a second. The packets are counted in the order of the file.
  'damaged-key.webm': async (made) => ['-i', await made('seconds.webm'), '-c', 'copy', '-bsf:v', damage(60)],
  'damaged-first.mp4': async (made) => ['-i', await made('seconds.mp4'), '-c', 'copy', '-bsf:v', damage(1)],
  'damaged.mp4': async (made) => ['-i', await made('seconds.mp4'), '-c', 'copy', '-bsf:v', damage(70)],
  'seconds.mp4': [...SMALL, '-t', '4', ...H264, '-g', '30', '-bf', '0'],
  'seconds.webm': [...SMALL, '-t', '4', '-c:v', 'libvpx-vp9', '-deadline', 'realtime', '-cpu-used', '8', '-g', '30'],
  // The file asks for less than the whole picture: 16 px less on the left, 48 px on the
  // right and 40 px in height, of which the first one leaves out 10 px at the top.
  'cropped.mp4': async (made) => cropMp4(await made('quarters.mp4'), 'cropped.mp4'),
  'cropped.mkv': async () => cropMatroska(await helper('quarters.mkv', quarters), 'cropped.mkv'),
  // As mkvpropedit leaves a file: the description of the tracks is at the end.
  'cropped-late.mkv': async (made) => moveTracks(await made('cropped.mkv'), 'cropped-late.mkv'),
  'cover.mp4': async (made) => [
    '-i', await helper('cover.jpg', [...lavfi('color=red:size=160x96'), '-frames:v', '1']), '-i', await made('silent.mp4'),
    '-map', '0', '-map', '1', '-c', 'copy', '-disposition:v:0', 'attached_pic',
  ],

  // Files that a browser cannot open.
  'clip.avi': [...lavfi('testsrc2=size=160x96'), '-t', '0.5', '-c:v', 'mpeg4'],
  'clip.flv': [...lavfi('testsrc2=size=160x96'), '-t', '0.5', '-c:v', 'flv'],
  'clip.mpg': [...lavfi('testsrc2=size=160x96'), '-t', '0.5', '-c:v', 'mpeg2video'],
  'clip.gif': [...lavfi('testsrc2=size=160x96'), '-t', '0.5'],
  'clip.wmv': [...lavfi('testsrc2=size=160x96'), '-t', '0.5', '-c:v', 'wmv2'],
  'mpeg2.mkv': [...lavfi('testsrc2=size=160x96'), '-t', '0.5', '-c:v', 'mpeg2video'],
  'prores.mov': [...lavfi('testsrc2=size=160x96'), '-t', '0.5', '-c:v', 'prores_ks'],
  'sound.m4a': [...TONE, '-t', '1', '-c:a', 'aac'],
  'tiny.mp4': [...lavfi('testsrc2=size=64x8'), '-t', '0.5', ...H264],
};

/** A file that is only needed to make another one. */
async function helper(name: string, options: string[]): Promise<string> {
  await run('ffmpeg', ['-y', '-v', 'error', ...options, clip(name)]);
  return clip(name);
}

// FFmpeg 6 cannot write a crop, so these put one in the place of something else.

/** Replaces the last boxes of the description, which are about colours and bitrates. */
function cropMp4(from: string, name: string): void {
  const bytes = readFileSync(from);
  const entry = bytes.indexOf('avc1', bytes.indexOf('stsd')) - 4;
  const start = bytes.indexOf('colr', entry) - 4;
  const end = entry + bytes.readUInt32BE(entry);
  bytes.fill(0, start, end);
  bytes.writeUInt32BE(40, start);
  bytes.write('clap', start + 4);
  // The size, and how far its middle is from the middle of the picture.
  [256, 1, 140, 1, -16, 1, -10, 1].forEach((value, i) => bytes.writeInt32BE(value, start + 8 + 4 * i));
  bytes.writeUInt32BE(end - start - 40, start + 40);
  bytes.write('free', start + 44);
  writeFileSync(clip(`part-${name}`), bytes);
}

/** Replaces the description of the colours, which has room for three sides. */
function cropMatroska(from: string, name: string): void {
  const bytes = readFileSync(from);
  const start = bytes.indexOf(Uint8Array.of(0x55, 0xb0));
  const crop = [0x54, 0xaa, 0x81, 40, 0x54, 0xcc, 0x81, 16, 0x54, 0xdd, 0x81, 48];
  bytes.set([...crop, 0xec, 0x81, 0], start);
  writeFileSync(clip(`part-${name}`), bytes);
}

/** Moves the element with the tracks behind the video. */
function moveTracks(from: string, name: string): void {
  const bytes = readFileSync(from);
  const segment = bytes.indexOf(Uint8Array.of(0x18, 0x53, 0x80, 0x67)) + 12;
  /** The end of an element with a name of 4 bytes. The first bits say how long its size is. */
  const end = (at: number) => {
    const length = Math.clz32(bytes[at + 4]!) - 23;
    return at + 4 + length + bytes.readUIntBE(at + 4, length) - 2 ** (7 * length);
  };
  const blank = (from: number, to: number) => {
    bytes.fill(0, from, to);
    bytes.set([0xec, 0x10], from);
    bytes.writeUIntBE(to - from - 5, from + 2, 3);
  };
  const start = bytes.indexOf(Uint8Array.of(0x16, 0x54, 0xae, 0x6b), end(segment));
  const tracks = Uint8Array.from(bytes.subarray(start, end(start)));
  blank(start, end(start));
  // The list of positions, with only the one of the tracks.
  blank(segment + 22, end(segment));
  bytes.set([0x91, 0x4d, 0xbb, 0x8e, 0x53, 0xab, 0x84, 0x16, 0x54, 0xae, 0x6b, 0x53, 0xac, 0x84], segment + 4);
  bytes.writeUInt32BE(bytes.length - segment, segment + 18);
  // The segment goes to the end of the file.
  bytes.set([0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff], segment - 8);
  writeFileSync(clip(`part-${name}`), bytes);
  appendFileSync(clip(`part-${name}`), tracks);
}

/** Leaves out the sound between 1 and 3 s. */
async function withGap(made: (name: string) => Promise<string>, name: string): Promise<string[]> {
  // The clock of a transport stream does not begin at 0.
  const from = name.endsWith('.ts') ? 1.4 : 0;
  return ['-copyts', '-i', await made(name), '-c', 'copy', '-bsf:a', `noise=drop='between(pts*tb,${1 + from},${3 + from})'`];
}

const making = new Map<string, Promise<string>>();

/** Makes a clip unless it is there. */
function made(name: string): Promise<string> {
  const make = async () => {
    const recipe = CLIPS[name]!;
    if (existsSync(clip(name))) return clip(name);
    const options = typeof recipe === 'function' ? await recipe(made) : recipe;
    // A half-written clip must not look like a finished one.
    const part = clip(`part-${name}`);
    if (options) await run('ffmpeg', ['-y', '-v', 'error', ...options, part]);
    renameSync(part, clip(name));
    return clip(name);
  };
  let promise = making.get(name);
  if (!promise) making.set(name, (promise = make()));
  return promise;
}

export async function makeClips(): Promise<void> {
  mkdirSync(FOLDER, { recursive: true });
  const names = Object.keys(CLIPS);
  const work = async () => {
    for (let name = names.shift(); name; name = names.shift()) await made(name);
  };
  await Promise.all([work(), work(), work()]);
}
