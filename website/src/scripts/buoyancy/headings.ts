/** Each heading's words surface one after another the first time it scrolls into view. */
import { motionIsReduced, onMotionChange } from "../motion";
import { springEasing } from "./spring";

const SECONDS = 1.3;
const STAGGER = 65;
const EASING = springEasing({ stiffness: 90, damping: 11.5, mass: 1 }, SECONDS);
const DROPPED = { transform: "translateY(115%) rotate(7deg)" };

interface Word {
  readonly outer: HTMLElement;
  readonly inner: HTMLElement;
}

interface Position {
  readonly x: number;
  readonly y: number;
}

/** The heading's text cut at its spaces. A word keeps its markup, also where that covers only part of it. */
function split(heading: HTMLElement): { content: Node[]; words: Word[]; were: Position[] } {
  const content: Node[] = [];
  const words: Word[] = [];
  const were: Position[] = [];
  let word: Word | undefined;

  for (const child of heading.childNodes) {
    const markup = child instanceof HTMLElement ? child : undefined;
    const text = markup ? markup.firstChild : child;
    if (!(text instanceof Text)) continue;
    for (const { 0: piece, index } of text.data.matchAll(/\s+|\S+/g)) {
      if (/^\s/.test(piece)) {
        content.push(new Text(piece.includes("\u00a0") ? piece : " "));
        word = undefined;
        continue;
      }
      if (!word) {
        const outer = document.createElement("span");
        const inner = document.createElement("span");
        outer.className = "surface-line";
        inner.className = "surface-word";
        outer.append(inner);
        word = { outer, inner };
        words.push(word);
        content.push(outer);
        const range = new Range();
        range.setStart(text, index);
        range.setEnd(text, index + 1);
        const { x, y } = range.getBoundingClientRect();
        were.push({ x, y });
      }
      const part = markup?.cloneNode(false);
      if (part instanceof HTMLElement) {
        part.append(piece);
        word.inner.append(part);
      } else word.inner.append(piece);
    }
  }
  return { content, words, were };
}

/** Splits the heading, or leaves it alone when that would move a word or lose any text. */
function prepare(heading: HTMLElement): { words: Word[]; restore: () => void } | undefined {
  const original = [...heading.childNodes];
  const spoken = heading.textContent.replace(/\s+/g, " ").trim();
  const { content, words, were } = split(heading);
  heading.replaceChildren(...content);
  const restore = (): void => {
    heading.replaceChildren(...original);
    heading.removeAttribute("aria-label");
  };

  const stays = words.every(({ outer }, index) => {
    const { x, y } = outer.getBoundingClientRect();
    const was = were[index];
    return was !== undefined && Math.abs(was.x - x) < 1.5 && Math.abs(was.y - y) < heading.offsetHeight / 4 + 4;
  });
  if (!stays || heading.textContent.replace(/\s+/g, " ").trim() !== spoken) {
    restore();
    return undefined;
  }
  // Read as one line, not word by word, while the words are boxes of their own.
  heading.setAttribute("aria-label", spoken);
  return { words, restore };
}

function surface(heading: HTMLElement): void {
  const ready = prepare(heading);
  if (!ready) return;
  const { words, restore } = ready;
  heading.dataset["surface"] = "";

  const finish = (): void => {
    observer.disconnect();
    delete heading.dataset["surface"];
    restore();
  };
  const observer = new IntersectionObserver(
    (entries) => {
      if (!entries.some((entry) => entry.isIntersecting)) return;
      observer.disconnect();
      const rises = words.map(({ inner }, index) =>
        inner.animate([DROPPED, { transform: "none" }], {
          duration: SECONDS * 1000,
          delay: index * STAGGER,
          easing: EASING,
          fill: "backwards",
        }),
      );
      delete heading.dataset["surface"];
      void Promise.allSettled(rises.map((rise) => rise.finished)).then(() => {
        if (words[0]?.outer.isConnected) finish();
      });
    },
    { rootMargin: "0px 0px -12% 0px" },
  );
  observer.observe(heading);
  onMotionChange(() => {
    if (motionIsReduced() && words[0]?.outer.isConnected) finish();
  });
}

/** Waits for the fonts, since a word's place is only known once its letters are the final ones. */
export async function startHeadings(): Promise<void> {
  if (motionIsReduced()) return;
  await document.fonts.ready;
  for (const heading of document.querySelectorAll<HTMLElement>("main h2")) {
    if (heading.getBoundingClientRect().top > window.innerHeight) surface(heading);
  }
}
