import type { Translate } from "@flusso/ui/i18n";
import type { Problem } from "../model/health";

/// A problem's one-line summary in the reader's language, its state words translated too.
export function summary(t: Translate, problem: Problem): string {
  const words = Object.fromEntries(Object.entries(problem.words ?? {}).map(([name, key]) => [name, t(key)]));
  return t(problem.key, { ...problem.vars, ...words });
}
