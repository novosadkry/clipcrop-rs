// The object that the egui shell calls. Plays a clip by path A or B and counts
// what was shown.
import { Schedule, framesPossible } from './schedule.js';

const schedule = new Schedule();
const state = {
  worker: null,
  canvas: null,
  below: null,
  path: 'A',
  autopilot: 0,
  info: null,
  times: [],
  picked: null,
  run: 0,
  playing: false,
  // When the video's time 0 was on the screen, since 1970 in ms.
  epoch: null,
  stats: null,
  lastViews: '',
  onError: () => {},
  crop: null,
  preview: null,
};

/** All but the durations are times when it happened, since 1970 in ms. */
function emptyStats() {
  return { shown: [], dropped: [], starved: [], ticks: [], pageTicks: [], painted: [], busy: [], uploads: [] };
}

const wallClock = () => performance.timeOrigin + performance.now();

function credit() {
  state.worker?.postMessage({ type: 'credit' });
}

globalThis.spikeEngine = {
  videoWidth: () => state.info?.width ?? 0,
  videoHeight: () => state.info?.height ?? 0,
  run: () => state.run,
  playing: () => state.playing,
  // By the clock, so that it moves as evenly on path B, which reports its frames
  // only now and then.
  position: () => (state.epoch === null ? 0 : ((wallClock() - state.epoch) / 1000) % state.info.length),
  duration: () => state.info?.length ?? 0,
  path: () => state.path,
  autopilot: () => state.autopilot,
  report(x, y, w, h, preview) {
    state.crop = { x, y, w, h };
    state.preview = Array.from(preview);
  },
  beginFrame() {
    const { stats } = state;
    state.began = performance.now();
    if (!state.playing || state.path !== 'A') return;
    // The time this frame was scheduled for, which does not jitter.
    const now = document.timeline.currentTime;
    state.wall = now + performance.timeOrigin;
    const { item, late, starved } = schedule.pick(now);
    for (const { frame } of late) {
      frame.close();
      stats.dropped.push(state.wall);
      credit();
    }
    if (starved) stats.starved.push(state.wall);
    if (schedule.start !== null) state.epoch = schedule.start + performance.timeOrigin;
    if (!item) return;
    if (state.picked) {
      // egui ran twice without painting.
      state.picked.frame.close();
      credit();
    }
    state.picked = item;
  },
  upload() {
    const { picked, gl, stats } = state;
    if (!picked) return;
    state.picked = null;
    const start = performance.now();
    gl.pixelStorei(gl.UNPACK_FLIP_Y_WEBGL, false);
    gl.pixelStorei(gl.UNPACK_PREMULTIPLY_ALPHA_WEBGL, false);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, picked.frame);
    gl.generateMipmap(gl.TEXTURE_2D);
    picked.frame.close();
    credit();
    stats.shown.push(state.wall);
    stats.uploads.push(performance.now() - start);
  },
  endFrame() {
    state.stats?.busy.push(performance.now() - state.began);
    state.stats?.painted.push(wallClock());
  },
  views(rects) {
    if (state.path !== 'B' || !state.worker) return;
    const views = [];
    for (let i = 0; i < rects.length; i += 8) views.push(Array.from(rects.subarray(i, i + 8)));
    const text = JSON.stringify(views);
    if (text === state.lastViews) return;
    state.lastViews = text;
    state.worker.postMessage({ type: 'views', views });
  },
};

/** Call once, after egui has started. */
export function attach(canvas, below, onError) {
  state.canvas = canvas;
  state.gl = canvas.getContext('webgl2');
  state.onError = onError;
  state.worker = new Worker(new URL('./decode.worker.js', import.meta.url), { type: 'module' });
  state.worker.onerror = (event) => onError(event.message || 'The decode worker failed.');
  state.worker.onmessage = ({ data }) => {
    if (data.type === 'error') state.onError(data.message);
    if (data.type === 'info') {
      state.info = data.info;
      state.times = data.times;
      state.opened?.(data.info);
    }
    if (data.type === 'frame') {
      // Without info, it is a late frame of the clip before.
      if (state.playing && state.info && state.path === 'A') schedule.push(data);
      else data.frame.close();
    }
    if (data.type === 'stats' && state.playing && state.info) {
      state.epoch = data.epoch;
      for (const [name, times] of Object.entries(data.news)) state.stats[name].push(...times);
    }
  };
  const offscreen = below.transferControlToOffscreen();
  state.worker.postMessage({ type: 'canvas', canvas: offscreen }, [offscreen]);
  const resize = () => state.worker.postMessage({
    type: 'size',
    width: Math.round(below.clientWidth * devicePixelRatio),
    height: Math.round(below.clientHeight * devicePixelRatio),
  });
  new ResizeObserver(resize).observe(below);
  const tick = (now) => {
    state.stats?.pageTicks.push(now + performance.timeOrigin);
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}

export function play(file, path, autopilot = 0) {
  stop();
  Object.assign(state, { path, autopilot, playing: true, run: state.run + 1, epoch: null, lastViews: '', info: null, stats: emptyStats() });
  return new Promise((resolve, reject) => {
    state.opened = resolve;
    const onError = state.onError;
    state.onError = (message) => {
      state.onError = onError;
      onError(message);
      reject(new Error(message));
    };
    state.worker.postMessage({ type: 'play', file, path });
  });
}

export function stop() {
  state.playing = false;
  state.stats = null;
  state.worker.postMessage({ type: 'stop' });
  for (const { frame } of schedule.clear()) frame.close();
  state.picked?.frame.close();
  state.picked = null;
}

/** For the automatic test. */
export const peek = () => ({ crop: state.crop, preview: state.preview, position: spikeEngine.position() });

const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

const WARM_UP = 1500;
const PAUSE = 400;
/** The shortest clip that does not start again during a measurement, which
 * would cost frames for a new decoder. In seconds. */
export const needed = (seconds) => Math.ceil((WARM_UP + 3 * (seconds * 1000 + PAUSE)) / 1000 + 1);

/** Plays one path for `seconds` in each phase and returns the numbers. */
export async function measure(file, path, seconds, onPhase, refreshRate = 60) {
  const opening = play(file, path);
  await Promise.race([opening, wait(30000).then(() => Promise.reject(new Error('The clip did not open in 30 seconds.')))]);
  // Leaves out the start, when decoder and shaders warm up.
  await wait(WARM_UP);
  const phases = {};
  for (const [autopilot, name] of [[0, 'playing'], [1, 'dragging the crop'], [2, 'zooming the result']]) {
    onPhase?.(name);
    state.autopilot = autopilot;
    state.stats.busy = [];
    state.stats.uploads = [];
    const start = wallClock();
    await wait(seconds * 1000);
    const end = wallClock();
    // The worker of path B reports its frames with a delay.
    const { busy, uploads } = { busy: state.stats.busy.slice(), uploads: state.stats.uploads.slice() };
    await wait(PAUSE);
    phases[name] = summarise({ ...state.stats, busy, uploads }, start, end, path, refreshRate);
  }
  state.autopilot = 0;
  stop();
  return phases;
}

function summarise(stats, start, end, path, refreshRate) {
  const within = (times) => times.filter((time) => time >= start && time < end);
  const shown = within(stats.shown).length;
  const seconds = (end - start) / 1000;
  const ticks = (path === 'A' ? stats.pageTicks : stats.ticks).filter((time) => time >= stats.shown[0]);
  // One frame may fall on either side of the start or the end.
  const due = framesPossible(state.times, state.info.length, ticks, refreshRate, start, end) - 1;
  const painted = within(stats.painted).length;
  const missed = (count, all) => round(Math.max(0, 100 * (1 - count / all)));
  return {
    shownFps: round(shown / seconds),
    // Frames that came too late, and frames the decoder never got to in time.
    missedPercent: missed(shown, due),
    // The crop box and the panels are drawn by egui, on path B apart from the
    // video. They must move smoothly too.
    pageFps: round(painted / seconds),
    pageMissedPercent: missed(painted, Math.floor(seconds * Math.min(60, refreshRate)) - 1),
    skipped: within(stats.dropped).length,
    starved: within(stats.starved).length,
    pageMs: spread(within(stats.pageTicks)),
    workerMs: stats.ticks.length > 1 ? spread(within(stats.ticks)) : undefined,
    eguiMs: percentiles(stats.busy),
    uploadMs: stats.uploads.length > 0 ? percentiles(stats.uploads) : undefined,
  };
}

const round = (value) => Math.round(value * 100) / 100;

/** The gaps between the times. */
function spread(times) {
  return percentiles(times.slice(1).map((time, i) => time - times[i]));
}

function percentiles(values) {
  const sorted = values.toSorted((a, b) => a - b);
  const at = (part) => round(sorted[Math.min(sorted.length - 1, Math.floor(sorted.length * part))] ?? NaN);
  return { median: at(0.5), p95: at(0.95), p99: at(0.99), max: at(1) };
}
