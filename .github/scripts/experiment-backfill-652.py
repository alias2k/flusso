#!/usr/bin/env python3
"""Issue #652: which sink settings make a backfill faster. A throwaway driver.

    experiment-backfill-652.py run   --scenario reference --out DIR --bench BIN
    experiment-backfill-652.py table DIR

`run` measures one scenario on one runner. Every round runs every
configuration once, the starting configuration rotating per round, so no
configuration's runs sit back to back and a runner that drifts moves all of
them alike. Three parts, each written under DIR as it goes:

- `backfill/`: `flusso-bench --backfill-only` at `--factor` times the `ci`
  scale, every configuration of `CONFIGS`, `--rounds` rounds;
- `full/`: the whole scenario at the `ci` scale for `FULL` (drain throughput
  and visible latency with the configuration), `--full-rounds` rounds;
- `large/`: the default configuration once at twice the factor, for how the
  seed step grows.

A run that fails is recorded (`failure.json`, the harness's output in
`bench.log`) and the rest go on. No new run starts past `--deadline`
(epoch seconds), so the table is always written.
"""

from __future__ import annotations

import argparse
import json
import os
import pathlib
import statistics
import subprocess
import sys
import time

# name -> (environment of the child flusso, options added to [sinks.primary])
#
# A backfill item is `[batch] max_changes` documents and the sink engine
# merges items up to min(max_changes, the sink's batch_size) per write, so
# `bulk<N>` sets both: max_changes alone would be cut into requests of
# batch_size (1000 by default).
ASYNC = 'index_settings={ translog = { durability = "async" } }'


def bulk(size: int) -> tuple[dict[str, str], list[str]]:
    return {"FLUSSO_BATCH_MAX_CHANGES": str(size)}, [f"batch_size={max(size, 1000)}"]


CONFIGS: dict[str, tuple[dict[str, str], list[str]]] = {
    "default": ({}, []),
    "writes8": ({"FLUSSO_WRITES": "8"}, []),
    "writes16": ({"FLUSSO_WRITES": "16"}, []),
    "writes8+builds8": ({"FLUSSO_WRITES": "8", "FLUSSO_BUILDS": "8"}, []),
    "writes16+builds8": ({"FLUSSO_WRITES": "16", "FLUSSO_BUILDS": "8"}, []),
    "bulk512": bulk(512),
    "bulk1024": bulk(1024),
    "bulk2048": bulk(2048),
    "replicas0": ({}, ["number_of_replicas=0"]),
    "translog-async": ({}, [ASYNC]),
    "bulk1024+translog-async": (bulk(1024)[0], bulk(1024)[1] + [ASYNC]),
    "writes8+bulk1024": ({"FLUSSO_WRITES": "8", **bulk(1024)[0]}, bulk(1024)[1]),
    "writes8+builds8+bulk1024+translog-async": (
        {"FLUSSO_WRITES": "8", "FLUSSO_BUILDS": "8", **bulk(1024)[0]},
        bulk(1024)[1] + [ASYNC],
    ),
    "all": (
        {"FLUSSO_WRITES": "16", "FLUSSO_BUILDS": "8", **bulk(1024)[0]},
        bulk(1024)[1] + [ASYNC, "number_of_replicas=0"],
    ),
}
FULL = ["default", "writes8", "bulk1024", "writes8+builds8+bulk1024+translog-async"]
PARTS = ("backfill", "full", "large")
RUN_TIMEOUT = 15 * 60


def log(text: str) -> None:
    print(f"[652 {time.strftime('%H:%M:%S')}] {text}", file=sys.stderr, flush=True)


def one_run(args: argparse.Namespace, part: str, round_: int, name: str, extra: list[str]) -> None:
    env_set, sink_set = CONFIGS[name]
    out = pathlib.Path(args.out) / part / f"r{round_}" / name
    out.mkdir(parents=True, exist_ok=True)
    command = [args.bench, "--scenario", args.scenario, "--scale", "ci", "--out", str(out), *extra]
    for entry in sink_set:
        command += ["--sink-set", entry]
    (out / "config.json").write_text(json.dumps({"env": env_set, "sink_set": sink_set, "command": command}, indent=2))
    log(f"{part} round {round_}: {name}")
    started = time.time()
    try:
        with open(out / "bench.log", "wb") as output:
            done = subprocess.run(
                command, env={**os.environ, **env_set}, stdout=output, stderr=subprocess.STDOUT,
                timeout=RUN_TIMEOUT, check=False,
            )
        problem = None if done.returncode == 0 else f"exit {done.returncode}"
    except subprocess.TimeoutExpired:
        problem = f"killed after {RUN_TIMEOUT} s"
    except OSError as error:
        problem = str(error)
    if problem:
        (out / "driver-failure.txt").write_text(problem + "\n")
    log(f"  {'ok' if not problem else 'FAILED: ' + problem} in {time.time() - started:.0f} s")


def run(args: argparse.Namespace) -> int:
    names = list(CONFIGS)
    past = lambda: args.deadline and time.time() > args.deadline  # noqa: E731
    stopped = False
    for round_ in range(1, args.rounds + 1):
        turn = (round_ - 1) * 3 % len(names)
        for name in names[turn:] + names[:turn]:
            if past():
                stopped = True
                break
            one_run(args, "backfill", round_, name, ["--backfill-only", "--rows-factor", str(args.factor)])
        if stopped:
            break
    for round_ in range(1, args.full_rounds + 1):
        turn = (round_ - 1) % len(FULL)
        for name in FULL[turn:] + FULL[:turn]:
            if past():
                stopped = True
                break
            one_run(args, "full", round_, name, [])
        if stopped:
            break
    if not past():
        one_run(args, "large", 1, "default", ["--backfill-only", "--rows-factor", str(args.factor * 2)])
    if stopped:
        (pathlib.Path(args.out) / "stopped.txt").write_text("the deadline passed; later runs were not started\n")
    return 0


# ── the table ────────────────────────────────────────────────────────────────


def load(run_dir: pathlib.Path) -> dict | None:
    """One run's numbers, or `None` for a failed run."""
    summaries = list(run_dir.glob("*/summary.json"))
    if not summaries:
        return None
    try:
        summary = json.loads(summaries[0].read_text())
    except (OSError, ValueError):
        return None
    points = {p["name"].rsplit("/", 1)[-1]: p["value"] for p in summary.get("smaller", []) + summary.get("bigger", [])}
    phases = summary.get("phases", {})
    backfill = next((a for a in phases.get("attribution", []) if a.get("phase") == "backfill"), {})
    stages = backfill.get("stages", [])

    def stage(name: str) -> dict:
        rows = [r for r in stages if r.get("stage") == name and r.get("work") in ("backfill", "")]
        if not rows:
            return {}
        busy = sum(r["busy_seconds"] for r in rows)
        batches = sum(r["batches"] for r in rows)
        return {
            "busy_per_wall": sum(r["busy_per_wall"] for r in rows),
            "batches": batches,
            "ms_per_batch": busy / batches * 1000 if batches else None,
        }

    flushes = [f for f in backfill.get("flushes", []) if f.get("work") == "backfill"]
    count = sum(f["flushes"] for f in flushes)
    documents = sum(f["flushes"] * f["documents_per_flush"] for f in flushes)
    sized = [f for f in flushes if f.get("bytes_per_flush") is not None]
    size = sum(f["flushes"] * f["bytes_per_flush"] for f in sized)
    sized_count = sum(f["flushes"] for f in sized)
    return {
        "docs_per_s": points.get("backfill_docs_per_s"),
        "backfill_seconds": phases.get("backfill_seconds"),
        "documents": phases.get("backfill_documents"),
        "flushes": count or None,
        "documents_per_flush": documents / count if count else None,
        "kib_per_flush": size / sized_count / 1024 if sized_count else None,
        "write": stage("write"),
        "build": stage("build"),
        "seed": {r.get("index", "?"): r["busy_seconds"] for r in stages if r.get("stage") == "seed"},
        "budget_refused": sum(backfill.get("budget_refused", {}).values()),
        "refreshes": sum(backfill.get("refreshes", {}).values()),
        "drain": points.get("drain_changes_per_s"),
        "p50": points.get("visible_latency_p50_ms"),
        "p99": points.get("visible_latency_p99_ms"),
        "rss": points.get("peak_rss_mib"),
    }


def gather(part: pathlib.Path) -> tuple[list[int], dict[str, dict[int, dict | None]]]:
    rounds = sorted(int(d.name[1:]) for d in part.glob("r*") if d.name[1:].isdigit())
    runs: dict[str, dict[int, dict | None]] = {}
    for round_ in rounds:
        for run_dir in sorted((part / f"r{round_}").iterdir()):
            runs.setdefault(run_dir.name, {})[round_] = load(run_dir)
    ordered = {name: runs[name] for name in CONFIGS if name in runs}
    ordered.update({name: found for name, found in runs.items() if name not in ordered})
    return rounds, ordered


def median(values: list[float | None]) -> float | None:
    kept = [v for v in values if v is not None]
    return statistics.median(kept) if kept else None


def number(value: float | None, digits: int = 0) -> str:
    return "" if value is None else f"{value:,.{digits}f}"


def percent(value: float | None, base: float | None) -> str:
    if value is None or not base:
        return ""
    return f"{(value / base - 1) * 100:+.1f}%"


def over(found: dict[int, dict | None], *path: str) -> float | None:
    """The median over a configuration's rounds of one nested number."""
    values = []
    for run_ in found.values():
        value: object = run_
        for key in path:
            value = value.get(key) if isinstance(value, dict) else None
        values.append(value if isinstance(value, (int, float)) else None)
    return median(values)


def describe(name: str) -> str:
    env_set, sink_set = CONFIGS.get(name, ({}, []))
    parts = [f"{k}={v}" for k, v in env_set.items()] + [f"sink {s}" for s in sink_set]
    return "; ".join(parts) or "flusso's defaults"


def backfill_table(part: pathlib.Path) -> list[str]:
    rounds, runs = gather(part)
    if not runs:
        return ["No backfill run was recorded.", ""]
    base = over(runs.get("default", {}), "docs_per_s")
    seeds = sorted({index for found in runs.values() for r in found.values() if r for index in r["seed"]})
    head = (
        ["config"] + [f"r{r} docs/s" for r in rounds]
        + ["median docs/s", "vs default", "docs/flush", "KiB/flush", "flushes", "write busy/wall", "write ms/batch",
           "build busy/wall", "build ms/batch"]
        + [f"seed {index} s" for index in seeds] + ["budget refusals", "refreshes", "peak RSS MiB", "failed"]
    )
    lines = ["| " + " | ".join(head) + " |", "| --- |" + " ---: |" * (len(head) - 1)]
    for name, found in runs.items():
        middle = over(found, "docs_per_s")
        cells = (
            [f"`{name}`"]
            + [number(found[r]["docs_per_s"]) if found.get(r) else ("FAILED" if r in found else "") for r in rounds]
            + [number(middle), percent(middle, base), number(over(found, "documents_per_flush")),
               number(over(found, "kib_per_flush")), number(over(found, "flushes")),
               number(over(found, "write", "busy_per_wall"), 2), number(over(found, "write", "ms_per_batch")),
               number(over(found, "build", "busy_per_wall"), 2), number(over(found, "build", "ms_per_batch"))]
            + [number(over(found, "seed", index), 2) for index in seeds]
            + [number(over(found, "budget_refused")), number(over(found, "refreshes")), number(over(found, "rss")),
               str(sum(1 for r in found.values() if r is None) or "")]
        )
        lines.append("| " + " | ".join(cells) + " |")
    return lines + [""]


def full_table(part: pathlib.Path) -> list[str]:
    rounds, runs = gather(part)
    if not runs:
        return ["No full run was recorded.", ""]
    base = {key: over(runs.get("default", {}), key) for key in ("drain", "p50", "p99", "docs_per_s")}
    head = ["config", "drain changes/s (rounds)", "median", "vs default", "latency p50 ms (rounds)", "median",
            "vs default", "p99 ms median", "backfill docs/s median", "vs default", "failed"]
    lines = ["| " + " | ".join(head) + " |", "| --- |" + " ---: |" * (len(head) - 1)]
    for name, found in runs.items():
        each = lambda key, digits: " / ".join(  # noqa: E731
            number(found[r][key], digits) if found.get(r) else "FAILED" for r in rounds if r in found
        )
        cells = [
            f"`{name}`", each("drain", 0), number(over(found, "drain")), percent(over(found, "drain"), base["drain"]),
            each("p50", 1), number(over(found, "p50"), 1), percent(over(found, "p50"), base["p50"]),
            number(over(found, "p99"), 1), number(over(found, "docs_per_s")),
            percent(over(found, "docs_per_s"), base["docs_per_s"]),
            str(sum(1 for r in found.values() if r is None) or ""),
        ]
        lines.append("| " + " | ".join(cells) + " |")
    return lines + [""]


def seed_growth(out: pathlib.Path) -> list[str]:
    rows = []
    for label, part in (("ci scale (full runs)", "full"), ("backfill runs", "backfill"), ("twice that", "large")):
        _, runs = gather(out / part)
        found = runs.get("default", {})
        if not any(found.values()):
            continue
        seeds = sorted({index for r in found.values() if r for index in r["seed"]})
        rows.append(
            f"| {label} | {number(over(found, 'documents'))} | {number(over(found, 'backfill_seconds'), 1)} | "
            + ", ".join(f"{index} {number(over(found, 'seed', index), 2)}" for index in seeds) + " |"
        )
    if not rows:
        return []
    return ["| default config at | documents | backfill s | seed s per index |", "| --- | ---: | ---: | --- |", *rows, ""]


def table(out: pathlib.Path) -> str:
    scenario = (out / "scenario.txt").read_text().strip() if (out / "scenario.txt").exists() else out.name
    lines = [f"## Backfill by sink setting: `{scenario}` (#652)", ""]
    if (out / "runner.txt").exists():
        lines += [(out / "runner.txt").read_text().strip(), ""]
    if (out / "stopped.txt").exists():
        lines += ["**Stopped at the deadline: the later runs are missing.**", ""]
    lines += [
        "Single-node OpenSearch on a shared runner: more concurrent writes may only move the queue into "
        "OpenSearch, so these say little about a real cluster. Medians over the rounds; every round ran every "
        "configuration once, on this one runner.",
        "",
        "### Backfill only",
        "",
        *backfill_table(out / "backfill"),
        "`write`/`build` are the backfill rows of the attribution table (busy/wall is the mean number in flight); "
        "seed columns are each index's `seed` stage in seconds.",
        "",
        "### Whole scenario at the `ci` scale (live writes share the write slots)",
        "",
        *full_table(out / "full"),
        "### How the seed step grows (default configuration)",
        "",
        *seed_growth(out),
        "### Configurations",
        "",
        *[f"- `{name}`: {describe(name)}" for name in CONFIGS],
        "",
    ]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    running = commands.add_parser("run")
    running.add_argument("--scenario", required=True, choices=["reference", "complex"])
    running.add_argument("--out", required=True)
    running.add_argument("--bench", required=True, help="the flusso-bench executable")
    running.add_argument("--factor", type=int, required=True)
    running.add_argument("--rounds", type=int, default=4)
    running.add_argument("--full-rounds", type=int, default=3)
    running.add_argument("--deadline", type=float, default=0, help="epoch seconds; no run starts past it")
    tabling = commands.add_parser("table")
    tabling.add_argument("out")
    args = parser.parse_args()
    if args.command == "table":
        print(table(pathlib.Path(args.out)))
        return 0
    pathlib.Path(args.out).mkdir(parents=True, exist_ok=True)
    (pathlib.Path(args.out) / "scenario.txt").write_text(args.scenario + "\n")
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
