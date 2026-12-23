// Exports a crop as W3 would: decode, crop and scale in a shader, encode, mux.
import { canEncodeVideo, BufferTarget, Mp4OutputFormat, Output, Quality, VideoSample, VideoSampleSource } from './vendor/mediabunny.min.mjs';
import { openClip } from './source.js';

self.onmessage = async ({ data }) => {
  try {
    const result = await run(data);
    self.postMessage({ type: 'done', ...result }, result.buffer ? [result.buffer] : []);
  } catch (error) {
    self.postMessage({ type: 'error', message: String(error?.message ?? error) });
  }
};

async function run({ file, crop, width, height, quality, seconds, keep }) {
  const { input, info, sink } = await openClip(file);
  const area = crop ?? middle(info, width, height);
  const canvas = new OffscreenCanvas(width, height);
  const gl = canvas.getContext('webgl2', { alpha: false, antialias: false });
  const draw = shader(gl, info, area, width, height);

  // Mediabunny would choose level 4.0, which ends at 30 fps for this size.
  const fullCodecString = 'avc1.640033';
  let encoder = null;
  // A machine without a hardware encoder still gets a number, marked as such.
  const hardware = await canEncodeVideo('avc', { width, height, quality: new Quality(quality), fullCodecString, hardwareAcceleration: 'prefer-hardware' });
  const target = new BufferTarget();
  const output = new Output({ format: new Mp4OutputFormat({ fastStart: 'in-memory' }), target });
  const source = new VideoSampleSource({
    codec: 'avc',
    fullCodecString,
    quality: new Quality(quality),
    hardwareAcceleration: hardware ? 'prefer-hardware' : 'no-preference',
    onEncoderConfig: (config) => (encoder = config),
  });
  output.addVideoTrack(source, info.isConstant ? { frameRate: info.fps } : {});
  await output.start();

  const started = performance.now();
  let firstFrame = 0;
  let frames = 0;
  let video = 0;
  const end = info.first + Math.min(seconds ?? Infinity, info.length);
  for await (const sample of sink.samples(info.first, end)) {
    const frame = sample.toVideoFrame();
    draw(frame);
    frame.close();
    const result = new VideoSample(canvas, { timestamp: sample.timestamp - info.first, duration: sample.duration });
    video = sample.timestamp + sample.duration - info.first;
    sample.close();
    await source.add(result);
    result.close();
    frames += 1;
    if (frames === 1) firstFrame = performance.now() - started;
    if (frames % 30 === 0) self.postMessage({ type: 'progress', fraction: video / (end - info.first) });
  }
  await output.finalize();
  const elapsed = (performance.now() - started) / 1000;
  input.dispose?.();
  return {
    frames,
    seconds: +elapsed.toFixed(2),
    videoSeconds: +video.toFixed(3),
    framesPerSecond: Math.round(frames / elapsed),
    timesRealTime: +(video / elapsed).toFixed(2),
    firstFrameMs: Math.round(firstFrame),
    megabytes: +(target.buffer.byteLength / 1e6).toFixed(2),
    crop: area,
    encoder: encoder && { codec: encoder.codec, mode: encoder.bitrateMode, bitrate: encoder.bitrate, hardware },
    buffer: keep ? target.buffer : undefined,
  };
}

function middle(info, width, height) {
  const w = Math.min(width, info.width);
  const h = Math.min(height, info.height);
  return { x: ((info.width - w) / 4 | 0) * 2, y: ((info.height - h) / 4 | 0) * 2, w, h };
}

function shader(gl, info, crop, width, height) {
  const program = gl.createProgram();
  for (const [type, text] of [
    [gl.VERTEX_SHADER, `#version 300 es
      uniform vec4 part;
      out vec2 uv;
      void main() {
        vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
        uv = part.xy + vec2(corner.x, 1.0 - corner.y) * part.zw;
        gl_Position = vec4(corner * 2.0 - 1.0, 0.0, 1.0);
      }`],
    [gl.FRAGMENT_SHADER, `#version 300 es
      precision highp float;
      uniform sampler2D video;
      in vec2 uv;
      out vec4 colour;
      void main() { colour = vec4(texture(video, uv).rgb, 1.0); }`],
  ]) {
    const part = gl.createShader(type);
    gl.shaderSource(part, text);
    gl.compileShader(part);
    if (!gl.getShaderParameter(part, gl.COMPILE_STATUS)) throw new Error(gl.getShaderInfoLog(part));
    gl.attachShader(program, part);
  }
  gl.linkProgram(program);
  gl.useProgram(program);
  gl.uniform4f(gl.getUniformLocation(program, 'part'), crop.x / info.width, crop.y / info.height, crop.w / info.width, crop.h / info.height);
  gl.bindTexture(gl.TEXTURE_2D, gl.createTexture());
  for (const [name, value] of [
    [gl.TEXTURE_MIN_FILTER, gl.LINEAR],
    [gl.TEXTURE_MAG_FILTER, gl.LINEAR],
    [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE],
    [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
  ]) gl.texParameteri(gl.TEXTURE_2D, name, value);
  gl.viewport(0, 0, width, height);
  return (frame) => {
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    gl.drawArrays(gl.TRIANGLE_STRIP, 0, 4);
  };
}
