// The route is `#/<instance>`: the selected instance, encoded.

import { useEffect, useState } from "react";

function fromHash(): string | null {
  const hash = window.location.hash;
  if (!hash.startsWith("#/") || hash.length === 2) return null;
  try {
    return decodeURIComponent(hash.slice(2));
  } catch {
    return null;
  }
}

/// The link to `instance`'s page.
export function hrefOf(instance: string): string {
  return `#/${encodeURIComponent(instance)}`;
}

/// The instance the hash names, following it as it changes.
export function useRoute(): string | null {
  const [route, setRoute] = useState(fromHash);
  useEffect(() => {
    const follow = () => setRoute(fromHash());
    window.addEventListener("hashchange", follow);
    return () => window.removeEventListener("hashchange", follow);
  }, []);
  return route;
}

/// Point the hash at `instance` without a history entry.
export function replaceRoute(instance: string): void {
  window.history.replaceState(null, "", hrefOf(instance));
}
