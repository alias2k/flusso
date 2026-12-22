/** Follows a field from the schema to the mapping: selects it on both, tells its note and runs strands between them. */
import { bundle, path, type Band } from "../strands/strands";

const SVG = "http://www.w3.org/2000/svg";
/** Strands between the two blocks of the selected field. */
const STRANDS = 9;

interface Stage {
  readonly root: HTMLElement;
  readonly schema: HTMLElement;
  readonly mapping: HTMLElement;
  readonly links: SVGSVGElement;
  readonly note: HTMLElement;
  readonly excerpt: HTMLElement;
}

function part<T extends Element>(root: Element, name: string): T {
  const found = root.querySelector<T>(`[data-part="${name}"]`);
  if (!found) throw new Error(`The schema section has no "${name}" part.`);
  return found;
}

function blockOf(panel: Element, field: string): HTMLElement | null {
  return panel.querySelector<HTMLElement>(`[data-field="${field}"]`);
}

function fieldAt(target: EventTarget | null): string | undefined {
  if (!(target instanceof Element)) return undefined;
  return target.closest<HTMLElement>("[data-field]")?.dataset["field"];
}

function edgeOf(block: Element, x: number, top: number): Band {
  const box = block.getBoundingClientRect();
  return { x, y: box.top - top + box.height / 2, spread: box.height };
}

function draw(link: Element, name: string, d: string): void {
  let line = link.querySelector(`.${name}`);
  if (!line) {
    line = document.createElementNS(SVG, "path");
    line.setAttribute("class", name);
    if (name === "thread") line.setAttribute("pathLength", "1");
    link.append(line);
  }
  line.setAttribute("d", d);
}

/** Redraws every link. Runs when the layout changes, never while one is only being selected. */
function layOut(stage: Stage): void {
  const box = stage.links.getBoundingClientRect();
  if (box.width === 0) return;
  stage.links.setAttribute("viewBox", `0 0 ${box.width} ${box.height}`);
  for (const link of stage.links.querySelectorAll("[data-link]")) {
    const field = link.getAttribute("data-link") ?? "";
    const from = blockOf(stage.schema, field);
    const to = blockOf(stage.mapping, field);
    if (!from || !to) continue;
    const ends = [edgeOf(from, 0, box.top), edgeOf(to, box.width, box.top)];
    draw(link, "fan", bundle(ends, STRANDS).map(path).join(""));
    draw(link, "thread", path(ends));
  }
}

function tell(stage: Stage, field: string): void {
  for (const note of stage.note.querySelectorAll<HTMLElement>("[data-note]")) {
    note.hidden = note.dataset["note"] !== field;
  }
}

function showExcerpt(stage: Stage, field: string): void {
  const block = blockOf(stage.mapping, field);
  if (block) stage.excerpt.replaceChildren(block.cloneNode(true));
}

function mark(stage: Stage, field: string): void {
  for (const block of stage.root.querySelectorAll<HTMLElement>("[data-field]")) {
    const isOn = block.dataset["field"] === field;
    block.toggleAttribute("data-on", isOn);
    block.querySelector(":scope > .handle")?.setAttribute("aria-pressed", String(isOn));
  }
  for (const link of stage.links.querySelectorAll("[data-link]")) {
    link.toggleAttribute("data-on", link.getAttribute("data-link") === field);
  }
}

function start(root: HTMLElement): void {
  const stage: Stage = {
    root,
    schema: part(root, "schema"),
    mapping: part(root, "mapping"),
    links: part(root, "links"),
    note: part(root, "note"),
    excerpt: part(root, "excerpt"),
  };
  let selected = root.querySelector<HTMLElement>("[data-on]")?.dataset["field"];

  const select = (field: string | undefined): void => {
    if (!field || field === selected) return;
    selected = field;
    mark(stage, field);
    tell(stage, field);
    showExcerpt(stage, field);
  };

  for (const panel of [stage.schema, stage.mapping]) {
    panel.addEventListener("click", (event) => select(fieldAt(event.target)));
    panel.addEventListener("focusin", (event) => select(fieldAt(event.target)));
    panel.addEventListener("pointerover", (event) => {
      if (event.pointerType === "mouse") select(fieldAt(event.target));
    });
  }
  new ResizeObserver(() => layOut(stage)).observe(stage.links);
}

const root = document.querySelector<HTMLElement>("[data-schema]");
if (root) start(root);
