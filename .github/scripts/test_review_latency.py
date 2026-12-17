"""Tests for the review-latency job's tables (review-latency-table.py).

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The script runs as a subprocess over the directory layout review-latency.sh leaves: flusso-bench's
`summary.json` per scenario run, review-ab.sh's table per round trip, and the notes.
"""
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
TABLE = HERE / "review-latency-table.py"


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
        self.assertIn("| 1 | head | 1 | failed |", text)
        self.assertNotIn("| 1 | visible p50 ms |", text)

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


if __name__ == "__main__":
    unittest.main()
