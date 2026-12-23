#!/usr/bin/env python3
"""Issue #654: where a backfill's time goes, step by step. A throwaway driver.

    experiment-backfill-654.py run   --scenario reference --factor 8 --out DIR \
        --bench BIN --instrumented FLUSSO --baseline FLUSSO
    experiment-backfill-654.py table DIR
    experiment-backfill-654.py check DIR
    experiment-backfill-654.py perf  DIR

`run` measures one scenario on one runner at flusso's default settings:
`--rounds` rounds, each a backfill by the instrumented binary and one by the
binary built from `origin/main`, their order swapped every round so a runner
that drifts moves both alike. Every run is `flusso-bench --backfill-only
--profile`, which starts fresh containers, and writes its `summary.json`
under `DIR/r<round>/<binary>/`.

`table` turns those into `profile.md`: the timeline, each step's time per
index with its parent and the remainder, the servers' own counters and every
process's CPU time, each round and the median.

A run that fails is recorded (the harness's output in `bench.log`) and the
rest go on. No new run starts past `--deadline` (epoch seconds). `check`
exits 1 when a binary has no run that measured a backfill, so a job with an
empty profile fails after its summary and artifact are written.

`perf` reads `perf report`'s `;`-separated output (`DIR/self.txt`,
`DIR/children.txt`) and prints the top functions by self and by inclusive
time under short names.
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

BINARIES = ("instrumented", "baseline")
RUN_TIMEOUT = 20 * 60


def log(text: str) -> None:
    print(f"[654 {time.strftime('%H:%M:%S')}] {text}", file=sys.stderr, flush=True)


# ── running ──────────────────────────────────────────────────────────────────


def one_run(args: argparse.Namespace, round_: int, name: str) -> None:
    out = pathlib.Path(args.out) / f"r{round_}" / name
    out.mkdir(parents=True, exist_ok=True)
    command = [
        args.bench, "--scenario", args.scenario, "--scale", "ci", "--out", str(out),
        "--backfill-only", "--rows-factor", str(args.factor), "--profile",
        "--flusso-bin", getattr(args, name),
    ]
    log(f"round {round_}: {name}")
    started = time.time()
    try:
        with open(out / "bench.log", "wb") as output:
            done = subprocess.run(command, stdout=output, stderr=subprocess.STDOUT, timeout=RUN_TIMEOUT, check=False)
        problem = None if done.returncode == 0 else f"exit {done.returncode}"
    except subprocess.TimeoutExpired:
        problem = f"killed after {RUN_TIMEOUT} s"
    except OSError as error:
        problem = str(error)
    if problem:
        (out / "driver-failure.txt").write_text(problem + "\n")
    log(f"  {'ok' if not problem else 'FAILED: ' + problem} in {time.time() - started:.0f} s")


def run(args: argparse.Namespace) -> int:
    for round_ in range(1, args.rounds + 1):
        order = BINARIES if round_ % 2 else BINARIES[::-1]
        for name in order:
            if args.deadline and time.time() > args.deadline:
                (pathlib.Path(args.out) / "stopped.txt").write_text("the deadline passed; later runs were not started\n")
                return 0
            one_run(args, round_, name)
    return 0


# ── reading ──────────────────────────────────────────────────────────────────


def load(run_dir: pathlib.Path) -> dict | None:
    """One run's summary, or `None` for a failed run."""
    for path in run_dir.glob("*/summary.json"):
        try:
            return json.loads(path.read_text())
        except (OSError, ValueError):
            return None
    return None


def gather(out: pathlib.Path) -> tuple[list[int], dict[str, dict[int, dict | None]]]:
    rounds = sorted(int(d.name[1:]) for d in out.glob("r*") if d.name[1:].isdigit())
    runs: dict[str, dict[int, dict | None]] = {name: {} for name in BINARIES}
    for round_ in rounds:
        for name in BINARIES:
            if (out / f"r{round_}" / name).is_dir():
                runs[name][round_] = load(out / f"r{round_}" / name)
    return rounds, runs


def point(summary: dict | None, name: str) -> float | None:
    if not summary:
        return None
    for entry in summary.get("bigger", []) + summary.get("smaller", []):
        if entry["name"].rsplit("/", 1)[-1] == name:
            return entry["value"]
    return None


def profile_of(summary: dict | None) -> dict:
    return ((summary or {}).get("phases") or {}).get("profile") or {}


def median(values: list) -> float | None:
    kept = [v for v in values if isinstance(v, (int, float))]
    return statistics.median(kept) if kept else None


def num(value: float | None, digits: int = 2) -> str:
    return "" if value is None else f"{value:,.{digits}f}"


def pct(part: float | None, whole: float | None) -> str:
    if part is None or not whole:
        return ""
    return f"{part / whole * 100:.1f}%"


def table(head: list[str], rows: list[list[str]], left: int = 1) -> list[str]:
    if not rows:
        return ["_Nothing recorded._", ""]
    lines = ["| " + " | ".join(head) + " |", "|" + " --- |" * left + " ---: |" * (len(head) - left)]
    lines += ["| " + " | ".join(row) + " |" for row in rows]
    return lines + [""]


class Steps:
    """The instrumented runs' recorded steps and events, by round."""

    def __init__(self, rounds: list[int], runs: dict[int, dict | None]) -> None:
        self.rounds = [r for r in rounds if profile_of(runs.get(r)).get("flusso")]
        self.steps: dict[int, dict[tuple[str, str], dict]] = {}
        self.events: dict[int, dict[tuple[str, str], dict]] = {}
        self.profiles: dict[int, dict] = {}
        for round_ in self.rounds:
            profile = profile_of(runs[round_])
            self.profiles[round_] = profile
            recorded = profile["flusso"]
            self.steps[round_] = {(s["step"], s["label"]): s for s in recorded.get("steps", [])}
            self.events[round_] = {(e["event"], e["label"]): e for e in recorded.get("events", [])}

    def labels(self, prefix: str = "") -> list[str]:
        found = {label for steps in self.steps.values() for (step, label) in steps if step.startswith(prefix)}
        return sorted(found)

    def indexes(self) -> list[str]:
        return [label for label in self.labels("ingest.build") if label]

    def value(self, round_: int, step: str, label: str, key: str = "seconds") -> float | None:
        found = self.steps.get(round_, {}).get((step, label))
        return found[key] if found else None

    def mid(self, step: str, label: str, key: str = "seconds") -> float | None:
        return median([self.value(r, step, label, key) for r in self.rounds])

    def wall(self, round_: int) -> float | None:
        return self.profiles[round_].get("backfill_seconds")

    def mid_wall(self) -> float | None:
        return median([self.wall(r) for r in self.rounds])

    def row(self, name: str, step: str, label: str, parent: float | None = None, unit: str = "") -> list[str] | None:
        """`name | count | each round's s | median s | ms each | max ms | of parent | units each`."""
        if all(self.value(r, step, label) is None for r in self.rounds):
            return None
        total, count = self.mid(step, label), self.mid(step, label, "count")
        longest = median([self.value(r, step, label, "max_seconds") for r in self.rounds])
        units = self.mid(step, label, "units")
        return (
            [name, num(count, 0)]
            + [num(self.value(r, step, label), 3) for r in self.rounds]
            + [
                num(total, 3),
                num(total / count * 1000, 3) if total is not None and count else "",
                num(longest * 1000 if longest is not None else None, 1),
                pct(total, parent),
                (num(units / count, 0) + (" " + unit if unit else "")) if units and count else "",
            ]
        )

    def head(self, first: str, parent: str) -> list[str]:
        return (
            [first, "count"] + [f"r{r} s" for r in self.rounds]
            + ["median s", "ms each", "max ms", f"of {parent}", "units each"]
        )

    def rows(self, label: str, wanted: list[tuple], parent: float | None) -> list[list[str]]:
        rows = []
        for entry in wanted:
            name, step = entry[0], entry[1]
            unit = entry[2] if len(entry) > 2 else ""
            row = self.row(name, step, label, parent, unit)
            if row:
                rows.append(row)
        return rows

    def reconcile(self, label: str, parent: tuple[str, str], parts: list[tuple]) -> list[str]:
        """`parent = sum of parts + remainder`, per round and the median."""
        head = ["", *(f"r{r} s" for r in self.rounds), "median s", "of parent"]
        whole = [self.value(r, parent[1], label) for r in self.rounds]
        sums = [sum(self.value(r, part[1], label) or 0.0 for part in parts) for r in self.rounds]
        left = [w - s if w is not None else None for w, s in zip(whole, sums)]
        rows = []
        for name, values in ((parent[0], whole), ("sum of its parts", sums), ("unexplained remainder", left)):
            rows.append([name, *(num(v, 3) for v in values), num(median(values), 3), pct(median(values), median(whole))])
        return table(head, rows)


# ── the sections ─────────────────────────────────────────────────────────────


def throughput(rounds: list[int], runs: dict[str, dict[int, dict | None]]) -> list[str]:
    head = (
        ["binary"] + [f"r{r} docs/s" for r in rounds] + ["median docs/s"]
        + [f"r{r} backfill s" for r in rounds] + ["median s", "failed"]
    )
    rows, middles = [], {}
    for name in BINARIES:
        found = runs[name]
        speeds = [point(found.get(r), "backfill_docs_per_s") for r in rounds]
        walls = [((found.get(r) or {}).get("phases") or {}).get("backfill_seconds") for r in rounds]
        middles[name] = median(speeds)
        rows.append(
            [name] + [num(v, 0) if v is not None else ("FAILED" if r in found else "") for v, r in zip(speeds, rounds)]
            + [num(median(speeds), 0)] + [num(v, 1) for v in walls] + [num(median(walls), 1)]
            + [str(sum(1 for r in found.values() if r is None) or "")]
        )
    lines = table(head, rows)
    if middles.get("instrumented") and middles.get("baseline"):
        cost = (1 - middles["instrumented"] / middles["baseline"]) * 100
        lines += [f"**Cost of the instrumentation: {cost:+.1f}%** of the median throughput "
                  "(positive: the instrumented binary is slower). `baseline` is `origin/main`'s flusso, "
                  "driven by the same harness, each round running both.", ""]
    return lines


def mid_round(steps: Steps) -> int | None:
    """The round whose backfill time is the median one."""
    walls = sorted((steps.wall(r) or 0.0, r) for r in steps.rounds)
    return walls[len(walls) // 2][1] if walls else None


def event(steps: Steps, round_: int, name: str, label: str, which: str) -> float | None:
    found = steps.events.get(round_, {}).get((name, label))
    return found[which] if found else None


TIMELINE = [
    ("greatest key read", "keys.last_key_read", "first"),
    ("first key page read", "keys.page_read", "first"),
    ("last key page read", "keys.page_read", "last"),
    ("first build granted", "build.granted", "first"),
    ("last build granted", "build.granted", "last"),
    ("last build done", "build.done", "last"),
    ("first batch published", "backfill.published", "first"),
    ("last batch published", "backfill.published", "last"),
    ("first write sent", "write.sent", "first"),
    ("last write sent", "write.sent", "last"),
    ("last write landed", "write.landed", "last"),
    ("`SnapshotComplete` published", "snapshot_complete.published", "last"),
    ("`SnapshotComplete` received by the sink", "snapshot_complete.received", "last"),
    ("last walk checkpoint written", "walk_record.returned", "last"),
    ("seed started", "seed.started", "last"),
    ("seed returned", "seed.returned", "last"),
    ("index seeded", "index.seeded", "last"),
]


def offsets(steps: Steps, round_: int) -> tuple[float | None, float | None]:
    """Process start and "seeded seen by the harness", in seconds after spawn."""
    profile = steps.profiles[round_]
    try:
        spawn = int(profile["spawn_unix_nanos"])
        epoch = int(profile["flusso"]["epoch_unix_nanos"])
        seeded = int(profile["seeded_unix_nanos"])
    except (KeyError, ValueError, TypeError):
        return None, None
    return (epoch - spawn) / 1e9, (seeded - spawn) / 1e9


def timeline(steps: Steps) -> list[str]:
    round_ = mid_round(steps)
    if round_ is None:
        return ["_No instrumented run was recorded._", ""]
    indexes = steps.indexes()
    started, seeded = offsets(steps, round_)
    shift = started or 0.0
    lines = [f"Round {round_} (the median backfill time). Seconds after the harness spawned flusso; the harness "
             f"saw every index seeded at **{num(seeded, 2)} s**, the wall time every share below is of.", ""]

    def at(name: str, label: str, which: str) -> float | None:
        value = event(steps, round_, name, label, which)
        return None if value is None else value + shift

    rows = [["process started (the recorder's epoch)", num(started, 3)]]
    for step in ("source", "stage", "prepare", "open_live", "live"):
        end = at("startup.step_end", step, "last")
        took = steps.value(round_, "startup.step", step)
        if end is not None:
            rows.append([f"start-up step `{step}` ended (took {num(took, 3)} s)", num(end, 3)])
    lines += ["#### Start-up", ""] + table(["moment", "at s"], rows)

    rows = []
    for name, key, which in TIMELINE:
        cells = [num(at(key, index, which), 2) for index in indexes]
        if any(cells):
            rows.append([name, *cells])
    lines += ["#### Per index", ""] + table(["moment (at s)", *indexes], rows)

    def first(key: str, which: str = "first") -> float | None:
        found = [at(key, index, which) for index in indexes]
        found = [v for v in found if v is not None]
        return (min(found) if which == "first" else max(found)) if found else None

    marks = [
        ("spawned", 0.0),
        ("process started", started),
        ("source connected and validated", at("startup.step_end", "source", "last")),
        ("sink staged", at("startup.step_end", "stage", "last")),
        ("source prepared (slot, publication)", at("startup.step_end", "prepare", "last")),
        ("first key page read", first("keys.page_read")),
        ("first build granted", first("build.granted")),
        ("first write sent", first("write.sent")),
        ("last key page read", first("keys.page_read", "last")),
        ("last build done", first("build.done", "last")),
        ("last write landed", first("write.landed", "last")),
        ("last seed started", first("seed.started", "last")),
        ("last seed returned", first("seed.returned", "last")),
        ("seeded, as the harness saw it", seeded),
    ]
    marks = sorted(((name, value) for name, value in marks if value is not None), key=lambda mark: mark[1])
    rows = []
    for (before, since), (after, until) in zip(marks, marks[1:]):
        rows.append([f"{before} → {after}", num(since, 2), num(until, 2), num(until - since, 2), pct(until - since, seeded)])
    lines += ["#### Segments that add up to the wall time", "",
              "Each moment is the first (or last) over every index, in the order they happened.", ""]
    lines += table(["segment", "from s", "to s", "length s", "of wall"], rows)

    head = ["index"] + [f"r{r}: last write landed → seed started → seed returned (s after spawn)" for r in steps.rounds]
    rows = []
    for index in indexes:
        cells = []
        for each in steps.rounds:
            move = offsets(steps, each)[0] or 0.0
            parts = [event(steps, each, key, index, "last") for key in ("write.landed", "seed.started", "seed.returned")]
            cells.append(" → ".join(num(v + move, 2) if v is not None else "?" for v in parts))
        rows.append([index, *cells])
    lines += ["#### The tail, every round", ""] + table(head, rows, left=len(head))
    walls = [num(offsets(steps, r)[1], 2) for r in steps.rounds]
    lines += ["Seeded as the harness saw it: " + ", ".join(f"r{r} {w} s" for r, w in zip(steps.rounds, walls)) + ".", ""]
    return lines


BUILD_PARTS = [
    ("catalog answers (cached)", "ingest.build.catalog"),
    ("statement text and parameters", "ingest.build.query_text"),
    ("wait for a pooled connection", "ingest.build.connection_wait"),
    ("document query: sent → last row received", "ingest.build.document_query", "rows"),
    ("rows decoded into documents (`read_document`), paired with ids", "ingest.build.decode", "rows"),
    ("scripts and input-only fields", "ingest.build.scripts", "documents"),
]
INGEST_AROUND = [
    ("key read: wait for the one key-read permit", "ingest.keys.permit_wait"),
    ("key read: greatest key", "ingest.keys.last_key"),
    ("key read: one page", "ingest.keys.page", "keys"),
    ("walk marks for a batch", "ingest.walk_marks"),
    ("ready batch waits: reorder queue full (2 × builds slots)", "ingest.wait.reorder_queue_full"),
    ("ready batch waits: memory budget", "ingest.wait.budget"),
    ("ready batch waits: gate permit", "ingest.wait.permit"),
    ("ready batch waits: a document in a running build", "ingest.wait.document_in_a_running_build"),
    ("build (`build_many`, as the engine times it)", "ingest.build", "documents"),
    ("budget heap walk (`document_bytes`)", "ingest.build.heap_walk", "bytes"),
    ("built → the builder's loop takes it", "ingest.landing_wait"),
    ("landed → published (reorder queue)", "ingest.reorder_wait"),
    ("documents → envelopes", "ingest.publish.envelopes"),
    ("lane items cut", "ingest.publish.cut_items"),
    ("lane sends (a full lane blocks here)", "ingest.publish.send"),
]
WRITE_PARTS = [
    ("documents rendered to JSON (`render_document`)", "sink.write.render_documents", "documents"),
    ("action lines built, chunks planned", "sink.write.action_lines", "bytes"),
    ("body joined", "sink.write.join_body", "bytes"),
    ("`_bulk` request, whole", "sink.write.request", "documents"),
    ("visibility settled", "sink.write.settle_visibility"),
]
REQUEST_PARTS = [
    ("body copied into the request", "sink.write.http.copy_body"),
    ("sent → response headers", "sink.write.http.until_headers"),
    ("response body read", "sink.write.http.read_body", "bytes"),
    ("response parsed (`serde_json`)", "sink.write.http.parse_response"),
    ("items read for rejections", "sink.write.http.read_items"),
    ("retry backoff", "sink.write.retry_backoff", "documents"),
]
SINK_AROUND = [
    ("write (`write_parts`, as the engine times it)", "sink.write", "documents"),
    ("of it, inside the adapter", "sink.write.adapter_total", "documents"),
    ("`took` OpenSearch reported", "sink.write.opensearch_took"),
    ("busy items resent (count)", "sink.write.busy_resends", "documents"),
    ("write returned → the run takes it", "sink.write.landing_wait"),
    ("after the return: fences, checkpoints, acknowledgement", "sink.write.after_return"),
    ("walk checkpoint written (beside the writes)", "sink.record_walked"),
]
SEED_PARTS = [
    ("generation uuid checked", "sink.seed.uuid_check"),
    ("refresh ‖ settings ‖ lookups, together", "sink.seed.refresh_settings_lookups_together"),
    ("aliases moved, old generations dropped", "sink.seed.alias_move"),
    ("seeded marker written", "sink.seed.marker"),
    ("rebuild record forgotten", "sink.seed.forget_rebuild_record"),
]
SEED_TOGETHER = [
    ("refresh", "sink.seed.refresh"),
    ("`refresh_interval` restored", "sink.seed.restore_refresh_interval"),
    ("alias and generation lookups", "sink.seed.alias_lookups"),
]


def ingest(steps: Steps) -> list[str]:
    lines = []
    for index in steps.indexes():
        parent = steps.mid("ingest.build", index)
        lines += [f"#### `{index}`", "", "Around a build:", ""]
        lines += table(steps.head("step", "build"), steps.rows(index, INGEST_AROUND, parent))
        lines += ["Inside a build:", ""]
        lines += table(steps.head("step", "build"), steps.rows(index, BUILD_PARTS, parent))
        lines += steps.reconcile(index, ("build", "ingest.build"), BUILD_PARTS)
    lines += ["Counts are batches unless the step says otherwise. Up to `builds` (4) builds run at once over "
              "every index, so the build seconds of all indexes can add up to 4 × the wall time. "
              "`pg.prepare_statement` (every pool, every statement): "
              f"{num(steps.mid('pg.prepare_statement', ''), 3)} s over "
              f"{num(steps.mid('pg.prepare_statement', '', 'count'), 0)} prepares.", ""]
    return lines


def lane(steps: Steps) -> list[str]:
    head = ["index", "items", "publish → write starts, mean ms", "max ms", "of it in the sink's window, mean ms",
            "of it on the lane, mean ms", "total s"]
    rows = []
    for index in steps.indexes():
        whole, count = steps.mid("lane.publish_to_write", index), steps.mid("lane.publish_to_write", index, "count")
        window = steps.mid("lane.in_window", index)
        longest = steps.mid("lane.publish_to_write", index, "max_seconds")
        if whole is None or not count:
            continue
        rows.append([
            index, num(count, 0), num(whole / count * 1000, 1), num((longest or 0) * 1000, 1),
            num((window or 0) / count * 1000, 1), num((whole - (window or 0)) / count * 1000, 1), num(whole, 2),
        ])
    return table(head, rows) + [
        "An item is one build's documents of one index. The window is the sink engine's own queue "
        "(taken off the lane, no write slot or not picked yet); the rest is time on the lane before the "
        "sink engine took it.", ""]


def sink(steps: Steps) -> list[str]:
    lines = []
    for index in steps.indexes():
        parent = steps.mid("sink.write", index)
        lines += [f"#### `{index}`", "", "Around a write:", ""]
        lines += table(steps.head("step", "write"), steps.rows(index, SINK_AROUND, parent))
        lines += ["Inside a write:", ""]
        lines += table(steps.head("step", "write"), steps.rows(index, WRITE_PARTS, parent))
        lines += steps.reconcile(index, ("write", "sink.write"), WRITE_PARTS)
        request = steps.mid("sink.write.request", index)
        lines += ["Inside the `_bulk` request:", ""]
        lines += table(steps.head("step", "request"), steps.rows(index, REQUEST_PARTS, request))
        lines += steps.reconcile(index, ("`_bulk` request", "sink.write.request"), REQUEST_PARTS)
        headers, took = steps.mid("sink.write.http.until_headers", index), steps.mid("sink.write.opensearch_took", index)
        count = steps.mid("sink.write.http.until_headers", index, "count")
        if headers is not None and took is not None and count:
            lines += [f"Sent → headers is {num(headers / count * 1000, 1)} ms a request, of which OpenSearch reports "
                      f"{num(took / count * 1000, 1)} ms as `took`: {num((headers - took) / count * 1000, 1)} ms "
                      "a request is the upload, HTTP handling and queueing outside `took`.", ""]
    pick, picks = steps.mid("sink.pick", ""), steps.mid("sink.pick", "", "count")
    ack, acks = steps.mid("sink.acknowledge", ""), steps.mid("sink.acknowledge", "", "count")
    lines += [f"Every lane together: choosing and merging the next write (`merge_holds` + `pick`) "
              f"{num(pick, 3)} s over {num(picks, 0)} passes; acknowledging {num(ack, 3)} s over {num(acks, 0)} "
              "items (inside \"after the return\"). Up to `writes` (4) writes run at once.", ""]
    return lines


def seed(steps: Steps) -> list[str]:
    lines = []
    for index in steps.indexes():
        parent = steps.mid("sink.seed", index)
        rows = steps.rows(index, [("seed (`mark_seeded`, as the engine times it)", "sink.seed"),
                                  ("of it, inside the adapter", "sink.seed.adapter_total")], parent)
        rows += steps.rows(index, SEED_PARTS, parent)
        rows += steps.rows(index, [(f"… {name}", step) for name, step in SEED_TOGETHER], parent)
        lines += [f"#### `{index}`", ""] + table(steps.head("step", "seed"), rows)
        lines += steps.reconcile(index, ("seed", "sink.seed"), SEED_PARTS)
    lines += ["Refresh, the settings restore and the lookups run at once, so the step costs the slowest of the "
              "three (the \"together\" row); their own rows overlap and are not summed. The remainder is the "
              "engine's slot gate and record reads before the adapter is called.", ""]
    return lines


def statements(steps: Steps) -> list[str]:
    round_ = mid_round(steps)
    found = steps.profiles.get(round_, {}).get("pg_statements") if round_ else None
    if not isinstance(found, list):
        return [f"`pg_stat_statements` was not read: `{json.dumps(found)[:300]}`", ""]
    whole = sum((s.get("exec_ms") or 0) + (s.get("plan_ms") or 0) for s in found)
    head = ["statement (normalized, shortened)", "calls", "plans", "exec s", "plan s", "mean exec ms", "max exec ms",
            "rows", "blocks hit", "blocks read", "of listed"]
    rows = []
    for entry in found[:16]:
        text = entry.get("query", "").replace("|", "\\|").replace("`", "'")
        text = text if len(text) <= 150 else text[:150] + f"… ({entry.get('query_chars')} chars)"
        both = (entry.get("exec_ms") or 0) + (entry.get("plan_ms") or 0)
        rows.append([
            f"`{text}`", num(entry.get("calls"), 0), num(entry.get("plans"), 0), num((entry.get("exec_ms") or 0) / 1000, 2),
            num((entry.get("plan_ms") or 0) / 1000, 2), num(entry.get("mean_exec_ms"), 2), num(entry.get("max_exec_ms"), 1),
            num(entry.get("rows"), 0), num(entry.get("shared_blks_hit"), 0), num(entry.get("shared_blks_read"), 0),
            pct(both, whole),
        ])
    lines = [f"Round {round_}, reset right before flusso started, read once every index was seeded: the top "
             f"statements by execution + planning time ({num(whole / 1000, 2)} s over the {len(found)} listed, "
             "statements run at once included).", ""]
    return lines + table(head, rows)


def dig(value: object, *path: str) -> float:
    for key in path:
        value = value.get(key) if isinstance(value, dict) else None
    return float(value) if isinstance(value, (int, float)) else 0.0


def opensearch(steps: Steps) -> list[str]:
    round_ = mid_round(steps)
    found = steps.profiles.get(round_, {}).get("opensearch") if round_ else None
    if not found:
        return ["_OpenSearch's statistics were not read._", ""]
    before, after = found.get("before", {}), found.get("after", {})
    names = sorted(name for name in (after.get("stats", {}).get("indices") or {}) if not name.startswith("."))
    head = ["index", "documents indexed", "index time s", "index throttle s", "refreshes", "refresh s",
            "external refreshes", "merges", "merge s", "merge throttle s", "flushes", "flush s", "translog ops",
            "translog MiB", "segments at the end", "store MiB"]
    rows = []
    for name in ["_all", *names]:
        path = ("stats", "_all", "primaries") if name == "_all" else ("stats", "indices", name, "primaries")

        def delta(*keys: str) -> float:
            return dig(after, *path, *keys) - dig(before, *path, *keys)

        rows.append([
            "every index" if name == "_all" else f"`{name}`",
            num(delta("indexing", "index_total"), 0), num(delta("indexing", "index_time_in_millis") / 1000, 2),
            num(delta("indexing", "throttle_time_in_millis") / 1000, 2),
            num(delta("refresh", "total"), 0), num(delta("refresh", "total_time_in_millis") / 1000, 2),
            num(delta("refresh", "external_total"), 0),
            num(delta("merges", "total"), 0), num(delta("merges", "total_time_in_millis") / 1000, 2),
            num(delta("merges", "total_throttled_time_in_millis") / 1000, 2),
            num(delta("flush", "total"), 0), num(delta("flush", "total_time_in_millis") / 1000, 2),
            num(dig(after, *path, "translog", "operations"), 0),
            num(dig(after, *path, "translog", "size_in_bytes") / 1048576, 1),
            num(dig(after, *path, "segments", "count"), 0), num(dig(after, *path, "store", "size_in_bytes") / 1048576, 1),
        ])
    lines = [f"Round {round_}: `_stats` after the backfill less before it (primaries). Index time is summed over "
             "OpenSearch's indexing threads.", ""] + table(head, rows)

    def node(side: dict) -> dict:
        nodes = (side.get("nodes") or {}).get("nodes") or {}
        return next(iter(nodes.values()), {})

    first, last = node(before), node(after)
    rows = []
    for pool in ("write", "refresh", "flush", "force_merge", "management", "generic"):
        def moved(key: str) -> float:
            return dig(last, "thread_pool", pool, key) - dig(first, "thread_pool", pool, key)
        rows.append([pool, num(dig(last, "thread_pool", pool, "threads"), 0), num(moved("completed"), 0),
                     num(moved("rejected"), 0), num(dig(last, "thread_pool", pool, "largest"), 0),
                     num(dig(last, "thread_pool", pool, "queue"), 0)])
    lines += table(["thread pool", "threads", "completed", "rejected", "largest", "queue at the end"], rows)
    rows = []
    for collector in sorted((last.get("jvm", {}).get("gc", {}).get("collectors") or {})):
        def moved(key: str) -> float:
            path = ("jvm", "gc", "collectors", collector, key)
            return dig(last, *path) - dig(first, *path)
        rows.append([collector, num(moved("collection_count"), 0), num(moved("collection_time_in_millis") / 1000, 2)])
    lines += table(["JVM collector", "collections", "collection s"], rows)
    lines += [f"Heap at the end: {num(dig(last, 'jvm', 'mem', 'heap_used_in_bytes') / 1048576, 0)} MiB of "
              f"{num(dig(last, 'jvm', 'mem', 'heap_max_in_bytes') / 1048576, 0)} MiB.", ""]
    return lines


def cpu(steps: Steps) -> list[str]:
    if not steps.rounds:
        return ["_No instrumented run was recorded._", ""]
    runner = steps.profiles[steps.rounds[0]].get("cpu", {}).get("runner", {})
    cores = runner.get("cores") or 0
    lines = [f"Runner: {cores} cores, {runner.get('model')}, {num(runner.get('memory_gib'), 1)} GiB.", ""]
    head = ["who"] + [f"r{r} CPU s" for r in steps.rounds] + ["median CPU s", "median cores busy", "of the runner"]

    def figures(round_: int) -> dict[str, float | None]:
        found = steps.profiles[round_].get("cpu", {})
        before, after = found.get("before", {}), found.get("after", {})
        out: dict[str, float | None] = {
            "flusso, user": dig(found, "flusso", "user_seconds"),
            "flusso, system": dig(found, "flusso", "system_seconds"),
        }
        for name in ("postgres", "opensearch"):
            for part in ("user_seconds", "system_seconds"):
                have = isinstance(after.get(name), dict) and after[name].get(part) is not None
                out[f"{name} container, {part.split('_')[0]}"] = (
                    dig(after, name, part) - dig(before, name, part) if have else None
                )
        for part in ("user", "system", "iowait", "steal", "idle"):
            out[f"whole machine, {part}"] = dig(after, "machine", part) - dig(before, "machine", part)
        return out

    by_round = {r: figures(r) for r in steps.rounds}
    spans = {r: (offsets(steps, r)[1] or steps.wall(r) or 0.0) for r in steps.rounds}
    rows = []
    for name in by_round[steps.rounds[0]]:
        values = [by_round[r].get(name) for r in steps.rounds]
        busy = median([v / spans[r] if v is not None and spans[r] else None for v, r in zip(values, steps.rounds)])
        rows.append([name, *(num(v, 2) for v in values), num(median(values), 2), num(busy, 2),
                     pct(busy, cores) if cores else ""])
    rows.append(["wall time, spawn → seeded", *(num(spans[r], 2) for r in steps.rounds),
                 num(median(list(spans.values())), 2), "", ""])
    lines += table(head, rows)
    lines += ["flusso's seconds are since its start, the containers' and the machine's over spawn → seeded (the "
              "machine also runs the harness, which polls `/status` every 25 ms, and dockerd). \"Cores busy\" is "
              "CPU seconds over wall seconds.", ""]
    return lines


def samples(path: pathlib.Path) -> list[dict[str, float | None]]:
    """A run's once-a-second samples (`rig/sample.py`), a number or `None` per column."""
    if not path.exists():
        return []
    lines = path.read_text().splitlines()
    if not lines:
        return []
    head = lines[0].split("\t")
    rows = []
    for line in lines[1:]:
        cells = line.split("\t")
        rows.append({name: (float(cell) if cell else None) for name, cell in zip(head, cells)})
    return rows


def machine(out: pathlib.Path, rounds: list[int]) -> list[str]:
    """Per round: each container's CPU and memory, its CPUs' frequency, the temperature and swapping."""
    lines: list[str] = []
    rows: list[list[str]] = []
    notes: list[str] = []
    for round_ in rounds:
        found = samples(out / f"r{round_}" / "samples.tsv")
        if len(found) < 2:
            continue

        def column(name: str) -> list[float]:
            return [row[name] for row in found if row.get(name) is not None]

        def moved(name: str) -> float | None:
            values = column(name)
            return values[-1] - values[0] if len(values) > 1 else None

        for who in ("flusso", "postgres", "opensearch"):
            pairs = [(row["unix_seconds"], row[f"{who}:cpu_usec"]) for row in found
                     if row.get(f"{who}:cpu_usec") is not None and row.get("unix_seconds") is not None]
            rates = [(b[1] - a[1]) / 1e6 / (b[0] - a[0]) for a, b in zip(pairs, pairs[1:]) if b[0] > a[0] and b[1] >= a[1]]
            span = pairs[-1][0] - pairs[0][0] if len(pairs) > 1 else 0
            mean = (pairs[-1][1] - pairs[0][1]) / 1e6 / span if span else None
            memory = column(f"{who}:memory_bytes")
            mhz, least = column(f"{who}:mhz_mean"), column(f"{who}:mhz_min")
            throttled = moved(f"{who}:throttled_usec")
            rows.append([
                f"r{round_} {who}", num(mean), num(max(rates) if rates else None),
                num(max(memory) / 2**20 if memory else None, 0),
                num(statistics.fmean(mhz) if mhz else None, 0), num(min(least) if least else None, 0),
                num(throttled / 1e6 if throttled is not None else None),
            ])
        heat = column("temperature_c")
        swapped_in, swapped_out = moved("pswpin"), moved("pswpout")
        notes.append(
            f"r{round_}: {len(found)} samples; temperature mean {num(statistics.fmean(heat) if heat else None, 1)} °C, "
            f"max {num(max(heat) if heat else None, 1)} °C; pages swapped in {num(swapped_in, 0)}, out {num(swapped_out, 0)}."
        )
    if not rows:
        return ["_No samples were recorded._", ""]
    lines += table(
        ["round, container", "cores busy, mean", "cores busy, max 1 s", "memory max MiB",
         "its CPUs' MHz, mean", "its CPUs' MHz, least seen", "cgroup-throttled s"], rows)
    lines += [f"- {note}" for note in notes]
    lines += ["", "Sampled once a second from each container's cgroup and `/sys` over the whole run, set-up and stop "
              "included (`r<n>/samples.tsv`). flusso's row covers only the seconds its container existed. Memory is "
              "the cgroup's `memory.current`, page cache included. The least frequency is of any one of its CPUs at any "
              "second, and an idle CPU reads low. A mean frequency well under the others', a rising "
              "temperature with a falling frequency, or any swapping means the round was disturbed.", ""]
    return lines


def attribution(out: pathlib.Path, round_: int | None) -> list[str]:
    if round_ is None:
        return []
    for path in (out / f"r{round_}" / "instrumented").glob("*/attribution.md"):
        return [f"Round {round_}, the harness's own table from `flusso.stage.duration`:", "", path.read_text().strip(), ""]
    return []


def render(out: pathlib.Path) -> str:
    scenario = (out / "scenario.txt").read_text().strip() if (out / "scenario.txt").exists() else out.name
    rounds, runs = gather(out)
    steps = Steps(rounds, runs["instrumented"])
    documents = median([((s or {}).get("phases") or {}).get("backfill_documents") for s in runs["instrumented"].values()])
    lines = [f"## Backfill profile: `{scenario}` (#654)", ""]
    rig = (out / "machine.md").exists()
    lines += [f"{num(documents, 0)} documents, flusso's default settings, "
              + ("the rig's containers, seeded once and reset between rounds, " if rig else "fresh containers every run, ") +
              f"{len(rounds)} round(s). Times are seconds unless a header says ms. A step's count is the number of "
              "times it ran (once per batch, request or operation); `r<n>` columns are the rounds.", ""]
    if (out / "stopped.txt").exists():
        lines += ["**Stopped at the deadline: the later runs are missing.**", ""]
    lines += ["### Throughput, and what the instrumentation costs", "", *throughput(rounds, runs)]
    lines += ["### A. Timeline", "", *timeline(steps)]
    lines += ["### B. Ingest", "", *ingest(steps)]
    lines += ["### C. Lane", "", *lane(steps)]
    lines += ["### D. Sink", "", *sink(steps)]
    lines += ["### E. Seed", "", *seed(steps)]
    lines += ["### F. Servers", "", "#### Postgres", "", *statements(steps), "#### OpenSearch", "", *opensearch(steps)]
    lines += ["### G. CPU", "", *cpu(steps)]
    lines += ["### The coarse stages, for reference", "", *attribution(out, mid_round(steps))]
    if rig:
        lines += ["### I. The machine during each run", "", *machine(out, rounds), (out / "machine.md").read_text().strip(), ""]
    perf = out / "perf.md"
    if perf.exists():
        lines += ["### H. CPU profile of flusso", "", perf.read_text().strip(), ""]
    return "\n".join(lines)


# ── checking ─────────────────────────────────────────────────────────────────


def check(out: pathlib.Path) -> int:
    rounds, runs = gather(out)
    failed = False
    for name in BINARIES:
        measured = [r for r in rounds if point(runs[name].get(r), "backfill_docs_per_s")]
        print(f"{name}: {len(measured)} of {len(runs[name])} runs measured a backfill")
        if not measured:
            failed = True
            print(f"::error::no run of the {name} binary measured a backfill; see bench.log in the artifact")
            for round_ in rounds:
                log_file = out / f"r{round_}" / name / "bench.log"
                if log_file.exists():
                    tail = log_file.read_text(errors="replace").strip().splitlines()[-5:]
                    print(f"r{round_} {name}:\n  " + "\n  ".join(tail))
    return 1 if failed else 0


# ── perf ─────────────────────────────────────────────────────────────────────

# Frames every sample sits under: the thread's start and the runtime's task
# plumbing. Left out of the inclusive table, where they would fill it.
SCAFFOLDING = (
    "tokio::runtime", "tokio::task", "tokio::loom", "std::thread", "std::sys", "std::panic", "std::rt",
    "core::ops::function", "alloc::boxed::Box<dyn", "__libc_start", "start_thread", "clone3", "clone",
    "_start", "main", "std::panicking", "core::panic", "__rust", "[unknown]",
)


def strip_groups(text: str) -> str:
    """`text` without its `<...>` groups."""
    out, depth = [], 0
    for char in text:
        if char == "<":
            depth += 1
        elif char == ">" and depth:
            depth -= 1
        elif not depth:
            out.append(char)
    return "".join(out)


def last_segments(path: str, keep: int = 2) -> str:
    words = []
    for word in path.split(" "):
        lead = word[: len(word) - len(word.lstrip("&*("))]
        parts = [part for part in word[len(lead):].split("::") if part]
        words.append(lead + "::".join(parts[-keep:]))
    return " ".join(words)


def short(symbol: str) -> str:
    """`<a::b::C<T> as d::E>::f::<U>` as `b::C::f [E]`."""
    name = symbol.replace("->", "\u2192")
    inlined = name.endswith(" (inlined)")
    name = name.removesuffix(" (inlined)")
    trait = ""
    if name.startswith("<"):
        depth = 0
        for index, char in enumerate(name):
            depth += char == "<"
            depth -= char == ">"
            if depth == 0:
                inner, rest = name[1:index], name[index + 1:]
                level, cut = 0, None
                for at, char in enumerate(inner):
                    level += char == "<"
                    level -= char == ">"
                    if level == 0 and inner.startswith(" as ", at):
                        cut = at
                if cut is not None:
                    trait = last_segments(strip_groups(inner[cut + 4:]), 1)
                    inner = inner[:cut]
                kept = last_segments(strip_groups(inner))
                name = (kept or "_") + strip_groups(rest)
                break
    else:
        name = last_segments(strip_groups(name), 3)
    if name.startswith("<"):
        # Cut short by perf, so its groups never close.
        name = last_segments(name.split(" as ")[0].lstrip("<&").removeprefix("mut ").split("<")[0]) + "\u2026"
    name = name.replace("::::", "::").strip().removesuffix("::")
    if trait:
        name += f" [{trait}]"
    return name + (" (inlined)" if inlined else "")


def perf_rows(path: pathlib.Path, columns: int) -> list[tuple[list[float], str]]:
    rows = []
    if not path.exists():
        return rows
    for line in path.read_text(errors="replace").splitlines():
        if line.startswith("#") or not line.strip():
            continue
        fields = line.split(";", columns)
        if len(fields) <= columns:
            continue
        try:
            shares = [float(field.strip().rstrip("%")) for field in fields[:columns]]
        except ValueError:
            continue
        symbol = fields[columns].strip()
        for mark in ("[.] ", "[k] ", "[g] ", "[u] ", "[H] "):
            if symbol.startswith(mark):
                symbol = ("kernel: " if mark == "[k] " else "") + symbol[len(mark):]
                break
        rows.append((shares, symbol))
    return rows


def is_scaffolding(symbol: str) -> bool:
    bare = symbol.removesuffix(" (inlined)").lstrip("<&").removeprefix("mut ")
    # An inlined frame perf names without its path says nothing on its own.
    return "::" not in bare.split("<")[0] or any(bare.startswith(lead) for lead in SCAFFOLDING)


def perf(out: pathlib.Path) -> str:
    own = perf_rows(out / "self.txt", 1)
    inclusive = perf_rows(out / "children.txt", 2)
    lines: list[str] = []
    if not own and not inclusive:
        return "`perf report` printed no rows that could be read; the raw output is in the artifact.\n"
    lines += ["### Top functions by self time", ""]
    lines += table(["function", "self %"], [[f"`{short(symbol)}`", num(s[0])] for s, symbol in own[:45]])
    lines += [""]
    kept = [(s, symbol) for s, symbol in inclusive if not is_scaffolding(symbol)]
    lines += [
        "### Top functions by inclusive time", "",
        f"Time in the function and everything it calls. {len(inclusive) - len(kept)} of {len(inclusive)} rows are left out: "
        "the thread's start and the runtime's task plumbing, which every sample sits under, and frames named without a path. "
        "A future's `poll` counts everything polled inside it, so nested rows overlap.", "",
    ]
    lines += table(
        ["function", "inclusive %", "self %"],
        [[f"`{short(symbol)}`", num(s[0]), num(s[1])] for s, symbol in kept[:60]],
    )
    lines += ["", "Short names: generic arguments dropped, paths cut to their last segments, a trait in brackets. `self.txt` and `children.txt` in the artifact hold the full names.", ""]
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    running = commands.add_parser("run")
    running.add_argument("--scenario", required=True, choices=["reference", "complex"])
    running.add_argument("--out", required=True)
    running.add_argument("--bench", required=True, help="the flusso-bench executable")
    running.add_argument("--instrumented", required=True, help="this branch's flusso")
    running.add_argument("--baseline", required=True, help="origin/main's flusso")
    running.add_argument("--factor", type=int, required=True)
    running.add_argument("--rounds", type=int, default=3)
    running.add_argument("--deadline", type=float, default=0, help="epoch seconds; no run starts past it")
    tabling = commands.add_parser("table")
    tabling.add_argument("out")
    commands.add_parser("check").add_argument("out")
    commands.add_parser("perf").add_argument("out")
    args = parser.parse_args()
    if args.command == "table":
        print(render(pathlib.Path(args.out)))
        return 0
    if args.command == "check":
        return check(pathlib.Path(args.out))
    if args.command == "perf":
        print(perf(pathlib.Path(args.out)))
        return 0
    pathlib.Path(args.out).mkdir(parents=True, exist_ok=True)
    (pathlib.Path(args.out) / "scenario.txt").write_text(args.scenario + "\n")
    args.instrumented = os.path.abspath(args.instrumented)
    args.baseline = os.path.abspath(args.baseline)
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
