"""Tests for the review-latency job: its tables (review-latency-table.py) and its runs
(review-latency.sh).

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

`Tables` runs the table script over the directory layout review-latency.sh leaves: flusso-bench's
`summary.json` (or `failure.json`) per scenario run, review-ab.sh's table per round trip, and the
notes. `Script` runs review-latency.sh with STEP=measure in a throwaway repository, over stand-in
`flusso-bench`, `review-ab.sh`, `docker` and `curl` that record what they were asked.
"""
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import time
import unittest

HERE = pathlib.Path(__file__).resolve().parent
TABLE = HERE / "review-latency-table.py"
SCRIPT = HERE / "review-latency.sh"


def summary(p50: float, drain: float, proxied: float) -> dict:
    series = "reference/ci"
    return {
        "pg_round_trip": {"added_ms": 5, "direct_ms": 0.06, "proxied_ms": proxied},
        "phases": {"drain_seconds": 12.5},
        "smaller": [
            {"name": f"{series}/visible_latency_p50_ms", "unit": "ms", "value": p50},
            {"name": f"{series}/visible_latency_p99_ms", "unit": "ms", "value": p50 * 2},
        ],
        "bigger": [{"name": f"{series}/drain_changes_per_s", "unit": "changes/s", "value": drain}],
    }


class Tables(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.out = pathlib.Path(tmp.name)

    def scenario(self, rtt: int, side: str, round_: int, report: dict | None) -> None:
        run = self.out / "scenario" / f"rtt{rtt}" / f"{side}-{round_}" / "reference-ci"
        run.mkdir(parents=True)
        if report is not None:
            (run / "summary.json").write_text(json.dumps(report))

    def table(self) -> str:
        result = subprocess.run([sys.executable, TABLE, self.out], capture_output=True, text=True, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def row(self, text: str, start: str) -> list[str]:
        line = next(line for line in text.splitlines() if line.startswith(start))
        return [cell.strip() for cell in line.strip("|").split("|")]

    def test_each_run_is_a_row_and_the_means_compare_head_with_base(self) -> None:
        self.scenario(5, "base", 1, summary(100.0, 1000.0, 5.49))
        self.scenario(5, "head", 1, summary(80.0, 1100.0, 5.51))
        self.scenario(5, "base", 2, summary(110.0, 1000.0, 5.48))
        self.scenario(5, "head", 2, summary(90.0, 1300.0, 5.50))
        text = self.table()
        self.assertEqual(self.row(text, "| 5 | base | 1 |")[3:6], ["5.490", "100.0", "200.0"])
        self.assertEqual(
            self.row(text, "| 5 | visible p50 ms |"), ["5", "visible p50 ms", "105.0", "85.0", "-19.0%", "100.0, 110.0", "80.0, 90.0"]
        )
        self.assertEqual(self.row(text, "| 5 | drain changes/s |")[4], "+20.0%")

    def test_round_trips_are_ordered_by_number_and_a_failed_run_is_listed(self) -> None:
        self.scenario(10, "base", 1, summary(1.0, 1.0, 10.0))
        self.scenario(1, "base", 1, summary(1.0, 1.0, 1.2))
        self.scenario(1, "head", 1, None)
        text = self.table()
        self.assertLess(text.index("| 1 | base | 1 |"), text.index("| 10 | base | 1 |"))
        self.assertIn("| 1 | head | 1 | failed, no report (see stderr.log) |", text)
        self.assertNotIn("| 1 | visible p50 ms |", text)

    def test_a_failed_run_gives_its_phase_and_reason_and_a_cut_run_says_so(self) -> None:
        self.scenario(5, "base", 1, None)
        failure = {"phase": "setup", "reason": "a round trip took 0.2 ms:\nthe latency toxic | did not take"}
        (self.out / "scenario" / "rtt5" / "base-1" / "reference-ci" / "failure.json").write_text(json.dumps(failure))
        self.scenario(5, "head", 1, None)
        (self.out / "scenario" / "rtt5" / "head-1" / "cut").touch()
        text = self.table()
        self.assertIn(
            "| 5 | base | 1 | failed in setup: a round trip took 0.2 ms: the latency toxic \\| did not take |", text
        )
        self.assertIn("| 5 | head | 1 | cut at the stop |", text)

    def test_component_tables_and_notes_follow_the_scenario(self) -> None:
        components = self.out / "components"
        components.mkdir()
        (components / "rtt5.md").write_text("| case | base |\n| --- | --- |\n| `key/int` | 9 ms |\n")
        (components / "rtt0.md").write_text("| case | base |\n")
        (self.out / "notes.md").write_text("- Component benches at RTT 5 ms and above skipped: out of time.\n")
        text = self.table()
        self.assertIn("(no scenario run)", text)
        self.assertLess(text.index("### RTT 0 ms"), text.index("### RTT 5 ms"))
        self.assertIn("| `key/int` | 9 ms |", text)
        self.assertIn("## Notes", text)

    def test_nothing_measured_says_so(self) -> None:
        text = self.table()
        self.assertIn("(no scenario run)", text)
        self.assertIn("(no component run)", text)
        self.assertNotIn("## Notes", text)


FAKE_BENCH = r"""#!/usr/bin/env bash
set -euo pipefail
while [ $# -gt 0 ]; do
  case $1 in
    --flusso-bin) bin=$2; shift ;;
    --pg-delay-ms) rtt=$2; shift ;;
    --out) out=$2; shift ;;
  esac
  shift
done
side=head
case $bin in *base-target*) side=base ;; esac
echo "scenario $side $rtt" >>"$FAKE_LOG"
mkdir -p "$out/reference-ci"
if [ "${FAKE_SLEEP:-}" ]; then exec sleep "$FAKE_SLEEP"; fi
if [ "${FAKE_FAIL_RTT:-x}" = "$rtt" ]; then
  echo '{"phase": "setup", "reason": "the latency toxic did not take"}' >"$out/reference-ci/failure.json"
  exit 1
fi
echo '{"smaller": [{"name": "reference/ci/visible_latency_p50_ms", "value": 10}], "bigger": []}' \
  >"$out/reference-ci/summary.json"
"""

FAKE_REVIEW_AB = r"""#!/usr/bin/env bash
set -euo pipefail
while [ $# -gt 0 ]; do
  case $1 in --pg-delay-ms) rtt=$2; shift ;; esac
  shift
done
echo "components $rtt" >>"$FAKE_LOG"
if [ "$rtt" = 0 ] || [ "${FAKE_AB_OK:-}" ]; then
  dir=$FAKE_DIR/criterion-$rtt
  mkdir -p "$dir/pg16"
  printf 'status ok\n| case | base |\n| `key/int` | 9 ms |\n' >"$dir/pg16/table.md"
  echo "Criterion output: $dir"
  exit 0
fi
echo "setup went wrong"
exit 2
"""

FAKE_DOCKER = r"""#!/usr/bin/env bash
[ "$1" = port ] && echo "127.0.0.1:1"
exit 0
"""


class Script(unittest.TestCase):
    def setUp(self) -> None:
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = pathlib.Path(tmp.name)
        self.repo = self.root / "repo"
        self.repo.mkdir()
        git = ["git", "-C", str(self.repo), "-c", "user.name=t", "-c", "user.email=t@t"]
        subprocess.run(git[:3] + ["init", "-q"], check=True)
        subprocess.run(git + ["commit", "-q", "--allow-empty", "-m", "base"], check=True)
        self.bin = self.root / "bin"
        self.target = self.root / "target"
        (self.target / "release").mkdir(parents=True)
        self.write(self.target / "release" / "flusso-bench", FAKE_BENCH)
        self.write(self.target / "release" / "flusso", "#!/bin/sh\n")
        self.review_ab = self.write(self.root / "review-ab.sh", FAKE_REVIEW_AB)
        self.write(self.bin / "docker", FAKE_DOCKER)
        self.write(self.bin / "curl", "#!/bin/sh\nexit 0\n")
        self.log = self.root / "calls.log"
        self.out = self.root / "out"

    def write(self, path: pathlib.Path, text: str) -> pathlib.Path:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        path.chmod(0o755)
        return path

    def run_script(self, **env: str) -> subprocess.CompletedProcess:
        environ = {
            **os.environ,
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "STEP": "measure",
            "CARGO_TARGET_DIR": str(self.target),
            "RUNNER_TEMP": str(self.root / "runner"),
            "REVIEW_LATENCY_REVIEW_AB": str(self.review_ab),
            "FAKE_LOG": str(self.log),
            "FAKE_DIR": str(self.root),
            **env,
        }
        for key in ("REVIEW_LATENCY_DEADLINE", "REVIEW_LATENCY_STOP"):
            if key not in env:
                environ.pop(key, None)
        return subprocess.run(
            ["bash", SCRIPT, "HEAD", self.out], cwd=self.repo, env=environ, capture_output=True, text=True, check=False
        )

    def calls(self) -> list[str]:
        return self.log.read_text().splitlines() if self.log.exists() else []

    def notes(self) -> str:
        return (self.out / "notes.md").read_text()

    def test_sides_alternate_each_round_then_each_round_trip_gets_its_component_table(self) -> None:
        result = self.run_script(REVIEW_LATENCY_RTTS="0 5", REVIEW_LATENCY_ROUNDS="2")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(
            self.calls(),
            [
                "scenario base 0", "scenario head 0", "scenario base 5", "scenario head 5",
                "scenario head 0", "scenario base 0", "scenario head 5", "scenario base 5",
                "components 0", "components 5",
            ],
        )
        table = (self.out / "components" / "rtt0.md").read_text()
        self.assertIn("| `key/int` | 9 ms |", table)
        self.assertNotIn("status ok", table)
        self.assertTrue((self.out / "components" / "rtt0" / "pg16" / "table.md").is_file())
        fallback = (self.out / "components" / "rtt5.md").read_text()
        self.assertIn("review-ab.sh exited 2:", fallback)
        self.assertIn("setup went wrong", fallback)
        self.assertIn("### RTT 5 ms", (self.out / "summary.md").read_text())

    def test_a_failed_scenario_run_fails_the_script_after_the_summary_names_why(self) -> None:
        result = self.run_script(REVIEW_LATENCY_RTTS="0 5", REVIEW_LATENCY_ROUNDS="1", FAKE_FAIL_RTT="5", FAKE_AB_OK="1")
        self.assertEqual(result.returncode, 1, result.stderr)
        summary = (self.out / "summary.md").read_text()
        self.assertIn("| 5 | base | 1 | failed in setup: the latency toxic did not take |", summary)
        self.assertIn("| 0 | base | 1 | —", summary)

    def test_everything_passing_exits_zero(self) -> None:
        result = self.run_script(REVIEW_LATENCY_RTTS="0 5", REVIEW_LATENCY_ROUNDS="1", FAKE_AB_OK="1")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_past_the_deadline_round_one_still_runs_and_nothing_else_starts(self) -> None:
        result = self.run_script(REVIEW_LATENCY_RTTS="0", REVIEW_LATENCY_ROUNDS="3", REVIEW_LATENCY_DEADLINE="1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls(), ["scenario base 0", "scenario head 0"])
        self.assertIn("Scenario round 2 and later skipped: out of time.", self.notes())
        self.assertIn("Component benches at RTT 0 ms and above skipped: out of time.", self.notes())
        self.assertIn("## Notes", (self.out / "summary.md").read_text())

    def test_at_the_stop_the_run_going_is_cut_and_nothing_more_starts(self) -> None:
        stop = str(int(time.time()) + 3)
        result = self.run_script(REVIEW_LATENCY_RTTS="0", REVIEW_LATENCY_ROUNDS="2", REVIEW_LATENCY_STOP=stop, FAKE_SLEEP="60")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls(), ["scenario base 0"])
        self.assertIn("Scenario round 1, RTT 0 ms, base: cut at the stop.", self.notes())
        self.assertIn("Scenario from round 1, RTT 0 ms, head on skipped: stopped.", self.notes())
        self.assertIn("Component benches at RTT 0 ms and above skipped: out of time.", self.notes())
        self.assertIn("| 0 | base | 1 | cut at the stop |", (self.out / "summary.md").read_text())


if __name__ == "__main__":
    unittest.main()
