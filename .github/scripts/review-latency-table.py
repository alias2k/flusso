#!/usr/bin/env python3
"""The review-latency job's tables, in Markdown, from what review-latency.sh left in <out>.

    review-latency-table.py <out>

Reads:

- `<out>/scenario/rtt<R>/<side>-<round>/reference-ci/summary.json` (flusso-bench's report; a run
  without one failed, and its row gives the phase and reason from `failure.json` beside it, or says
  the run was cut at the stop when review-latency.sh left a `cut` file in the run's directory),
- `<out>/components/rtt<R>.md` (review-ab.sh's tables at that round trip),
- `<out>/notes.md` (what was skipped), when present.

Prints the scenario runs one per row, then the mean over rounds of each headline metric per round
trip (base, head, change, each round's value), then the component tables per round trip.
"""
import json
import pathlib
import statistics
import sys

METRICS = (
    ("visible_latency_p50_ms", "visible p50 ms", 1),
    ("visible_latency_p99_ms", "visible p99 ms", 1),
    ("drain_changes_per_s", "drain changes/s", 0),
    ("backfill_docs_per_s", "backfill docs/s", 0),
    ("cpu_seconds", "cpu s", 1),
    ("peak_rss_mib", "peak RSS MiB", 0),
)


def rtt_of(path: pathlib.Path) -> int:
    return int(path.name.removeprefix("rtt").removesuffix(".md"))


def runs(out: pathlib.Path) -> list[dict]:
    found = []
    root = out / "scenario"
    if not root.is_dir():
        return found
    for rtt_dir in sorted((d for d in root.iterdir() if d.is_dir()), key=rtt_of):
        for run in sorted(d for d in rtt_dir.iterdir() if d.is_dir()):
            side, _, round_ = run.name.rpartition("-")
            record = {"rtt": rtt_of(rtt_dir), "side": side, "round": int(round_)}
            summary = run / "reference-ci" / "summary.json"
            failure = run / "reference-ci" / "failure.json"
            if (run / "cut").exists():
                record["failed"] = "cut at the stop"
            elif failure.is_file():
                reason = json.loads(failure.read_text())
                record["failed"] = f"failed in {reason.get('phase', '?')}: {reason.get('reason', '?')}"
            elif not summary.is_file():
                record["failed"] = "failed, no report (see stderr.log)"
            else:
                report = json.loads(summary.read_text())
                for point in report.get("smaller", []) + report.get("bigger", []):
                    record[point["name"].rsplit("/", 1)[-1]] = point["value"]
                record["drain_seconds"] = report.get("phases", {}).get("drain_seconds")
                record["round_trip_ms"] = (report.get("pg_round_trip") or {}).get("proxied_ms")
            found.append(record)
    found.sort(key=lambda r: (r["rtt"], r["round"], r["side"]))
    return found


def number(value, digits: int) -> str:
    return "—" if value is None else f"{value:.{digits}f}"


def scenario_tables(records: list[dict]) -> list[str]:
    lines = [
        "### reference/ci, each run",
        "",
        "flusso → Toxiproxy → Postgres; the harness's writers and probes direct.",
        "",
        "| RTT ms | side | round | SELECT 1 via proxy ms | p50 ms | p99 ms | drain changes/s | drain s"
        " | backfill docs/s | cpu s | peak RSS MiB |",
        "| ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |",
    ]
    for r in records:
        head = f"| {r['rtt']} | {r['side']} | {r['round']} |"
        if r.get("failed"):
            reason = " ".join(r["failed"].split()).replace("|", "\\|")
            lines.append(f"{head} {reason} | | | | | | | |")
            continue
        lines.append(
            f"{head} {number(r.get('round_trip_ms'), 3)} | {number(r.get('visible_latency_p50_ms'), 1)}"
            f" | {number(r.get('visible_latency_p99_ms'), 1)} | {number(r.get('drain_changes_per_s'), 0)}"
            f" | {number(r.get('drain_seconds'), 1)} | {number(r.get('backfill_docs_per_s'), 0)}"
            f" | {number(r.get('cpu_seconds'), 1)} | {number(r.get('peak_rss_mib'), 0)} |"
        )
    lines += [
        "",
        "### reference/ci, mean over rounds",
        "",
        "| RTT ms | metric | base | head | change | base rounds | head rounds |",
        "| ---: | --- | ---: | ---: | ---: | --- | --- |",
    ]
    for rtt in sorted({r["rtt"] for r in records}):
        for key, label, digits in METRICS:
            values = {
                side: [r[key] for r in records if r["rtt"] == rtt and r["side"] == side and r.get(key) is not None]
                for side in ("base", "head")
            }
            if not values["base"] or not values["head"]:
                continue
            base, head = statistics.mean(values["base"]), statistics.mean(values["head"])
            change = f"{(head / base - 1) * 100:+.1f}%" if base else "—"
            each = {side: ", ".join(f"{v:.{digits}f}" for v in vs) for side, vs in values.items()}
            lines.append(
                f"| {rtt} | {label} | {base:.{digits}f} | {head:.{digits}f} | {change} | {each['base']} | {each['head']} |"
            )
    return lines


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    out = pathlib.Path(sys.argv[1])
    lines = ["## Scenario", ""]
    records = runs(out)
    lines += scenario_tables(records) if records else ["(no scenario run)"]
    lines += ["", "## Component benches (review-ab.sh --pg-delay-ms)"]
    components = sorted((out / "components").glob("rtt*.md"), key=rtt_of) if (out / "components").is_dir() else []
    if not components:
        lines += ["", "(no component run)"]
    for table in components:
        lines += ["", f"### RTT {rtt_of(table)} ms", "", table.read_text().strip()]
    notes = out / "notes.md"
    if notes.is_file() and notes.read_text().strip():
        lines += ["", "## Notes", "", notes.read_text().strip()]
    print("\n".join(lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
