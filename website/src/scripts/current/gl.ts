/** The few WebGL2 pieces the fluid is made of: programs, textures that are read and written in turn, and drawing. */
export type Uniform = number | readonly number[] | Float32Array;

export class Program {
  readonly #gl: WebGL2RenderingContext;
  readonly #program: WebGLProgram;
  readonly #places = new Map<string, WebGLUniformLocation | null>();

  constructor(gl: WebGL2RenderingContext, vertex: string, fragment: string, captured: readonly string[] = []) {
    this.#gl = gl;
    this.#program = gl.createProgram();
    for (const [kind, source] of [
      [gl.VERTEX_SHADER, vertex],
      [gl.FRAGMENT_SHADER, fragment],
    ] as const) {
      const shader = gl.createShader(kind);
      if (!shader) throw new Error("WebGL gave no shader");
      gl.shaderSource(shader, source);
      gl.compileShader(shader);
      gl.attachShader(this.#program, shader);
    }
    if (captured.length > 0) gl.transformFeedbackVaryings(this.#program, captured, gl.INTERLEAVED_ATTRIBS);
    gl.linkProgram(this.#program);
    if (!gl.getProgramParameter(this.#program, gl.LINK_STATUS)) {
      const logs = gl.getAttachedShaders(this.#program)?.map((shader) => gl.getShaderInfoLog(shader)) ?? [];
      throw new Error(`the fluid's shaders didn't link: ${[gl.getProgramInfoLog(this.#program), ...logs].join("\n")}`);
    }
    // Sheets are drawn the way they are read. Only the last pass, onto the screen, turns the picture over.
    this.use().set("u_flip", 1);
  }

  use(): this {
    this.#gl.useProgram(this.#program);
    return this;
  }

  /** Floats and vectors by their length; `vec3[]` and `vec4[]` and `float[]` through `list`. */
  set(name: string, ...value: number[]): this {
    const gl = this.#gl;
    const place = this.#place(name);
    const [x = 0, y = 0, z = 0, w = 0] = value;
    if (value.length === 1) gl.uniform1f(place, x);
    else if (value.length === 2) gl.uniform2f(place, x, y);
    else if (value.length === 3) gl.uniform3f(place, x, y, z);
    else gl.uniform4f(place, x, y, z, w);
    return this;
  }

  whole(name: string, value: number): this {
    this.#gl.uniform1i(this.#place(name), value);
    return this;
  }

  list(name: string, width: 1 | 3 | 4, values: Float32Array): this {
    const gl = this.#gl;
    const place = this.#place(name);
    if (width === 1) gl.uniform1fv(place, values);
    else if (width === 3) gl.uniform3fv(place, values);
    else gl.uniform4fv(place, values);
    return this;
  }

  texture(name: string, unit: number, texture: WebGLTexture): this {
    const gl = this.#gl;
    gl.activeTexture(gl.TEXTURE0 + unit);
    gl.bindTexture(gl.TEXTURE_2D, texture);
    gl.uniform1i(this.#place(name), unit);
    return this;
  }

  #place(name: string): WebGLUniformLocation | null {
    let place = this.#places.get(name);
    if (place === undefined) {
      place = this.#gl.getUniformLocation(this.#program, name);
      this.#places.set(name, place);
    }
    return place;
  }
}

export interface Sheet {
  readonly texture: WebGLTexture;
  readonly frame: WebGLFramebuffer;
  readonly width: number;
  readonly height: number;
}

/** A half-float texture that can be drawn into. */
export function sheet(gl: WebGL2RenderingContext, width: number, height: number): Sheet {
  const texture = gl.createTexture();
  const frame = gl.createFramebuffer();
  gl.bindTexture(gl.TEXTURE_2D, texture);
  gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA16F, width, height, 0, gl.RGBA, gl.HALF_FLOAT, null);
  for (const [name, value] of [
    [gl.TEXTURE_MIN_FILTER, gl.LINEAR],
    [gl.TEXTURE_MAG_FILTER, gl.LINEAR],
    [gl.TEXTURE_WRAP_S, gl.CLAMP_TO_EDGE],
    [gl.TEXTURE_WRAP_T, gl.CLAMP_TO_EDGE],
  ] as const) {
    gl.texParameteri(gl.TEXTURE_2D, name, value);
  }
  gl.bindFramebuffer(gl.FRAMEBUFFER, frame);
  gl.framebufferTexture2D(gl.FRAMEBUFFER, gl.COLOR_ATTACHMENT0, gl.TEXTURE_2D, texture, 0);
  gl.clearColor(0, 0, 0, 0);
  gl.clear(gl.COLOR_BUFFER_BIT);
  return { texture, frame, width, height };
}

/** Two sheets: one is read while the other is written, and then they swap. */
export class Pair {
  read: Sheet;
  write: Sheet;

  constructor(gl: WebGL2RenderingContext, width: number, height: number) {
    this.read = sheet(gl, width, height);
    this.write = sheet(gl, width, height);
  }

  swap(): void {
    [this.read, this.write] = [this.write, this.read];
  }

  drop(gl: WebGL2RenderingContext): void {
    drop(gl, this.read);
    drop(gl, this.write);
  }
}

export function drop(gl: WebGL2RenderingContext, { texture, frame }: Sheet): void {
  gl.deleteTexture(texture);
  gl.deleteFramebuffer(frame);
}
