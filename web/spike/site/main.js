import init, { start } from './shell/spike_shell.js';
import { encoderReport } from './encoders.js';
import { attach, measure, needed, peek, play, stop } from './playback.js';
import { openClip } from './source.js';

const $ = (id) => document.getElementById(id);
const EXPORT = { width: 1920, height: 1080 };
const LIMITS = { missedPercent: 1, timesRealTime: 2 };
// Of each playback phase. The automatic test asks for less.
const SECONDS = Number(new URLSearchParams(location.search).get('seconds')) || 8;
const EXPORT_LIMIT = 120;
let own = null;
let generated = null;

const problem = (text) => ($('problem').textContent = text);
function status(text) {
  $('status').textContent = text ?? '';
  $('status').classList.toggle('hidden', !text);
}
function showPage(visible) {
  $('page').classList.toggle('hidden', !visible);
  if (!visible) $('egui').focus({ preventScroll: true });
}

async function prepare() {
  if (!('VideoDecoder' in window) || !('VideoEncoder' in window)) {
    throw new Error('This browser has no WebCodecs, so it cannot run ClipCrop.');
  }
  const began = performance.now();
  await init();
  await start($('egui'));
  const startMs = Math.round(performance.now() - began);
  attach($('egui'), $('below'), problem);
  const answer = await fetch('./clips/generated-4k60.mp4');
  if (answer.ok) generated = new File([await answer.blob()], 'generated-4k60.mp4');
  const sizes = await fetch('./sizes.json').then((a) => a.json(), () => null);
  for (const id of ['run', 'tryA', 'tryB']) $(id).disabled = false;
  return { startMs, sizes };
}

/** How often the screen refreshes, from the time between animation frames. */
async function refreshRate() {
  const times = [];
  await new Promise((resolve) => {
    const tick = (now) => (times.push(now) < 90 ? requestAnimationFrame(tick) : resolve());
    requestAnimationFrame(tick);
  });
  const gaps = times.slice(1).map((time, i) => time - times[i]).toSorted((a, b) => a - b);
  // The average is exact enough to tell 59.94 from 60, but only without gaps
  // from missed refreshes.
  const usual = gaps.filter((gap) => Math.abs(gap / gaps[gaps.length >> 1] - 1) < 0.3);
  return Math.round((100 * 1000 * usual.length) / usual.reduce((sum, gap) => sum + gap)) / 100;
}

function graphicsCard() {
  const gl = document.createElement('canvas').getContext('webgl2');
  const names = gl?.getExtension('WEBGL_debug_renderer_info');
  return gl?.getParameter(names ? names.UNMASKED_RENDERER_WEBGL : gl.RENDERER) ?? 'no WebGL2';
}

export function exportOnce(options, onProgress) {
  return new Promise((resolve) => {
    const worker = new Worker(new URL('./export.worker.js', import.meta.url), { type: 'module' });
    let part = 0;
    const timer = setTimeout(() => finish({ error: `Stopped after ${EXPORT_LIMIT} seconds at ${Math.round(part * 100)} %.` }), EXPORT_LIMIT * 1000);
    const finish = (result) => {
      clearTimeout(timer);
      worker.terminate();
      resolve(result);
    };
    worker.onerror = (event) => finish({ error: event.message || 'The export worker failed.' });
    worker.onmessage = ({ data }) => {
      if (data.type === 'progress') {
        part = data.fraction;
        return onProgress?.(part);
      }
      const { type, message, ...result } = data;
      finish(type === 'error' ? { error: message } : result);
    };
    worker.postMessage({ ...EXPORT, ...options });
  });
}

/** Reads the facts about a clip. Fails if it cannot be measured. */
async function describe(file) {
  const { input, info } = await openClip(file);
  input.dispose?.();
  const least = needed(SECONDS);
  if (info.length < least) throw new Error(`This clip has ${info.length.toFixed(0)} seconds, but the test needs at least ${least}.`);
  return info;
}

async function measureClip(file, name, refreshRate) {
  const result = { clip: await describe(file), playback: {}, export: {} };
  for (const path of ['A', 'B']) {
    try {
      result.playback[path] = await measure(file, path, SECONDS, (phase) => status(`${name}: path ${path}, ${phase}`), refreshRate);
    } catch (error) {
      stop();
      result.playback[path] = { error: String(error?.message ?? error) };
    }
  }
  const quality = { bitrate: 20e6, bitrateMode: 'variable' };
  for (const [label, options] of [
    ['constant quality', { quality: { quantizer: 23, bitrate: 20e6 }, seconds: Math.min(30, SECONDS * 4) }],
    ['20 Mbit/s', { quality, seconds: Math.min(10, SECONDS * 1.25) }],
  ]) {
    result.export[label] = await exportOnce({ file, ...options }, (part) => status(`${name}: export, ${label}, ${Math.round(part * 100)} %`));
  }
  return result;
}

async function runAll() {
  problem('');
  $('results').replaceChildren();
  // While there is a status, Esc does nothing.
  status('Preparing');
  showPage(false);
  let hidden = document.hidden;
  const onHidden = () => (hidden = true);
  document.addEventListener('visibilitychange', onHidden);
  const report = {
    browser: navigator.userAgent,
    time: new Date().toISOString(),
    refreshRate: await refreshRate(),
    window: `${innerWidth}x${innerHeight} at ${devicePixelRatio}`,
    graphicsCard: graphicsCard(),
    egui: await ready,
    clips: {},
  };
  for (const [name, file] of [['generated', generated], ['own', own]]) {
    if (!file) continue;
    report.clips[name] = await measureClip(file, name === 'own' ? 'Your clip' : 'Generated clip', report.refreshRate);
    // If something hangs later, this much is safe.
    await save(report);
  }
  report.encoders = await encoderReport((name) => status(`Testing the encoders: ${name}`));
  document.removeEventListener('visibilitychange', onHidden);
  report.hidden = hidden;
  status(null);
  showPage(true);
  const file = await save(report);
  showResults(report, file);
  if (hidden) problem('The window was covered or minimised, so these numbers are wrong. Please measure again.');
  return report;
}

/** Returns the name of the saved file, or null. Only serve.mjs on this PC can
 * save. On a public site, nothing may be sent. */
async function save(report) {
  if (location.hostname !== 'localhost') return null;
  const answer = await fetch('./results', { method: 'POST', body: JSON.stringify(report, null, 1) }).catch(() => null);
  return answer?.ok ? answer.text() : null;
}

const facts = ({ width, height, fps, codec, megabitsPerSecond }) => `${width}x${height}, ${fps} fps, ${codec}, ${megabitsPerSecond} Mbit/s`;

/** Browsers accept a constant quality that they do not have. */
function qualityNote({ encoder }, { encoders }) {
  if (encoder?.mode !== 'quantizer') return ', but at 20 Mbit/s: no constant quality here';
  const { quantizer } = encoders.video['H.264'][encoder.hardware ? 'prefer-hardware' : 'prefer-software'];
  return quantizer === 'ignored' ? ', but this browser ignored the quality' : '';
}

/** A link that saves the results as a file. */
function download(report) {
  const text = new Blob([JSON.stringify(report, null, 1)], { type: 'application/json' });
  const name = /Edg\//.test(report.browser) ? 'edge' : /Firefox\//.test(report.browser) ? 'firefox' : /Chrome\//.test(report.browser) ? 'chrome' : 'other';
  const link = Object.assign(document.createElement('a'), {
    href: URL.createObjectURL(text),
    download: `clipcrop-${name}-${new Date(report.time).getTime()}.json`,
    textContent: 'Save the results as a file',
  });
  const line = document.createElement('p');
  line.append(link);
  return line;
}

/** The worst of all phases, for the video and for what egui draws around it. */
function worst(phases) {
  if (phases.error) return null;
  return Math.max(...Object.values(phases).map((phase) => Math.max(phase.missedPercent, phase.pageMissedPercent)));
}

function showResults(report, file) {
  const table = document.createElement('table');
  const row = (cells, tag = 'td') => {
    const line = table.insertRow();
    for (const cell of cells) {
      const [text, good] = Array.isArray(cell) ? cell : [cell];
      const element = document.createElement(tag);
      element.textContent = text;
      if (good !== undefined) element.className = good ? 'good' : 'bad';
      line.append(element);
    }
  };
  const note = (text) => Object.assign(document.createElement('p'), { textContent: text });
  const is60Hz = Math.abs(report.refreshRate - 60) <= 1;
  row(['Clip', 'Measured', 'Result', 'Limit'], 'th');
  for (const [name, { clip, playback, export: exports }] of Object.entries(report.clips)) {
    const title = `${name}, ${facts(clip)}`;
    for (const path of ['A', 'B']) {
      const missed = worst(playback[path]);
      const text = missed === null ? playback[path].error : `${missed} % of frames missed`;
      row([title, `Playback, path ${path}`, [text, is60Hz && missed !== null && missed < LIMITS.missedPercent], 'under 1 %, on A or B']);
    }
    for (const [label, result] of Object.entries(exports)) {
      const text = result.error ?? `${result.timesRealTime}x real time, ${result.megabytes} MB, ${result.encoder?.hardware ? 'hardware' : 'software'} encoder${label === 'constant quality' ? qualityNote(result, report) : ''}`;
      row([title, `Export, ${label}`, [text, result.timesRealTime >= LIMITS.timesRealTime], 'at least 2x']);
    }
  }
  const notes = [file ? note(`Saved as results/${file}`) : download(report)];
  const own = report.clips.own?.clip;
  if (!is60Hz) notes.push(note(`The screen ran at ${report.refreshRate} Hz. Playback counts only at 60 Hz, and Chrome can be slower on faster screens. Please set 60 Hz and measure again.`));
  if (!own) notes.push(note('This was only the generated clip, which is easier to decode than a real recording. Please measure again with a clip of your own.'));
  else if (!own.codec.startsWith('avc') || own.width * own.height < 3840 * 2160 || own.fps < 58) notes.push(note('Your clip is not 4K60 H.264, so its rows do not count.'));
  const details = document.createElement('details');
  const summary = document.createElement('summary');
  summary.textContent = 'All numbers';
  const text = document.createElement('pre');
  text.textContent = JSON.stringify(report, null, 1);
  details.append(summary, text);
  $('results').replaceChildren(table, ...notes, details);
}

$('file').onchange = async ({ target }) => {
  const [file] = target.files;
  own = null;
  if (!file) return ($('chosen').textContent = 'No clip chosen');
  $('chosen').textContent = `Reading ${file.name}`;
  try {
    const info = await describe(file);
    if (target.files[0] !== file) return;
    own = file;
    $('chosen').textContent = `${file.name}: ${facts(info)}, ${info.length.toFixed(0)} s`;
  } catch (error) {
    $('chosen').textContent = `${file.name}: ${error?.message ?? error}`;
  }
};
$('run').onclick = async () => {
  $('run').disabled = true;
  try {
    await runAll();
  } catch (error) {
    status(null);
    showPage(true);
    problem(String(error?.message ?? error));
  }
  $('run').disabled = false;
};
for (const path of ['A', 'B']) {
  $(`try${path}`).onclick = async () => {
    problem('');
    showPage(false);
    await play(own ?? generated, path).catch(() => showPage(true));
  };
}
addEventListener('keydown', (event) => {
  if (event.key !== 'Escape' || !$('status').classList.contains('hidden')) return;
  stop();
  showPage(true);
}, true);

const ready = prepare();
ready.catch((error) => problem(String(error?.message ?? error)));
// For the automatic test.
globalThis.spikeTest = { ready, measure, exportOnce, encoderReport, play, stop, peek, showPage };
