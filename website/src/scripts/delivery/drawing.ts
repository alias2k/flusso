/** Paints the demo on a canvas laid over its rows: strands into the build point, and out of it to one tank per sink. */
import { darkIsOn, token } from "../theme.ts";
import { sinkTracks, tableTracks, type Places, type Track } from "./lanes.ts";
import { BUILD_SECONDS, SINK_SECONDS, TABLES, type DeliverySimulation } from "./simulation.ts";
import { Tank, type TankColours } from "./tank.ts";

const PACKET = 11;
/** The end of a document's way to its sink, which it falls instead of following a strand. */
const FALL_SECONDS = 0.35;
const LONGEST_WAY = BUILD_SECONDS + Math.max(...SINK_SECONDS);

interface Colours extends TankColours {
  readonly tables: readonly string[];
}

export class Drawing {
  readonly tanks: readonly Tank[] = SINK_SECONDS.map(() => new Tank());
  readonly #canvas: HTMLCanvasElement;
  readonly #context: CanvasRenderingContext2D;
  readonly #root: HTMLElement;
  readonly #landed: number[] = [];
  readonly #dropped: number[] = [];
  #colours: Colours = readColours();
  #tables: Track[][] = [];
  #lanes: Track[][] = [];
  #strands: { colour: string; path: Path2D }[] = [];

  constructor(root: HTMLElement, canvas: HTMLCanvasElement, context: CanvasRenderingContext2D) {
    this.#root = root;
    this.#canvas = canvas;
    this.#context = context;
    this.measure();
  }

  measure(): void {
    this.#colours = readColours();
    const { width, height } = this.#canvas.getBoundingClientRect();
    const scale = Math.min(devicePixelRatio, 2);
    this.#canvas.width = Math.round(width * scale);
    this.#canvas.height = Math.round(height * scale);
    this.#context.setTransform(scale, 0, 0, scale, 0, 0);
    const { build, tables, tracks } = readBoxes(this.#root, this.#canvas);
    for (const [index, tank] of this.tanks.entries()) {
      const box = tracks[index];
      if (box) tank.place(box, this.#context, this.#colours);
    }
    const places: Places = { build, tables, inlets: this.tanks.map(({ inlet }) => inlet) };
    this.#tables = tableTracks(places);
    this.#lanes = sinkTracks(places);
    this.#strands = [
      ...this.#tables.map((bundle, index) => ({ colour: this.#colours.tables[index] ?? "", path: joined(bundle) })),
      ...this.#lanes.map((bundle) => ({ colour: this.#colours.document, path: joined(bundle) })),
    ];
  }

  /** Moves the liquid on by some seconds; `Infinity` shows it settled. */
  paint(simulation: DeliverySimulation, seconds: number): void {
    const context = this.#context;
    context.clearRect(0, 0, this.#canvas.width, this.#canvas.height);
    context.lineCap = "round";
    this.#paintStrands();
    this.#paintPackets(simulation, seconds);
    for (const [index, { landed, waiting, mode }] of simulation.readings().sinks.entries()) {
      const tank = this.tanks[index];
      tank?.advance(seconds, waiting, landed - (this.#landed[index] ?? landed), mode);
      tank?.paint(context, this.#colours);
      this.#landed[index] = landed;
    }
  }

  #paintStrands(): void {
    this.#context.lineWidth = 1;
    this.#context.globalAlpha = 0.32;
    for (const { colour, path } of this.#strands) {
      this.#context.strokeStyle = colour;
      this.#context.stroke(path);
    }
    this.#context.globalAlpha = 1;
  }

  #paintPackets(simulation: DeliverySimulation, seconds: number): void {
    this.#context.lineWidth = 2.5;
    for (const change of simulation.recent(LONGEST_WAY)) {
      const age = simulation.now - change.readAt;
      if (age < BUILD_SECONDS) {
        const table = TABLES.indexOf(change.table);
        this.#packet(this.#tables[table], change.seq, age / BUILD_SECONDS, this.#colours.tables[table] ?? "");
        continue;
      }
      for (const [index, lane] of this.#lanes.entries()) {
        const share = (age - BUILD_SECONDS) / ((SINK_SECONDS[index] ?? 1) - FALL_SECONDS);
        if (share < 1) this.#packet(lane, change.seq, share, this.#colours.bright);
        else this.#drop(index, change.seq, seconds);
      }
    }
  }

  #drop(index: number, seq: number, seconds: number): void {
    if (seq <= (this.#dropped[index] ?? 0)) return;
    this.#dropped[index] = seq;
    if (seconds > 0 && seconds !== Infinity) this.tanks[index]?.receive();
  }

  #packet(tracks: readonly Track[] | undefined, seq: number, share: number, colour: string): void {
    const track = tracks?.[seq % (tracks.length || 1)];
    if (!track || share <= 0) return;
    const head = share * track.length;
    const front = track.at(head);
    const back = track.at(Math.max(0, head - PACKET));
    const context = this.#context;
    context.strokeStyle = colour;
    context.beginPath();
    context.moveTo(back.x, back.y);
    context.lineTo(front.x, front.y);
    context.stroke();
  }
}

function joined(tracks: readonly Track[]): Path2D {
  return new Path2D(tracks.map(({ d }) => d).join(""));
}

function readColours(): Colours {
  return {
    document: token("--water"),
    bright: token("--water-bright"),
    alarm: token("--alarm"),
    glass: token("--rule-strong"),
    sunk: token("--paper-sunk"),
    ink: token("--ink"),
    dark: darkIsOn(),
    tables: TABLES.map((table) => token(`--stream-${table}`)),
  };
}

function readBoxes(root: HTMLElement, canvas: HTMLCanvasElement) {
  const origin = canvas.getBoundingClientRect();
  const boxes = (name: string): DOMRect[] =>
    Array.from(root.querySelectorAll(`[data-delivery="${name}"]`), (element) => {
      const { x, y, width, height } = element.getBoundingClientRect();
      return new DOMRect(x - origin.x, y - origin.y, width, height);
    });
  const build = boxes("build")[0] ?? new DOMRect();
  return {
    build: { x: build.x + build.width / 2, y: build.y + build.height / 2 },
    tables: boxes("table").map((box) => ({ x: box.right, y: box.y + box.height / 2 })),
    tracks: boxes("track"),
  };
}
