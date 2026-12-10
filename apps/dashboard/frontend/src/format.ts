// Numbers as the page shows them: bytes in binary units, durations in their two largest units,
// instants in the reader's language and zone.

const BYTE_UNITS = ["B", "KiB", "MiB", "GiB", "TiB"];

/// `3211264` → `3.1 MiB`; a negative count keeps its sign.
export function formatBytes(bytes: number, lang: string): string {
  let value = Math.abs(bytes);
  let unit = 0;
  while (value >= 1024 && unit < BYTE_UNITS.length - 1) {
    value /= 1024;
    unit++;
  }
  const digits = unit === 0 || value >= 100 ? 0 : 1;
  const number = new Intl.NumberFormat(lang, { maximumFractionDigits: digits }).format(Math.sign(bytes) * value);
  return `${number} ${BYTE_UNITS[unit] ?? ""}`;
}

/// `412` → `6m 52s`, `90061` → `1d 1h`, `4.2` → `4.2s`.
export function formatDuration(seconds: number, lang: string): string {
  if (seconds < 60) return `${new Intl.NumberFormat(lang, { maximumFractionDigits: 1 }).format(seconds)}s`;
  const whole = Math.floor(seconds);
  const parts: [number, string][] = [
    [Math.floor(whole / 86400), "d"],
    [Math.floor((whole % 86400) / 3600), "h"],
    [Math.floor((whole % 3600) / 60), "m"],
    [whole % 60, "s"],
  ];
  const first = parts.findIndex(([n]) => n > 0);
  return parts
    .slice(first, first + 2)
    .map(([n, unit]) => `${n}${unit}`)
    .join(" ");
}

/// An RFC 3339 instant in the reader's language, or the text as written when it doesn't parse.
export function formatInstant(text: string, lang: string): string {
  const date = new Date(text);
  return Number.isNaN(date.getTime()) ? text : date.toLocaleString(lang);
}
