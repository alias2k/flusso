import { createContext, type ReactNode, useContext, useMemo, useState } from "react";

/// One language's messages: symbolic key (`ns.key`) → ICU message.
export type Catalog = Record<string, string>;

/// What an app hands the provider: its languages, their catalogs, and where the
/// chosen language is remembered.
export interface I18nConfig {
  /// The languages the app ships, by BCP-47 code → the name shown in a picker.
  languages: Record<string, string>;
  /// One catalog per language code. Any key missing from a language falls back
  /// to the `base` catalog, then to the key itself.
  catalogs: Record<string, Catalog>;
  /// The base language, complete by definition (`en`).
  base: string;
  /// The `localStorage` key holding the chosen language.
  storageKey: string;
}

export type Vars = Record<string, string | number>;

/// Index of the brace that closes the one opened at `open`.
function matchBrace(text: string, open: number): number {
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return i;
  }
  return text.length;
}

/// Split a plural/select body (`one {…} other {…}`) into its keyword→message arms.
function parseArms(body: string): { key: string; message: string }[] {
  const arms: { key: string; message: string }[] = [];
  let i = 0;
  while (i < body.length) {
    while (i < body.length && /\s/.test(body[i] ?? "")) i++;
    let key = "";
    while (i < body.length && body[i] !== "{" && !/\s/.test(body[i] ?? "")) key += body[i++];
    while (i < body.length && /\s/.test(body[i] ?? "")) i++;
    if (body[i] !== "{") break;
    const close = matchBrace(body, i);
    arms.push({ key, message: body.slice(i + 1, close) });
    i = close + 1;
  }
  return arms;
}

/// Evaluate one `{…}` placeholder: a bare argument, or an ICU `plural`/`select`.
function formatArg(inner: string, vars: Vars, lang: string): string {
  const c1 = inner.indexOf(",");
  if (c1 === -1) {
    const name = inner.trim();
    return name in vars ? String(vars[name]) : `{${name}}`;
  }
  const name = inner.slice(0, c1).trim();
  const c2 = inner.indexOf(",", c1 + 1);
  const kind = inner.slice(c1 + 1, c2).trim();
  const arms = parseArms(inner.slice(c2 + 1));
  const value = vars[name];

  if (kind === "plural") {
    const n = Number(value);
    const arm =
      arms.find((a) => a.key === `=${n}`) ??
      arms.find((a) => a.key === new Intl.PluralRules(lang).select(n)) ??
      arms.find((a) => a.key === "other");
    return arm ? format(arm.message.replace(/#/g, String(n)), vars, lang) : "";
  }
  if (kind === "select") {
    const arm = arms.find((a) => a.key === String(value)) ?? arms.find((a) => a.key === "other");
    return arm ? format(arm.message, vars, lang) : "";
  }
  return "";
}

/// A small ICU MessageFormat evaluator: named arguments, `plural` and `select`,
/// `#` for the plural number, and `'…'` to quote literal braces (an apostrophe
/// before anything but `{`, `}` or `#` is literal, as in ICU). Enough for the
/// catalog's needs; the syntax is standard ICU, so messages stay portable.
function format(message: string, vars: Vars, lang: string): string {
  let out = "";
  for (let i = 0; i < message.length;) {
    const ch = message[i];
    if (ch === "'") {
      const next = message[i + 1];
      if (next === "'") {
        out += "'";
        i += 2;
      } else if (next !== "{" && next !== "}" && next !== "#") {
        out += "'";
        i++;
      } else {
        const end = message.indexOf("'", i + 1);
        if (end === -1) {
          out += message.slice(i + 1);
          break;
        }
        out += message.slice(i + 1, end);
        i = end + 1;
      }
    } else if (ch === "{") {
      const close = matchBrace(message, i);
      out += formatArg(message.slice(i + 1, close), vars, lang);
      i = close + 1;
    } else {
      out += ch;
      i++;
    }
  }
  return out;
}

export type Translate = (key: string, vars?: Vars) => string;

interface I18n {
  lang: string;
  setLang: (lang: string) => void;
  t: Translate;
}

const I18nContext = createContext<I18n | null>(null);

function initialLang({ languages, base, storageKey }: I18nConfig): string {
  try {
    const saved = localStorage.getItem(storageKey);
    return saved && saved in languages ? saved : base;
  } catch {
    return base;
  }
}

/// Provides `useT()` to the tree, in the language last chosen (or `config.base`).
/// `t` changes only with the language, the storage key, or the identity of the
/// active or base catalog, so `config` itself may be a fresh object each render.
export function I18nProvider({ config, children }: { config: I18nConfig; children: ReactNode }) {
  const [lang, setLangState] = useState(() => initialLang(config));
  const { storageKey } = config;
  const active = config.catalogs[lang];
  const fallback = config.catalogs[config.base];
  const value = useMemo<I18n>(() => {
    const setLang = (next: string) => {
      setLangState(next);
      try {
        localStorage.setItem(storageKey, next);
      } catch {
        /* private mode — language just won't persist */
      }
    };
    const t: Translate = (key, vars = {}) => format(active?.[key] ?? fallback?.[key] ?? key, vars, lang);
    return { lang, setLang, t };
  }, [active, fallback, storageKey, lang]);
  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

/// Access the translator and current language. `t("ns.key", vars?)` resolves the
/// key against the active catalog (falling back to the base one) and renders its
/// ICU message with `vars`.
export function useT(): I18n {
  const ctx = useContext(I18nContext);
  if (!ctx) throw new Error("useT must be used within I18nProvider");
  return ctx;
}
