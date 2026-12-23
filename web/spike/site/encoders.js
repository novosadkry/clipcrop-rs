// Finds out which encoders really work by encoding a few frames with each. The
// browser's own answer (isConfigSupported) is recorded too, but not trusted.
const VIDEO = {
  'H.264': { codec: 'avc1.640033', key: 'avc', quantizers: [20, 40] },
  HEVC: { codec: 'hvc1.1.6.L153.B0', key: 'hevc', quantizers: [20, 40] },
  AV1: { codec: 'av01.0.13M.08', key: 'av1', quantizers: [60, 180] },
  VP9: { codec: 'vp09.00.51.08', key: 'vp9', quantizers: [60, 180] },
};
const DECODE = {
  'H.264': 'avc1.640033',
  HEVC: 'hvc1.1.6.L153.B0',
  'HEVC 10-bit': 'hvc1.2.4.L153.B0',
  AV1: 'av01.0.13M.08',
  'AV1 10-bit': 'av01.0.13M.10',
  VP9: 'vp09.00.51.08',
};
const FRAMES = 20;

function limit(promise) {
  return Promise.race([promise, new Promise((_, reject) => setTimeout(() => reject(new Error('no answer in 20 seconds')), 20000))]);
}

export async function encoderReport(onStep) {
  const report = { video: {}, decode: {}, audio: {} };
  for (const [name, { codec, key, quantizers }] of Object.entries(VIDEO)) {
    onStep?.(name);
    report.video[name] = {};
    for (const hardwareAcceleration of ['prefer-hardware', 'prefer-software']) {
      const base = { codec, width: 1920, height: 1080, framerate: 60, hardwareAcceleration };
      const plain = await encode({ ...base, bitrate: 12e6 });
      // Each hung test costs its time limit, so stop at the first failure.
      const fine = plain.error ? plain : await encode({ ...base, bitrateMode: 'quantizer' }, { [key]: { quantizer: quantizers[0] } });
      const coarse = fine.error ? fine : await encode({ ...base, bitrateMode: 'quantizer' }, { [key]: { quantizer: quantizers[1] } });
      report.video[name][hardwareAcceleration] = {
        bitrate: plain.error ?? `${plain.fps} fps`,
        // A browser that ignores the quantizer gives about the same size twice.
        quantizer: fine.error ?? (fine.bytes > coarse.bytes * 1.3 ? `works, ${fine.fps} fps` : 'ignored'),
      };
    }
  }
  for (const [name, codec] of Object.entries(DECODE)) {
    const answers = {};
    for (const hardwareAcceleration of ['prefer-hardware', 'no-preference']) {
      const config = { codec, codedWidth: 3840, codedHeight: 2160, hardwareAcceleration };
      answers[hardwareAcceleration] = await VideoDecoder.isConfigSupported(config).then((a) => a.supported, () => false);
    }
    report.decode[name] = answers;
  }
  for (const [name, codec] of [['AAC', 'mp4a.40.2'], ['Opus', 'opus']]) {
    report.audio[name] = await encodeAudio(codec);
  }
  return report;
}

async function encode(config, options = {}) {
  let encoder;
  try {
    const { supported } = await VideoEncoder.isConfigSupported(config);
    if (!supported) return { error: 'not supported' };
    let bytes = 0;
    let failure = null;
    encoder = new VideoEncoder({
      output: (chunk) => (bytes += chunk.byteLength),
      error: (error) => (failure = error),
    });
    encoder.configure(config);
    const canvas = new OffscreenCanvas(config.width, config.height);
    const context = canvas.getContext('2d');
    const start = performance.now();
    for (let i = 0; i < FRAMES && !failure; i++) {
      for (let j = 0; j < 40; j++) {
        context.fillStyle = `hsl(${(i * 7 + j * 31) % 360} 80% ${30 + (j % 5) * 10}%)`;
        context.fillRect((j * 137 + i * 9) % 1800, (j * 89 + i * 5) % 1000, 160, 120);
      }
      const frame = new VideoFrame(canvas, { timestamp: Math.round((i * 1e6) / 60) });
      encoder.encode(frame, { keyFrame: i === 0, ...options });
      frame.close();
    }
    await limit(encoder.flush());
    if (failure) throw failure;
    if (bytes === 0) return { error: 'gave no data' };
    return { bytes, fps: Math.round((FRAMES * 1000) / (performance.now() - start)) };
  } catch (error) {
    return { error: `failed: ${error?.message ?? error}`.slice(0, 160) };
  } finally {
    if (encoder && encoder.state !== 'closed') encoder.close();
  }
}

async function encodeAudio(codec) {
  try {
    const config = { codec, sampleRate: 48000, numberOfChannels: 2, bitrate: 128000 };
    const { supported } = await AudioEncoder.isConfigSupported(config);
    if (!supported) return 'not supported';
    let bytes = 0;
    let failure = null;
    const encoder = new AudioEncoder({ output: (chunk) => (bytes += chunk.byteLength), error: (error) => (failure = error) });
    encoder.configure(config);
    const samples = new Float32Array(48000 * 2).map((_, i) => Math.sin(i / 20) / 2);
    const data = new AudioData({ format: 'f32-planar', sampleRate: 48000, numberOfFrames: 48000, numberOfChannels: 2, timestamp: 0, data: samples });
    encoder.encode(data);
    data.close();
    await limit(encoder.flush());
    if (failure) throw failure;
    encoder.close();
    return bytes > 0 ? 'works' : 'gave no data';
  } catch (error) {
    return `failed: ${error?.message ?? error}`.slice(0, 160);
  }
}
