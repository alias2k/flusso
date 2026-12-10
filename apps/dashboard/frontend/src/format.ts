// Numbers as the page shows them: bytes in binary units, durations in their two largest units,
// instants in the reader's language and zone. Units come from the catalog (`unit.*`), so each
// language writes its own (Italian days are `g`).
//
//   formatBytes(3211264, lang, t); // "3.1 MiB"

import type { Translate } from "@flusso/ui/i18n";

const BYTE_UNITS = ["unit.bytes", "unit.kibibytes", "unit.mebibytes", "unit.gibibytes", "unit.tebibytes"];

/// `3211264` → `3.1 MiB`; a negative count keeps its sign.
export function formatBytes(bytes: number, lang: string, t: Translate): string {
  let value = Math.abs(bytes);
  let unit = 0;
  while (value >= 1024 && unit < BYTE_UNITS.length - 1) {
    value /= 1024;
    unit++;
  }
  const digits = unit === 0 || value >= 100 ? 0 : 1;
  const n = new Intl.NumberFormat(lang, { maximumFractionDigits: digits }).format(Math.sign(bytes) * value);
  return t(BYTE_UNITS[unit] ?? "unit.bytes", { n });
}

/// `412` → `6m 52s`, `90061` → `1d 1h`, `4.2` → `4.2s`.
export function formatDuration(seconds: number, lang: string, t: Translate): string {
  if (seconds < 60) {
    return t("unit.seconds", { n: new Intl.NumberFormat(lang, { maximumFractionDigits: 1 }).format(seconds) });
  }
  const whole = Math.floor(seconds);
  const parts: [number, string][] = [
    [Math.floor(whole / 86400), "unit.days"],
    [Math.floor((whole % 86400) / 3600), "unit.hours"],
    [Math.floor((whole % 3600) / 60), "unit.minutes"],
    [whole % 60, "unit.seconds"],
  ];
  const first = parts.findIndex(([n]) => n > 0);
  return parts
    .slice(first, first + 2)
    .map(([n, unit]) => t(unit, { n: String(n) }))
    .join(" ");
}

/// An RFC 3339 instant in the reader's language, or the text as written when it doesn't parse.
export function formatInstant(text: string, lang: string): string {
  const date = new Date(text);
  return Number.isNaN(date.getTime()) ? text : date.toLocaleString(lang);
}
