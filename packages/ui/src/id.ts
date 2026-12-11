// Random ids for things that live in the browser alone.
//
// `crypto.randomUUID` only exists in a secure context (HTTPS, or loopback),
// and a flusso page is often opened over plain HTTP on a machine's address.
// `crypto.getRandomValues` exists everywhere.

/// A random id, 128 bits in lowercase hex.
export function randomId(): string {
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (byte) => byte.toString(16).padStart(2, "0")).join("");
}
