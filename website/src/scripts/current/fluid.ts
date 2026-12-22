/**
 * The fluid behind the page: a small fluid simulation, the strands that sway in it, and the packets that ride them.
 *
 * One step: carry the flow along, push it (`FORCE`), and take out what would squeeze it (`PRESSURE`, `PROJECT`). The
 * ink, the strands and the packets then all read the same flow. `page.ts` decides what pushes and when.
 */
import { drop, Pair, Program, sheet, type Sheet } from "./gl.ts";
import { SAMPLES, type Route } from "./route.ts";
import * as shaders from "./shaders.ts";

export type Colour = readonly [number, number, number];

export interface Palette {
  readonly tables: readonly [Colour, Colour, Colour];
  readonly water: Colour;
  readonly dark: boolean;
}

/** How much work a frame does, from the best drawing down to the cheapest. */
export interface Quality {
  /** Cells and ink dots along the viewport's shorter side. */
  readonly cells: number;
  readonly ink: number;
  readonly rounds: number;
  readonly packets: number;
  readonly sharpness: number;
}

export const QUALITIES: readonly Quality[] = [
  { cells: 200, ink: 900, rounds: 22, packets: 6000, sharpness: 2 },
  { cells: 160, ink: 640, rounds: 18, packets: 4600, sharpness: 1.5 },
  { cells: 128, ink: 440, rounds: 12, packets: 3000, sharpness: 1.5 },
  { cells: 104, ink: 380, rounds: 9, packets: 1600, sharpness: 1.25 },
  { cells: 64, ink: 200, rounds: 7, packets: 800, sharpness: 1 },
];

export interface Frame {
  readonly seconds: number;
  readonly scroll: number;
  /** The shares of the way along that are on screen. */
  readonly from: number;
  readonly to: number;
  /** How far the stream has come. */
  readonly front: number;
  /** A change of scrolling speed, felt as a push along the page. */
  readonly slosh: number;
  /** Rises with scrolling: 1 is the stream's own pace. */
  readonly pace: number;
  readonly pointer: readonly [x: number, y: number, vx: number, vy: number];
  /** x, y, power and unused per wave, and each wave's age in seconds. */
  readonly waves: Float32Array;
  readonly ages: Float32Array;
  readonly colours: Float32Array;
  /** Per sink: 1 while stopped, how full its queue is, and the rush after a release. */
  readonly closed: readonly [number, number, number];
  readonly filled: readonly [number, number, number];
  readonly rush: number;
}

/** Renderers that run on the processor, which some browsers don't own up to when asked to refuse them. */
const SOFTWARE = /swiftshader|llvmpipe|softpipe|software|basic render/i;
const PACKET_FLOATS = 8;
const PACKETS_PER_PIXEL = 0.85;
/** Points along each strand and ribbon on screen. */
const STRAND_STEPS = 520;
/** One line for so many strands. All of them would lie closer together than the screen's dots, and a multiple of
 * three would leave a sink without any. */
const STRANDS_APART = 5;
const RIBBON_STEPS = 180;
/** The stream's own pace, in pixels per second. */
const PACE = 300;
/** Documents waiting for a stopped sink reach back this share of the hero's way. */
const QUEUE = 0.2;

export class Fluid {
  readonly #gl: WebGL2RenderingContext;
  readonly #programs;
  readonly #routeTexture: WebGLTexture;
  readonly #boxes: WebGLBuffer;
  readonly #boxArray: WebGLVertexArrayObject;
  readonly #bare: WebGLVertexArrayObject;
  #packets: { buffer: WebGLBuffer; step: WebGLVertexArrayObject; draw: WebGLVertexArrayObject }[] = [];
  #route: Route | null = null;
  #quality: Quality;
  #palette: Palette;
  #tables = new Float32Array(9);
  #boxCount = 0;
  #width = 1;
  #height = 1;
  #screen = 0;
  #time = 0;
  #scroll = 0;
  #flow: Pair | null = null;
  #ink: Pair | null = null;
  #stretch: Pair | null = null;
  #pressure: Pair | null = null;
  #guide: Sheet | null = null;
  #solid: Sheet | null = null;
  #curl: Sheet | null = null;

  /** `null` where the browser can't draw into half-float textures, which the flow needs. */
  static open(canvas: HTMLCanvasElement, quality: Quality, palette: Palette): Fluid | null {
    const gl = canvas.getContext("webgl2", {
      alpha: true,
      antialias: false,
      depth: false,
      // Drawn by the processor instead of a graphics chip, this would take the page's scrolling with it.
      failIfMajorPerformanceCaveat: true,
      powerPreference: "high-performance",
    });
    if (!gl || SOFTWARE.test(renderer(gl))) return null;
    if (!gl.getExtension("EXT_color_buffer_float") && !gl.getExtension("EXT_color_buffer_half_float")) return null;
    try {
      return new Fluid(gl, quality, palette);
    } catch (error) {
      // A driver that refuses a shader leaves the visitor with the still strands, as no WebGL2 does.
      console.warn(error);
      return null;
    }
  }

  private constructor(gl: WebGL2RenderingContext, quality: Quality, palette: Palette) {
    this.#gl = gl;
    this.#quality = quality;
    this.#palette = palette;
    const over = (fragment: string): Program => new Program(gl, shaders.FULL, fragment);
    this.#programs = {
      advect: over(shaders.ADVECT),
      drift: over(shaders.DRIFT),
      guide: new Program(gl, shaders.RIBBON, shaders.GUIDE),
      inkIn: new Program(gl, shaders.RIBBON, shaders.INK),
      force: over(shaders.FORCE),
      curl: over(shaders.CURL),
      divergence: over(shaders.DIVERGENCE),
      pressure: over(shaders.PRESSURE),
      project: over(shaders.PROJECT),
      stretch: over(shaders.STRETCH),
      solid: new Program(gl, shaders.SOLID_BOX, shaders.SOLID),
      step: new Program(gl, shaders.PACKET_STEP, shaders.NOTHING, ["v_motion", "v_ride"]),
      packet: new Program(gl, shaders.PACKET, shaders.PACKET_INK),
      strand: new Program(gl, shaders.STRAND, shaders.STRAND_INK),
      surface: over(shaders.SURFACE),
    };
    this.#routeTexture = gl.createTexture();
    this.#boxes = gl.createBuffer();
    this.#boxArray = gl.createVertexArray();
    this.#bare = gl.createVertexArray();
    gl.bindVertexArray(this.#boxArray);
    gl.bindBuffer(gl.ARRAY_BUFFER, this.#boxes);
    gl.enableVertexAttribArray(0);
    gl.vertexAttribPointer(0, 4, gl.FLOAT, false, 20, 0);
    gl.vertexAttribDivisor(0, 1);
    gl.enableVertexAttribArray(1);
    gl.vertexAttribPointer(1, 1, gl.FLOAT, false, 20, 16);
    gl.vertexAttribDivisor(1, 1);
    gl.bindVertexArray(null);
    this.recolour(palette);
    this.#fillPackets();
  }

  recolour(palette: Palette): void {
    this.#palette = palette;
    this.#tables = new Float32Array(palette.tables.flat());
  }

  /** Lays the stream along a new route, keeping the fluid that is already moving. */
  lay(route: Route): void {
    const gl = this.#gl;
    this.#route = route;
    gl.bindTexture(gl.TEXTURE_2D, this.#routeTexture);
    gl.texImage2D(gl.TEXTURE_2D, 0, gl.RGBA32F, SAMPLES, route.strands, 0, gl.RGBA, gl.FLOAT, route.points);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MIN_FILTER, gl.NEAREST);
    gl.texParameteri(gl.TEXTURE_2D, gl.TEXTURE_MAG_FILTER, gl.NEAREST);
  }

  /** What the fluid parts around: left, top, width, height and hardness (0 to 1) of each, in page pixels. */
  build(boxes: Float32Array): void {
    const gl = this.#gl;
    gl.bindBuffer(gl.ARRAY_BUFFER, this.#boxes);
    gl.bufferData(gl.ARRAY_BUFFER, boxes, gl.DYNAMIC_DRAW);
    this.#boxCount = boxes.length / 5;
  }

  resize(width: number, height: number, quality: Quality): void {
    const gl = this.#gl;
    const canvas = gl.canvas;
    const same = width === this.#width && height === this.#height && quality === this.#quality;
    // A phone fires resize whenever its address bar slides, and new sheets would wipe the fluid each time.
    if (same && this.#flow && devicePixelRatio === this.#screen) return;
    this.#screen = devicePixelRatio;
    this.#width = width;
    this.#height = height;
    const fewer = quality.packets !== this.#quality.packets;
    this.#quality = quality;
    // Hairlines step visibly at one dot per pixel, so a strong machine draws finer than its screen.
    const sharpness = Math.min(Math.max(devicePixelRatio, 1.5), quality.sharpness);
    canvas.width = Math.round(width * sharpness);
    canvas.height = Math.round(height * sharpness);

    for (const pair of [this.#flow, this.#ink, this.#stretch, this.#pressure]) pair?.drop(gl);
    for (const one of [this.#guide, this.#solid, this.#curl]) if (one) drop(gl, one);
    const [cellsWide, cellsHigh] = grid(width, height, quality.cells);
    const [inkWide, inkHigh] = grid(width, height, quality.ink);
    this.#flow = new Pair(gl, cellsWide, cellsHigh);
    this.#stretch = new Pair(gl, cellsWide, cellsHigh);
    this.#pressure = new Pair(gl, cellsWide, cellsHigh);
    this.#guide = sheet(gl, cellsWide, cellsHigh);
    this.#curl = sheet(gl, cellsWide, cellsHigh);
    this.#solid = sheet(gl, cellsWide * 2, cellsHigh * 2);
    this.#ink = new Pair(gl, inkWide, inkHigh);
    if (fewer) this.#fillPackets();
  }

  draw(frame: Frame): void {
    const { seconds, scroll } = frame;
    const shift = scroll - this.#scroll;
    this.#scroll = scroll;
    this.#time += seconds;
    if (!this.#route) return;
    this.#push(frame, shift);
    this.#colour(frame, shift);
    this.#ride(frame, shift);
    this.#show(frame);
  }

  #push(frame: Frame, shift: number): void {
    const gl = this.#gl;
    const { advect, guide, force, curl, divergence, pressure, project, stretch, solid } = this.#programs;
    const [flow, guided, solids, curls, off, squeeze] = [
      this.#flow,
      this.#guide,
      this.#solid,
      this.#curl,
      this.#stretch,
      this.#pressure,
    ];
    const ink = this.#ink;
    if (!flow || !guided || !solids || !curls || !off || !squeeze || !ink) return;
    const { seconds } = frame;
    const texel = [1 / flow.read.width, 1 / flow.read.height] as const;
    gl.disable(gl.BLEND);

    solid.use().set("u_size", this.#width, this.#height).set("u_scroll", frame.scroll);
    this.#into(solids, true);
    gl.enable(gl.BLEND);
    gl.blendEquation(gl.MAX);
    gl.blendFunc(gl.ONE, gl.ONE);
    gl.bindVertexArray(this.#boxArray);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, this.#boxCount);
    gl.blendEquation(gl.FUNC_ADD);

    this.#lay(guide.use(), frame).set("u_speed", PACE * frame.pace);
    this.#into(guided, true);
    this.#ribbons(guide, frame, 2, 30);
    gl.disable(gl.BLEND);

    advect
      .use()
      .set("u_size", this.#width, this.#height)
      .set("u_dt", seconds)
      .set("u_shift", shift)
      .set("u_keep", Math.exp(-seconds * 0.7))
      .texture("u_velocity", 0, flow.read.texture)
      .texture("u_field", 1, flow.read.texture);
    this.#over(flow.write);
    flow.swap();

    curl
      .use()
      .set("u_texel", ...texel)
      .texture("u_velocity", 0, flow.read.texture);
    this.#over(curls);

    force
      .use()
      .set("u_size", this.#width, this.#height)
      .set("u_texel", ...texel)
      .set("u_dt", seconds)
      .set("u_time", this.#time)
      .set("u_scroll", frame.scroll)
      .set("u_slosh", frame.slosh)
      .set("u_pointer", ...frame.pointer)
      .list("u_waves", 4, frame.waves)
      .list("u_ages", 1, frame.ages)
      .texture("u_velocity", 0, flow.read.texture)
      .texture("u_guide", 1, guided.texture)
      .texture("u_solid", 2, solids.texture)
      .texture("u_curl", 3, curls.texture)
      .texture("u_ink", 4, ink.read.texture);
    this.#over(flow.write);
    flow.swap();

    divergence
      .use()
      .set("u_texel", ...texel)
      .texture("u_velocity", 0, flow.read.texture);
    this.#over(curls);
    pressure
      .use()
      .set("u_texel", ...texel)
      .texture("u_divergence", 1, curls.texture);
    for (let round = 0; round < this.#quality.rounds; round++) {
      pressure.texture("u_pressure", 0, squeeze.read.texture);
      this.#over(squeeze.write);
      squeeze.swap();
    }
    project
      .use()
      .set("u_texel", ...texel)
      .texture("u_pressure", 0, squeeze.read.texture)
      .texture("u_velocity", 1, flow.read.texture);
    this.#over(flow.write);
    flow.swap();

    stretch
      .use()
      .set("u_size", this.#width, this.#height)
      .set("u_dt", seconds)
      .set("u_shift", shift)
      .texture("u_field", 0, off.read.texture)
      .texture("u_velocity", 1, flow.read.texture)
      .texture("u_guide", 2, guided.texture);
    this.#over(off.write);
    off.swap();
  }

  #colour(frame: Frame, shift: number): void {
    const gl = this.#gl;
    const [flow, ink] = [this.#flow, this.#ink];
    if (!flow || !ink) return;
    const { drift, inkIn } = this.#programs;
    drift
      .use()
      .set("u_size", this.#width, this.#height)
      .set("u_dt", frame.seconds)
      .set("u_shift", shift)
      .set("u_scroll", frame.scroll)
      .set("u_time", this.#time)
      .set("u_keep", Math.exp(-frame.seconds * 0.6))
      .texture("u_velocity", 0, flow.read.texture)
      .texture("u_field", 1, ink.read.texture);
    this.#over(ink.write);
    ink.swap();

    this.#lay(inkIn.use(), frame)
      .set("u_time", this.#time)
      .set("u_rate", Math.min(0.2, frame.seconds * 0.95 * frame.pace));
    this.#into(ink.read, false);
    gl.enable(gl.BLEND);
    this.#ribbons(inkIn, frame, 1, 7);
    gl.disable(gl.BLEND);
  }

  #ride(frame: Frame, shift: number): void {
    const gl = this.#gl;
    const [from, to] = this.#packets;
    const flow = this.#flow;
    const route = this.#route;
    if (!from || !to || !flow || !route) return;
    this.#lay(this.#programs.step.use(), frame)
      .set("u_size", this.#width, this.#height)
      .set("u_span", frame.from, frame.to)
      .set("u_dt", frame.seconds)
      .set("u_time", this.#time)
      .set("u_shift", shift)
      .set("u_length", route.length)
      .set("u_speed", PACE * frame.pace)
      .set("u_queue", route.heroEnd * QUEUE)
      .set("u_rush", frame.rush)
      .set("u_filled", ...frame.filled)
      .texture("u_velocity", 1, flow.read.texture);
    gl.bindVertexArray(from.step);
    gl.bindBufferBase(gl.TRANSFORM_FEEDBACK_BUFFER, 0, to.buffer);
    gl.enable(gl.RASTERIZER_DISCARD);
    gl.beginTransformFeedback(gl.POINTS);
    gl.drawArrays(gl.POINTS, 0, this.#busy(frame));
    gl.endTransformFeedback();
    gl.disable(gl.RASTERIZER_DISCARD);
    gl.bindBufferBase(gl.TRANSFORM_FEEDBACK_BUFFER, 0, null);
    this.#packets = [to, from];
  }

  #show(frame: Frame): void {
    const gl = this.#gl;
    const [packets] = this.#packets;
    const [ink, solid, off] = [this.#ink, this.#solid, this.#stretch];
    if (!packets || !ink || !solid || !off) return;
    const { surface, strand, packet } = this.#programs;
    const { dark } = this.#palette;
    const glow = dark ? 1 : 0;
    gl.bindFramebuffer(gl.FRAMEBUFFER, null);
    gl.viewport(0, 0, gl.canvas.width, gl.canvas.height);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);
    gl.enable(gl.BLEND);
    gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);

    surface
      .use()
      .set("u_flip", -1)
      .set("u_size", this.#width, this.#height)
      .list("u_colours", 3, frame.colours)
      .set("u_body", dark ? 0.82 : 0.7)
      .set("u_glow", glow)
      .list("u_waves", 4, frame.waves)
      .list("u_ages", 1, frame.ages)
      .texture("u_ink", 0, ink.read.texture)
      .texture("u_solid", 1, solid.texture);
    gl.bindVertexArray(this.#bare);
    gl.drawArrays(gl.TRIANGLES, 0, 3);

    this.#lay(strand.use(), frame)
      .set("u_size", this.#width, this.#height)
      .set("u_span", frame.from, frame.to)
      .set("u_line", dark ? 0.34 : 0.42)
      .set("u_every", STRANDS_APART)
      .set("u_dot", this.#width / gl.canvas.width)
      .whole("u_steps", STRAND_STEPS)
      .texture("u_stretch", 1, off.read.texture)
      .texture("u_solid", 2, solid.texture);
    gl.drawArraysInstanced(
      gl.TRIANGLE_STRIP,
      0,
      STRAND_STEPS * 2,
      Math.ceil((this.#route?.strands ?? 0) / STRANDS_APART),
    );

    this.#lay(packet.use(), frame)
      .set("u_size", this.#width, this.#height)
      .set("u_glow", glow)
      .set("u_alpha", dark ? 0.85 : 0.75)
      .texture("u_solid", 1, solid.texture);
    gl.bindVertexArray(packets.draw);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, 4, this.#busy(frame));
    gl.bindVertexArray(null);
  }

  /** Packets for the stretch on screen, so a short one isn't a solid bar of them. */
  #busy({ from, to }: Frame): number {
    const stretch = (to - from) * (this.#route?.length ?? 0);
    return Math.round(Math.min(this.#quality.packets, stretch * PACKETS_PER_PIXEL));
  }

  /** What every shader that follows the route needs. */
  #lay(program: Program, { scroll, front, closed }: Frame): Program {
    const route = this.#route;
    return program
      .texture("u_route", 7, this.#routeTexture)
      .set("u_scroll", scroll)
      .list("u_tables", 3, this.#tables)
      .set("u_water", ...this.#palette.water)
      .set("u_front", front)
      .set("u_gate", route?.gate ?? 1)
      .set("u_heroEnd", route?.heroEnd ?? 1)
      .set("u_strands", route?.strands ?? 1)
      .set("u_closed", ...closed);
  }

  #ribbons(program: Program, { from, to }: Frame, every: number, width: number): void {
    const gl = this.#gl;
    program
      .set("u_size", this.#width, this.#height)
      .set("u_span", from, to)
      .set("u_width", width)
      .set("u_every", every)
      .whole("u_steps", RIBBON_STEPS);
    gl.blendFunc(gl.ONE, gl.ONE);
    gl.bindVertexArray(this.#bare);
    gl.drawArraysInstanced(gl.TRIANGLE_STRIP, 0, RIBBON_STEPS * 2, Math.ceil((this.#route?.strands ?? 0) / every));
  }

  #into({ frame, width, height }: Sheet, clear: boolean): void {
    const gl = this.#gl;
    gl.bindFramebuffer(gl.FRAMEBUFFER, frame);
    gl.viewport(0, 0, width, height);
    if (!clear) return;
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT);
  }

  /** Runs the program in use over a whole sheet. */
  #over(target: Sheet): void {
    const gl = this.#gl;
    this.#into(target, false);
    gl.bindVertexArray(this.#bare);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  }

  /** Every packet starts past its life, so its first step puts it somewhere on screen. */
  #fillPackets(): void {
    const gl = this.#gl;
    for (const { buffer, step, draw } of this.#packets) {
      gl.deleteBuffer(buffer);
      gl.deleteVertexArray(step);
      gl.deleteVertexArray(draw);
    }
    const count = this.#quality.packets;
    const strands = 72;
    const start = new Float32Array(count * PACKET_FLOATS);
    for (let index = 0; index < count; index++) {
      start.set([0, 0, 0, 0, 0, index % strands, 100, Math.random()], index * PACKET_FLOATS);
    }
    this.#packets = [0, 1].map(() => {
      const buffer = gl.createBuffer();
      gl.bindBuffer(gl.ARRAY_BUFFER, buffer);
      gl.bufferData(gl.ARRAY_BUFFER, start, gl.DYNAMIC_COPY);
      const array = (divisor: number): WebGLVertexArrayObject => {
        const made = gl.createVertexArray();
        gl.bindVertexArray(made);
        for (const place of [0, 1]) {
          gl.enableVertexAttribArray(place);
          gl.vertexAttribPointer(place, 4, gl.FLOAT, false, PACKET_FLOATS * 4, place * 16);
          gl.vertexAttribDivisor(place, divisor);
        }
        gl.bindVertexArray(null);
        return made;
      };
      return { buffer, step: array(0), draw: array(1) };
    });
    gl.bindBuffer(gl.ARRAY_BUFFER, null);
  }
}

function renderer(gl: WebGL2RenderingContext): string {
  const info = gl.getExtension("WEBGL_debug_renderer_info");
  return String(gl.getParameter(info ? info.UNMASKED_RENDERER_WEBGL : gl.RENDERER));
}

function grid(width: number, height: number, short: number): [number, number] {
  const cell = Math.min(width, height) / short;
  return [Math.round(width / cell), Math.round(height / cell)];
}
