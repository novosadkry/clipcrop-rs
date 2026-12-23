// Crops and scales pictures for an export, on the graphics card. Runs in the export worker.
import type { Showing } from './cut.ts';
import type { Rect } from './messages.ts';

const HEAD = `#version 300 es
precision highp float;
precision highp int;
precision highp sampler2D;
uniform sampler2D source;
`;

/** One triangle that covers everything. */
const VERTICES = `#version 300 es
void main() {
  gl_Position = vec4(vec2(gl_VertexID & 1, gl_VertexID >> 1) * 4.0 - 1.0, 0.0, 1.0);
}`;

/**
 * Scales in one direction, as FFmpeg's `scale` with `flags=bicubic` or `flags=lanczos`. A
 * smaller picture takes in more pixels, so that nothing flickers. Pixels outside of the crop
 * count for nothing.
 */
const SCALE = `${HEAD}
uniform bool isDown;
uniform float start;       // where the crop begins, in pixels of the source
uniform float ratio;       // pixels of the source for each new one
uniform ivec2 range;       // the first and the last pixel in the crop
uniform int offset;        // the first line, when it scales across
uniform bool isLanczos;
out vec4 colour;
float cubic(float x) {
  return x < 1.0 ? (1.4 * x - 2.4) * x * x + 1.0 : x < 2.0 ? ((3.0 - 0.6 * x) * x - 4.8) * x + 2.4 : 0.0;
}
float lanczos(float x) {
  float angle = 3.14159265 * x;
  return x < 1e-4 ? 1.0 : x < 3.0 ? 3.0 * sin(angle) * sin(angle / 3.0) / (angle * angle) : 0.0;
}
void main() {
  ivec2 here = ivec2(gl_FragCoord.xy);
  float middle = start + (float(isDown ? here.y : here.x) + 0.5) * ratio - 0.5;
  float width = max(ratio, 1.0);
  float reach = (isLanczos ? 3.0 : 2.0) * width;
  vec4 sum = vec4(0.0);
  float all = 0.0;
  int last = int(floor(middle + reach));
  for (int i = int(ceil(middle - reach)); i <= last; i++) {
    float distance = abs(float(i) - middle) / width;
    float weight = isLanczos ? lanczos(distance) : cubic(distance);
    int at = clamp(i, range.x, range.y);
    vec4 pixel = texelFetch(source, isDown ? ivec2(here.x, at) : ivec2(at, here.y + offset), 0);
    // The colour of a transparent pixel means nothing.
    if (!isDown) pixel.rgb *= pixel.a;
    sum += weight * pixel;
    all += weight;
  }
  colour = sum / all;
  if (isDown && colour.a > 0.0) colour.rgb /= colour.a;
}`;

/**
 * Turns RGB into YUV and writes its bytes one after the other, four in each pixel: first
 * all of Y, then U and V in half the size. Browsers can do that too, but in a way that
 * depends on the PC, and some name the wrong colours in the file. There are no gaps after
 * the lines, because Firefox takes them for a part of the picture.
 */
const PACK = `${HEAD}
uniform ivec2 origin;      // where the picture begins in the source
uniform ivec2 size;
uniform int across;        // pixels in a line of the result
out vec4 colour;
vec3 at(int x, int y) {
  return clamp(texelFetch(source, origin + min(ivec2(x, y), size - 1), 0).rgb, 0.0, 1.0);
}
void main() {
  int first = (int(gl_FragCoord.y) * across + int(gl_FragCoord.x)) * 4;
  int luma = size.x * size.y;
  int line = size.x / 2;
  int plane = luma / 4;
  vec4 bytes;
  for (int i = 0; i < 4; i++) {
    int number = first + i;
    if (number < luma) {
      bytes[i] = 16.0 + 219.0 * dot(at(number % size.x, number / size.x), vec3(0.2126, 0.7152, 0.0722));
      continue;
    }
    number -= luma;
    bool isV = number >= plane;
    if (isV) number -= plane;
    int x = number % line * 2;
    int y = number / line * 2;
    vec3 mean = (at(x, y) + at(x + 1, y) + at(x, y + 1) + at(x + 1, y + 1)) / 4.0;
    vec3 weights = isV ? vec3(0.5, -0.454153, -0.045847) : vec3(-0.114572, -0.385428, 0.5);
    bytes[i] = 128.0 + 224.0 * dot(mean, weights);
  }
  colour = floor(bytes + 0.5) / 255.0;
}`;

/** What every export is, and what players take for granted. */
export const COLOURS = { matrix: 'bt709', primaries: 'bt709', transfer: 'bt709', fullRange: false } as const;

interface Target {
  texture: WebGLTexture;
  buffer: WebGLFramebuffer;
  width: number;
  height: number;
}

export class Renderer {
  readonly #gl: WebGL2RenderingContext;
  readonly #crop: Rect;
  readonly #width: number;
  readonly #height: number;
  readonly #source: WebGLTexture;
  readonly #programs = new Map<string, WebGLProgram>();
  /** For the steps of scaling, if the size changes. */
  readonly #across: Target | null = null;
  readonly #scaled: Target | null = null;
  /** For a video. A GIF needs what was scaled. */
  readonly #packed: Target | null = null;

  /** The crop is a part of the pictures that `draw` gets. */
  constructor(crop: Rect, width: number, height: number, isGif: boolean) {
    const gl = new OffscreenCanvas(1, 1).getContext('webgl2', { antialias: false, depth: false, stencil: false });
    if (!gl) throw new Error('The browser gives no access to the graphics card.');
    this.#gl = gl;
    this.#crop = crop;
    this.#width = width;
    this.#height = height;
    this.#source = this.#createTexture();
    if (isGif || crop.w !== width || crop.h !== height) {
      const isPrecise = gl.getExtension('EXT_color_buffer_float') ?? gl.getExtension('EXT_color_buffer_half_float');
      const format = isPrecise ? gl.RGBA16F : gl.RGBA8;
      this.#across = this.#createTarget(width, crop.h, format);
      this.#scaled = this.#createTarget(width, height, isGif ? gl.RGBA8 : format);
    }
    if (!isGif) {
      const across = Math.ceil(width / 4);
      this.#packed = this.#createTarget(across, Math.ceil((width * height * 1.5) / 4 / across), gl.RGBA8);
    }
  }

  draw(frame: VideoFrame): void {
    const gl = this.#gl;
    const { x, y, w, h } = this.#crop;
    gl.bindTexture(gl.TEXTURE_2D, this.#source);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    if (this.#across && this.#scaled) {
      const isLanczos = this.#packed ? 0 : 1;
      this.#run(SCALE, this.#source, this.#across, {
        isLanczos, isDown: 0, start: x, ratio: w / this.#width, range: [x, x + w - 1], offset: y,
      });
      this.#run(SCALE, this.#across.texture, this.#scaled, {
        isLanczos, isDown: 1, start: 0, ratio: h / this.#height, range: [0, h - 1], offset: 0,
      });
    }
    if (!this.#packed) return;
    this.#run(PACK, this.#scaled?.texture ?? this.#source, this.#packed, {
      origin: this.#scaled ? [0, 0] : [x, y], size: [this.#width, this.#height], across: this.#packed.width,
    });
  }

  /** Reads what `draw` made for a GIF, four bytes for each pixel. */
  read(bytes: Uint8Array): void {
    this.#read(this.#scaled!, bytes);
  }

  #read(target: Target, bytes: Uint8Array): void {
    const gl = this.#gl;
    gl.bindFramebuffer(gl.FRAMEBUFFER, target.buffer);
    gl.readPixels(0, 0, target.width, target.height, gl.RGBA, gl.UNSIGNED_BYTE, bytes);
    if (gl.isContextLost()) throw new Error('The graphics driver was restarted.');
  }

  /** What `draw` made for a video. The caller closes it. */
  take({ time, duration }: Showing): VideoFrame {
    const { width, height } = this.#packed!;
    const bytes = new Uint8Array(width * height * 4);
    this.#read(this.#packed!, bytes);
    return new VideoFrame(bytes, {
      format: 'I420',
      codedWidth: this.#width,
      codedHeight: this.#height,
      timestamp: Math.round(time * 1e6),
      duration: Math.round(duration * 1e6),
      colorSpace: COLOURS,
      transfer: [bytes.buffer],
    });
  }

  #run(shader: string, from: WebGLTexture, to: Target, values: Record<string, number | number[]>): void {
    const gl = this.#gl;
    let program = this.#programs.get(shader);
    if (!program) this.#programs.set(shader, (program = this.#compile(shader)));
    gl.useProgram(program);
    gl.bindTexture(gl.TEXTURE_2D, from);
    gl.bindFramebuffer(gl.FRAMEBUFFER, to.buffer);
    gl.viewport(0, 0, to.width, to.height);
    for (const [name, value] of Object.entries(values)) {
      const at = gl.getUniformLocation(program, name);
      if (Array.isArray(value)) gl.uniform2iv(at, value);
      else if (name === 'start' || name === 'ratio') gl.uniform1f(at, value);
      else gl.uniform1i(at, value);
    }
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  #compile(shader: string): WebGLProgram {
    const gl = this.#gl;
    const program = gl.createProgram();
    for (const [type, text] of [[gl.VERTEX_SHADER, VERTICES], [gl.FRAGMENT_SHADER, shader]] as const) {
      const part = gl.createShader(type)!;
      gl.shaderSource(part, text);
      gl.compileShader(part);
      gl.attachShader(program, part);
    }
    gl.linkProgram(program);
    if (!gl.getProgramParameter(program, gl.LINK_STATUS) && !gl.isContextLost()) {
      const reasons = gl.getAttachedShaders(program)!.map((part) => gl.getShaderInfoLog(part));
      throw new Error(`The graphics card refuses a shader. ${reasons.join(' ')}`);
    }
    return program;
  }

  #createTexture(): WebGLTexture {
    const gl = this.#gl;
    const texture = gl.createTexture();
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE);
    return texture;
  }

  #createTarget(width: number, height: number, format: number): Target {
    const gl = this.#gl;
    const texture = this.#createTexture();
    gl.texStorage2D(gl.TEXTURE_2D, 1, format, width, height);
    const buffer = gl.createFramebuffer();
    gl.bindFramebuffer(gl.FRAMEBUFFER, buffer);
    gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
    if (gl.checkFramebufferStatus(gl.FRAMEBUFFER) !== gl.FRAMEBUFFER_COMPLETE && !gl.isContextLost()) {
      throw new Error(`The graphics card cannot draw a picture of ${width}x${height}.`);
    }
    return { texture, buffer, width, height };
  }
}
