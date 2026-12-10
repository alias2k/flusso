// Postgres WAL positions (`0/16B3748`): the two 32-bit halves in hex, high then low.

const LSN = /^([0-9A-Fa-f]{1,8})\/([0-9A-Fa-f]{1,8})$/;

/// The byte offset a position names, or `null` for text that is no LSN.
export function parseLsn(text: string): bigint | null {
  const match = LSN.exec(text);
  if (!match?.[1] || !match[2]) return null;
  return (BigInt(`0x${match[1]}`) << 32n) + BigInt(`0x${match[2]}`);
}

/// How many bytes of WAL `ahead` is past `behind`: negative when it is behind, `null` when either
/// is missing or no LSN.
export function lsnBytes(ahead: string | null, behind: string | null): number | null {
  if (ahead === null || behind === null) return null;
  const a = parseLsn(ahead);
  const b = parseLsn(behind);
  return a === null || b === null ? null : Number(a - b);
}
