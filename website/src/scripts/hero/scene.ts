/** The drawing on the GPU: one program, one mesh, and the few numbers that change from frame to frame. */
import { FLOATS, type Mesh } from "./mesh";
import { FRAGMENT, VERTEX } from "./shaders";

export type Colour = readonly [number, number, number];

export interface Palette {
  readonly tables: readonly [Colour, Colour, Colour];
  readonly water: Colour;
  /** 0 paints over the page, 1 adds light to it. */
  readonly glow: number;
  readonly line: number;
}

export interface Frame {
  readonly time: number;
  readonly trunk: number;
  /** Per sink: how much is queued in front of it, whether it is paused, and how far a queue has rushed through it. */
  readonly waiting: readonly number[];
  readonly paused: readonly number[];
  readonly rush: readonly number[];
  readonly front: number;
  readonly changed: number;
  readonly pointer: readonly [x: number, y: number, strength: number];
}

const ATTRIBUTES = [
  ["place", 2],
  ["normal", 2],
  ["along", 1],
  ["side", 1],
  ["seed", 1],
  ["table", 1],
  ["sink", 1],
] as const;

export class Scene {
  readonly #gl: WebGL2RenderingContext;
  readonly #program: WebGLProgram;
  readonly #places = new Map<string, WebGLUniformLocation | null>();
  #count = 0;

  private constructor(gl: WebGL2RenderingContext, program: WebGLProgram) {
    this.#gl = gl;
    this.#program = program;
    gl.useProgram(program);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer());
    let offset = 0;
    for (const [name, size] of ATTRIBUTES) {
      const at = gl.getAttribLocation(program, name);
      gl.enableVertexAttribArray(at);
      gl.vertexAttribPointer(at, size, gl.FLOAT, false, FLOATS * 4, offset * 4);
      offset += size;
    }
  }

  /** Null where the browser has no WebGL 2; the drawing made at build time then stays. */
  static open(canvas: HTMLCanvasElement): Scene | null {
    const gl = canvas.getContext("webgl2", { antialias: false, depth: false, powerPreference: "low-power" });
    const program = gl && link(gl);
    return gl && program ? new Scene(gl, program) : null;
  }

  resize(mesh: Mesh, width: number, height: number, scale: number): void {
    const gl = this.#gl;
    gl.canvas.width = Math.round(width * scale);
    gl.canvas.height = Math.round(height * scale);
    gl.viewport(0, 0, gl.canvas.width, gl.canvas.height);
    gl.bufferData(gl.ARRAY_BUFFER, mesh.vertices, gl.STATIC_DRAW);
    gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, mesh.indices, gl.STATIC_DRAW);
    gl.uniform2f(this.#at("size"), width, height);
    gl.uniform1fv(this.#at("gate"), mesh.gates);
    this.#count = mesh.indices.length;
  }

  recolour({ tables, water, glow, line }: Palette): void {
    const gl = this.#gl;
    gl.uniform3fv(this.#at("tables"), tables.flat());
    gl.uniform3fv(this.#at("water"), water);
    gl.uniform1f(this.#at("glow"), glow);
    gl.uniform1f(this.#at("line"), line);
  }

  draw(frame: Frame): void {
    const gl = this.#gl;
    gl.uniform1f(this.#at("time"), frame.time);
    gl.uniform1f(this.#at("trunk"), frame.trunk);
    gl.uniform1fv(this.#at("waiting"), frame.waiting);
    gl.uniform1fv(this.#at("paused"), frame.paused);
    gl.uniform1fv(this.#at("rush"), frame.rush);
    gl.uniform1f(this.#at("front"), frame.front);
    gl.uniform1i(this.#at("changed"), frame.changed);
    gl.uniform3f(this.#at("pointer"), ...frame.pointer);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.drawElements(gl.TRIANGLES, this.#count, gl.UNSIGNED_SHORT, 0);
  }

  #at(name: string): WebGLUniformLocation | null {
    const known = this.#places.get(name);
    if (known !== undefined) return known;
    const place = this.#gl.getUniformLocation(this.#program, name);
    this.#places.set(name, place);
    return place;
  }
}

function link(gl: WebGL2RenderingContext): WebGLProgram | null {
  const program = gl.createProgram();
  for (const [kind, source] of [
    [gl.VERTEX_SHADER, VERTEX],
    [gl.FRAGMENT_SHADER, FRAGMENT],
  ] as const) {
    const shader = gl.createShader(kind);
    if (!shader) return null;
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (gl.getProgramParameter(program, gl.LINK_STATUS)) return program;
  console.warn("hero: the strands could not be drawn", gl.getProgramInfoLog(program));
  return null;
}
