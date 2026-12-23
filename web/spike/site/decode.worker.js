// Decodes for the preview. Path A: hands frames to the page. Path B: draws them
// itself on a canvas below egui's.
import { Schedule } from './schedule.js';
import { openClip } from './source.js';

const AHEAD = 4;
let run = 0;
let credits = 0;
let wake = null;
let renderer = null;

self.onmessage = async ({ data }) => {
  try {
    if (data.type === 'canvas') renderer = createRenderer(data.canvas);
    if (data.type === 'size') renderer.resize(data.width, data.height);
    if (data.type === 'views') renderer.views = data.views;
    if (data.type === 'credit') {
      credits += 1;
      wake?.();
    }
    if (data.type === 'stop') {
      run += 1;
      wake?.();
      renderer?.stop();
    }
    if (data.type === 'play') await play(data);
  } catch (error) {
    self.postMessage({ type: 'error', message: String(error?.message ?? error) });
  }
};

/** Decodes from the start, and again from the start at the end, until stopped. */
async function play({ file, path }) {
  const id = ++run;
  credits = AHEAD;
  const { input, info, times, sink } = await openClip(file);
  if (id !== run) return input.dispose?.();
  self.postMessage({ type: 'info', info, times });
  if (path === 'B') renderer.start();
  let offset = 0;
  while (id === run) {
    for await (const sample of sink.samples()) {
      while (credits === 0 && id === run) await new Promise((resolve) => (wake = resolve));
      if (id !== run) {
        sample.close();
        break;
      }
      credits -= 1;
      const frame = sample.toVideoFrame();
      const time = sample.timestamp - info.first + offset;
      sample.close();
      if (path === 'A') self.postMessage({ type: 'frame', frame, time }, [frame]);
      else renderer.push(frame, time, () => { credits += 1; wake?.(); });
    }
    offset += info.length;
  }
  input.dispose?.();
}

const nothing = () => ({ shown: [], dropped: [], starved: [], ticks: [] });

function createRenderer(canvas) {
  const gl = canvas.getContext('webgl2', { alpha: false, antialias: false, desynchronized: false });
  const program = link(gl);
  const place = gl.getUniformLocation(program, 'place');
  const part = gl.getUniformLocation(program, 'part');
  const texture = gl.createTexture();
  gl.bindTexture(gl.TEXTURE_2D, texture);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.LINEAR_MIPMAP_LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.LINEAR);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
  gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
  const schedule = new Schedule();
  let active = false;
  let drawn = false;
  let news = nothing();
  let lastReport = 0;

  const api = {
    views: [],
    resize(width, height) {
      canvas.width = width;
      canvas.height = height;
    },
    start() {
      active = true;
      drawn = false;
      news = nothing();
      requestAnimationFrame(tick);
    },
    stop() {
      active = false;
      for (const { frame } of schedule.clear()) frame.close();
    },
    push(frame, time, release) {
      schedule.push({ frame, time, release });
    },
  };

  function tick(now) {
    if (!active) return;
    // The page has another time origin.
    const wall = now + performance.timeOrigin;
    news.ticks.push(wall);
    const { item, late, starved } = schedule.pick(now);
    for (const { frame, release } of late) {
      frame.close();
      release();
      news.dropped.push(wall);
    }
    if (item) {
      const { frame, release } = item;
      gl.bindTexture(gl.TEXTURE_2D, texture);
      gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, frame);
      gl.generateMipmap(gl.TEXTURE_2D);
      frame.close();
      release();
      news.shown.push(wall);
      drawn = true;
    } else if (starved) {
      news.starved.push(wall);
    }
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0.047, 0.047, 0.047, 1);
    gl.clear(gl.COLOR_BUFFER_BIT);
    if (drawn) {
      gl.useProgram(program);
      for (const view of api.views) {
        const [x, y, w, h, u, v, uw, vh] = view;
        gl.uniform4f(place, (x / canvas.width) * 2 - 1, 1 - (y / canvas.height) * 2, (w / canvas.width) * 2, (-h / canvas.height) * 2);
        gl.uniform4f(part, u, v, uw, vh);
        gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
      }
    }
    if (now - lastReport > 250 && schedule.start !== null) {
      lastReport = now;
      self.postMessage({ type: 'stats', epoch: schedule.start + performance.timeOrigin, news });
      news = nothing();
    }
    requestAnimationFrame(tick);
  }
  return api;
}

function link(gl) {
  const program = gl.createProgram();
  for (const [type, source] of [
    [gl.VERTEX_SHADER, `#version 300 es
      uniform vec4 place, part;
      out vec2 uv;
      void main() {
        vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
        uv = part.xy + corner * part.zw;
        gl_Position = vec4(place.xy + corner * place.zw, 0.0, 1.0);
      }`],
    [gl.FRAGMENT_SHADER, `#version 300 es
      precision highp float;
      uniform sampler2D video;
      in vec2 uv;
      out vec4 colour;
      void main() { colour = vec4(texture(video, uv).rgb, 1.0); }`],
  ]) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    if (!gl.getShaderParameter(shader, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(shader));
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  return program;
}
