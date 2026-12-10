/// The two colour schemes. Dark is the default: the palette's `:root` is dark,
/// and `html[data-theme="light"]` switches it.
export type Theme = "dark" | "light";

/// The theme last chosen under `storageKey`, else dark.
export function storedTheme(storageKey: string): Theme {
  try {
    return localStorage.getItem(storageKey) === "light" ? "light" : "dark";
  } catch {
    return "dark";
  }
}

/// Show `theme` on the page (`html[data-theme]`, which the palette and the
/// `dark:` variant read) and remember it under `storageKey`.
export function applyTheme(theme: Theme, storageKey: string): void {
  document.documentElement.dataset.theme = theme;
  try {
    localStorage.setItem(storageKey, theme);
  } catch {
    /* storage disabled */
  }
}
