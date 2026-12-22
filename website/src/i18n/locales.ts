/** Every language the site is published in, default first. Adding one here makes the build ask for its catalog. */
export const LOCALES = ["en", "it", "pl", "de", "es", "fr"] as const;

export type Locale = (typeof LOCALES)[number];

/** Served at the site's root; the others get a folder of their own (`/it/`). */
export const DEFAULT_LOCALE: Locale = "en";

/** Each language's own name for itself, as the switcher shows it. */
export const LOCALE_NAMES: Record<Locale, string> = {
  en: "English",
  it: "Italiano",
  pl: "Polski",
  de: "Deutsch",
  es: "Español",
  fr: "Français",
};
