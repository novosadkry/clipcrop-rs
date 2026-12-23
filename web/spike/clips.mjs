// Makes the test clips with FFmpeg, because videos are not kept in Git.
import { execFileSync } from 'node:child_process';
import { existsSync, mkdirSync, renameSync } from 'node:fs';
import { join } from 'node:path';

const H264 = ['-c:v', 'libx264', '-pix_fmt', 'yuv420p', '-colorspace', 'bt709', '-color_primaries', 'bt709', '-color_trc', 'bt709'];
const picture = (size, rate) => ['-f', 'lavfi', '-i', `testsrc2=size=${size}:rate=${rate}`];

/** The clip that everybody measures: 30 s of 4K60 with B-frames and sound. */
const MEASURED = {
  'generated-4k60.mp4': [
    ...picture('3840x2160', 60), '-f', 'lavfi', '-i', 'sine=frequency=440:sample_rate=48000', '-t', '30',
    ...H264, '-preset', 'fast', '-crf', '33', '-bf', '2', '-g', '120', '-c:a', 'aac', '-b:a', '128k', '-movflags', '+faststart',
  ],
};
/** Small ones for test.mjs. */
const SMALL = {
  'small.mp4': [...picture('1280x720', 30), '-t', '3', ...H264, '-preset', 'fast', '-crf', '14', '-bf', '2', '-g', '45'],
  'redblue.mp4': ['-f', 'lavfi', '-i', 'color=red:size=640x240:rate=30[t];color=blue:size=640x240:rate=30[b];[t][b]vstack', '-t', '3', ...H264],
  'steady.mp4': [...picture('640x360', 30), '-t', '8', ...H264, '-preset', 'veryfast'],
  // Changes from 30 to 60 fps.
  'changing.mp4': [...picture('320x180', 60), '-t', '8', '-vf', "select='gte(t,4)+not(mod(n,2))'", '-fps_mode', 'vfr', ...H264, '-preset', 'veryfast'],
};

function make(folder, clips) {
  mkdirSync(folder, { recursive: true });
  for (const [name, options] of Object.entries(clips)) {
    const file = join(folder, name);
    if (existsSync(file)) continue;
    // A half-written clip must not look like a finished one.
    const part = join(folder, `part-${name}`);
    execFileSync('ffmpeg', ['-y', '-v', 'error', ...options, part], { stdio: 'inherit' });
    renameSync(part, file);
  }
}
export const makeMeasuredClip = (folder) => make(folder, MEASURED);
export const makeSmallClips = (folder) => make(folder, SMALL);
