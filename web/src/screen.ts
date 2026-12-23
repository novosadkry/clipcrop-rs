// Puts pictures into the texture that egui draws.

export class Screen {
  #gl: WebGL2RenderingContext | null = null;
  #texture: WebGLTexture | null = null;

  /** Takes over the texture that is bound right now. Rust calls this once. */
  attach(canvas: HTMLCanvasElement): void {
    this.#gl = canvas.getContext('webgl2');
    this.#texture = this.#gl?.getParameter(this.#gl.TEXTURE_BINDING_2D) ?? null;
  }

  get isReady(): boolean {
    return this.#texture !== null;
  }

  /** Copies a picture into the texture, top row first, and closes it. */
  show(frame: VideoFrame): void {
    const gl = this.#gl;
    if (!gl) return;
    // egui sets everything that it needs before it draws, except for `pixelStorei`,
    // which has to stay as it is.
    gl.activeTexture(gl.TEXTURE0);
    gl.bindTexture(gl.TEXTURE_2D, this.#texture);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA8, gl.RGBA, gl.UNSIGNED_BYTE, frame);
    // The preview can be much smaller than the video.
    gl.generateMipmap(gl.TEXTURE_2D);
    gl.bindTexture(gl.TEXTURE_2D, null);
    frame.close();
  }
}
