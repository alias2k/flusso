/** The light and dark themes: which one is on, changing it, and hearing about a change. */
export type Theme = "light" | "dark";

const KEY = "flusso-site-theme";
const CHANGED = "flusso:theme";
const system = matchMedia("(prefers-color-scheme: dark)");

export function darkIsOn(): boolean {
  const chosen = document.documentElement.dataset["theme"];
  return chosen ? chosen === "dark" : system.matches;
}

export function chooseTheme(theme: Theme): void {
  document.documentElement.dataset["theme"] = theme;
  try {
    localStorage.setItem(KEY, theme);
  } catch {
    // Storage is blocked: the choice lasts for this page.
  }
  document.dispatchEvent(new Event(CHANGED));
}

/** Calls back whenever the colours on the page change, by the switch or by the system. */
export function onThemeChange(callback: () => void): void {
  document.addEventListener(CHANGED, callback);
  system.addEventListener("change", callback);
}

/** The current value of a colour token, for drawing on a canvas. */
export function token(name: `--${string}`): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}
