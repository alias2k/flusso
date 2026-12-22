/**
 * Translations, resolved at build time: every page is rendered once per language and ships only its own text.
 *
 * English (`locales/en/`) is the source. Its shape is the `Catalog` type, and every other language is declared as one,
 * so a missing, extra or misspelt key fails `npm run typecheck`.
 */
import en from "./locales/en";
import it from "./locales/it";
import pl from "./locales/pl";
import de from "./locales/de";
import es from "./locales/es";
import fr from "./locales/fr";
import { DEFAULT_LOCALE, type Locale } from "./locales";

export * from "./locales";

type Widen<T> = T extends string
  ? string
  : T extends readonly (infer Item)[]
    ? readonly Widen<Item>[]
    : { readonly [Key in keyof T]: Widen<T[Key]> };

export type Catalog = Widen<typeof en>;

const CATALOGS: Record<Locale, Catalog> = { en, it, pl, de, es, fr };

export function catalog(locale: Locale): Catalog {
  return CATALOGS[locale];
}

/** The site-absolute path of a language's page, `base` included. */
export function localePath(locale: Locale): string {
  const base = import.meta.env.BASE_URL.replace(/\/$/, "");
  return locale === DEFAULT_LOCALE ? `${base}/` : `${base}/${locale}/`;
}

/** Turns the two marks a translation may hold into HTML: `` `code` `` and `*emphasis*`. Everything else is escaped. */
export function rich(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replace(/`([^`]+)`/g, "<code>$1</code>")
    .replace(/\*([^*]+)\*/g, "<em>$1</em>");
}
