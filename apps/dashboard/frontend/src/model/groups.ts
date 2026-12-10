// The problems list grouped by kind, so a reindex of 150 indexes is one line ("150 lanes are being
// rebuilt") instead of 150, and the header's counts per level.
//
// Problems group when they share their level, their summary's catalog key and its state words
// (a refused lane and a blocked one are two groups); only the kinds in `GROUP_KEY`, the ones that
// can repeat, group at all. Groups follow the order `health` lists their first problems in, which
// puts red before amber. A group of one shows as its problem; a larger one has a title, and is listed open
// up to `GROUP_OPEN_MAX` problems, folded beyond.
//
//   const groups = groupProblems(health.problems);
//   const { red, amber } = levelCounts(health.problems);

import type { Problem } from "./health.ts";

/// The catalog key of each repeatable problem's group title, by the problem's own key. Each
/// title takes `n`, the group's size, and the problems' state words.
export const GROUP_KEY: Record<string, string> = {
  "health.indexDown": "groups.indexDown",
  "health.sinkFailed": "groups.sinkFailed",
  "health.quarantined": "groups.quarantined",
  "health.lane": "groups.lane",
  "health.scriptFailures": "groups.scriptFailures",
  "health.laneAttaching": "groups.laneAttaching",
  "health.laneRebuilding": "groups.laneRebuilding",
  "health.backfillRetrying": "groups.backfillRetrying",
  "health.unknownSinkPhase": "groups.unknownSinkPhase",
  "health.unknownLane": "groups.unknownLane",
  "health.unknownIndexState": "groups.unknownIndexState",
  "health.unknownBackfillState": "groups.unknownBackfillState",
};

/// The largest group listed open.
export const GROUP_OPEN_MAX = 3;

/// Problems of one kind and level.
export interface ProblemGroup {
  key: string;
  level: "red" | "amber";
  /// The group's title, `null` for a group of one (its problem's own summary stands).
  title: { key: string; vars: { n: number }; words: Record<string, string> } | null;
  problems: Problem[];
  /// Whether the group is listed open until the user opens or closes it.
  open: boolean;
}

/// `problems` (an instance's health) grouped by kind, red groups first.
export function groupProblems(problems: readonly Problem[]): ProblemGroup[] {
  const groups = new Map<string, Problem[]>();
  problems.forEach((problem, i) => {
    const kind = problem.key in GROUP_KEY ? JSON.stringify(problem.words ?? {}) : `#${i}`;
    const key = `${problem.level}|${problem.key}|${kind}`;
    const group = groups.get(key);
    if (group) group.push(problem);
    else groups.set(key, [problem]);
  });
  return [...groups].map(([key, list]): ProblemGroup => {
    const [first] = list as [Problem, ...Problem[]];
    const title = GROUP_KEY[first.key];
    return {
      key,
      level: first.level,
      title:
        list.length > 1 && title !== undefined
          ? { key: title, vars: { n: list.length }, words: first.words ?? {} }
          : null,
      problems: list,
      open: list.length <= GROUP_OPEN_MAX,
    };
  });
}

/// Whether `group` is shown open: as the user `chosen` (`null` until they open or close it), else
/// by its size now, so a group that grows past `GROUP_OPEN_MAX` folds.
export function groupIsOpen(chosen: boolean | null, group: ProblemGroup): boolean {
  return chosen ?? group.open;
}

/// How many problems each level has.
export function levelCounts(problems: readonly Problem[]): { red: number; amber: number } {
  const red = problems.filter((p) => p.level === "red").length;
  return { red, amber: problems.length - red };
}
