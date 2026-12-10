// What the header and the instance menu say of each instance's health.
//
//   const troubled = worstOf(otherLevels); // the header's dot and count
//   const { key, vars } = problemsText(view.health); // a menu row's second line

import { levelCounts } from "./groups.ts";
import { LEVEL_KEY, type Health, type Level } from "./health.ts";

/// The instances with problems among some: how many, and the worst level one of them has.
export interface Troubled {
  level: "red" | "amber";
  count: number;
}

/// The troubled ones among instances of these levels; `null` when each is fine or not known yet.
export function worstOf(levels: readonly Level[]): Troubled | null {
  const troubled = levels.filter((level) => level === "red" || level === "amber");
  if (troubled.length === 0) return null;
  return { level: troubled.includes("red") ? "red" : "amber", count: troubled.length };
}

/// What's wrong with an instance in one line, as a catalog key and its values.
export function problemsText(health: Health): { key: string; vars?: Record<string, number> } {
  if (health.level === "unknown") return { key: LEVEL_KEY.unknown };
  const { red, amber } = levelCounts(health.problems);
  if (red > 0 && amber > 0) return { key: "menu.redAndAmber", vars: { red, amber } };
  if (red > 0) return { key: "menu.red", vars: { red } };
  if (amber > 0) return { key: "menu.amber", vars: { amber } };
  return { key: "menu.noProblems" };
}
