/** Paints the lanes on a canvas laid over the demo's rows. Places come from the page's own elements. */
import { columnGap, sinkLanes, STRANDS_PER_LANE, tableTracks, type Lane, type Places, type Track } from "./lanes.ts";
import { BUILD_SECONDS, SINK_SECONDS, TABLES, type DeliverySimulation, type Mode } from "./simulation.ts";

const PACKET = 10;
const MOST_PACKETS_DRAWN = 1400;
const PILE_SETTLES_PER_SECOND = 9;

interface Colours {
  readonly document: string;
  readonly alarm: string;
  readonly tables: readonly string[];
}

export class Drawing {
  readonly #canvas: HTMLCanvasElement;
  readonly #context: CanvasRenderingContext2D;
  readonly #root: HTMLElement;
  #colours: Colours;
  #tables: Track[][] = [];
  #lanes: Lane[] = [];
  #strands: { colour: string; path: Path2D }[] = [];
  /** The column at the front of each pile, as drawn: it slides after the real one when a batch lands. */
  readonly #fronts: number[] = [];

  constructor(root: HTMLElement, canvas: HTMLCanvasElement, context: CanvasRenderingContext2D) {
    this.#root = root;
    this.#canvas = canvas;
    this.#context = context;
    this.#colours = readColours(root);
    this.measure();
  }

  measure(): void {
    this.#colours = readColours(this.#root);
    const { width, height } = this.#canvas.getBoundingClientRect();
    const scale = Math.min(devicePixelRatio, 2);
    this.#canvas.width = Math.round(width * scale);
    this.#canvas.height = Math.round(height * scale);
    this.#context.setTransform(scale, 0, 0, scale, 0, 0);
    const places = readPlaces(this.#root, this.#canvas);
    this.#tables = tableTracks(places);
    this.#lanes = sinkLanes(places);
    this.#strands = [
      ...this.#tables.map((tracks, index) => ({ colour: this.#colours.tables[index] ?? "", path: joined(tracks) })),
      ...this.#lanes.map(({ tracks }) => ({ colour: this.#colours.document, path: joined(tracks) })),
    ];
  }

  paint(simulation: DeliverySimulation, seconds: number): void {
    const context = this.#context;
    context.clearRect(0, 0, this.#canvas.width, this.#canvas.height);
    context.lineCap = "round";
    this.#paintStrands();
    this.#paintUnbuilt(simulation);
    const { sinks } = simulation.readings();
    for (const [index, lane] of this.#lanes.entries()) {
      this.#paintLane(simulation, index, lane, seconds);
      this.#paintGate(lane, sinks[index]?.mode ?? "flowing");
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

  #paintUnbuilt(simulation: DeliverySimulation): void {
    this.#context.lineWidth = 2.5;
    for (const change of simulation.unbuilt()) {
      const table = TABLES.indexOf(change.table);
      const tracks = this.#tables[table];
      const track = tracks?.[change.seq % tracks.length];
      if (!track) continue;
      const head = ((simulation.now - change.readAt) / BUILD_SECONDS) * track.length;
      this.#context.strokeStyle = this.#colours.tables[table] ?? "";
      this.#context.beginPath();
      this.#packet(track, head, PACKET);
      this.#context.stroke();
    }
  }

  #paintLane(simulation: DeliverySimulation, index: number, lane: Lane, seconds: number): void {
    const changes = simulation.unlanded(index);
    const last = changes.at(-1);
    const first = changes[0];
    if (!first || !last) return;
    const waiting = simulation.readings().sinks[index]?.waiting ?? 0;
    const front = this.#settledFront(index, columnOf(first.seq), seconds);
    const gap = columnGap(Math.ceil(waiting / STRANDS_PER_LANE), lane.room);
    const packet = Math.min(PACKET, Math.max(1, gap - 3));
    const every = Math.ceil(waiting / MOST_PACKETS_DRAWN) || 1;

    this.#context.strokeStyle = this.#colours.document;
    this.#context.lineWidth = 2.5;
    this.#context.beginPath();
    for (const [rank, change] of changes.entries()) {
      const flying = simulation.now - change.readAt - BUILD_SECONDS;
      if (flying <= 0) break;
      if (rank < waiting && columnOf(change.seq) % every !== 0) continue;
      const track = lane.tracks[change.seq % STRANDS_PER_LANE];
      if (!track) continue;
      const flown = (flying / (SINK_SECONDS[index] ?? 1)) * track.length;
      const queued = track.length - 5 - (columnOf(change.seq) - front) * gap;
      this.#packet(track, Math.min(flown, queued), rank < waiting ? packet : PACKET);
    }
    this.#context.stroke();
  }

  #packet(track: Track, head: number, length: number): void {
    if (head <= 0) return;
    const front = track.at(head);
    const back = track.at(Math.max(0, head - length));
    this.#context.moveTo(back.x, back.y);
    this.#context.lineTo(front.x, front.y);
  }

  #settledFront(index: number, front: number, seconds: number): number {
    const shown = this.#fronts[index] ?? front;
    const settled = front + (shown - front) * Math.exp(-seconds * PILE_SETTLES_PER_SECOND);
    this.#fronts[index] = settled;
    return settled;
  }

  #paintGate({ gate }: Lane, mode: Mode): void {
    const context = this.#context;
    context.strokeStyle = mode === "stopped" ? this.#colours.alarm : this.#colours.document;
    context.lineWidth = 3;
    context.beginPath();
    const reach = mode === "stopped" ? 24 : 20;
    if (mode === "stopped") {
      context.moveTo(gate.x, gate.y - reach);
      context.lineTo(gate.x, gate.y + reach);
    } else {
      context.moveTo(gate.x, gate.y - reach);
      context.lineTo(gate.x, gate.y - reach - 5);
      context.moveTo(gate.x, gate.y + reach);
      context.lineTo(gate.x, gate.y + reach + 5);
    }
    context.stroke();
  }
}

function columnOf(seq: number): number {
  return Math.floor(seq / STRANDS_PER_LANE);
}

function joined(tracks: readonly Track[]): Path2D {
  return new Path2D(tracks.map(({ d }) => d).join(""));
}

function readColours(root: HTMLElement): Colours {
  const style = getComputedStyle(root);
  const colour = (name: string): string => style.getPropertyValue(name).trim();
  return {
    document: colour("--water"),
    alarm: colour("--alarm"),
    tables: TABLES.map((table) => colour(`--stream-${table}`)),
  };
}

function readPlaces(root: HTMLElement, canvas: HTMLCanvasElement): Places {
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
    lanes: boxes("track").map((box) => ({
      from: { x: box.x, y: box.y + box.height / 2 },
      to: { x: box.right - 4, y: box.y + box.height / 2 },
    })),
  };
}
