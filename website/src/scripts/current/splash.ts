/** How any part of the page disturbs the smoke behind it, without knowing whether that smoke is running. */
export interface Splash {
  /** Where, in viewport pixels. */
  readonly x: number;
  readonly y: number;
  /** 1 is a drop, 3 is a wave. */
  readonly power: number;
  /** A token name, such as `--stream-users`. The documents' green when left out. */
  readonly colour?: `--${string}`;
}

const NAME = "flusso:splash";

export function splash(drop: Splash): void {
  window.dispatchEvent(new CustomEvent<Splash>(NAME, { detail: drop }));
}

/** Splashes in the middle of an element. */
export function splashAt(element: Element, power: number, colour?: `--${string}`): void {
  const box = element.getBoundingClientRect();
  const drop = { x: box.left + box.width / 2, y: box.top + box.height / 2, power };
  splash(colour === undefined ? drop : { ...drop, colour });
}

export function onSplash(callback: (drop: Splash) => void): void {
  window.addEventListener(NAME, (event) => callback((event as CustomEvent<Splash>).detail));
}
