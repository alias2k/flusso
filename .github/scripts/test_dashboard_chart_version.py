"""The dashboard chart's `appVersion` follows `flusso-cli`'s version.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The dashboard image is built from the cli's release tags and tagged with its version, so the
chart's default image tag is the cli's version. `release_groups.set_version` moves it with the cli
(the bump on a line, the cut's move on `main`) and `release_groups.problems` (the version rules,
`check-release-trains.py`) fails a tree where the two differ.
"""
import pathlib
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

import release_groups as rg  # noqa: E402

ROOT = HERE.parent.parent
CHART = 'apiVersion: v2\nname: flusso-dashboard\nversion: 0.1.0\n# The image tag.\nappVersion: "{}"\n'


class Workspace:
    """A cli crate in its group, with the dashboard chart at `chart_version`."""

    def __init__(self, cli_version: str, chart_version: str) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.dir.name)
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = ["apps/*"]\n')
        (self.root / "apps/cli").mkdir(parents=True)
        (self.root / "apps/cli/Cargo.toml").write_text(
            f'[package]\nname = "flusso-cli"\nversion = "{cli_version}"\n'
        )
        (self.root / "release-groups.toml").write_text('[groups.cli]\ncrates = ["flusso-cli"]\n')
        self.chart = self.root / rg.DASHBOARD_CHART
        self.chart.parent.mkdir(parents=True)
        self.chart.write_text(CHART.format(chart_version))

    def __enter__(self) -> "Workspace":
        return self

    def __exit__(self, *_) -> None:
        self.dir.cleanup()


class DashboardChartVersion(unittest.TestCase):
    def test_the_repository_chart_runs_the_cli_version(self) -> None:
        cli = rg.crates(ROOT)[rg.DASHBOARD_RIDES_ON].version
        held = rg.APP_VERSION.search((ROOT / rg.DASHBOARD_CHART).read_text())
        self.assertIsNotNone(held)
        self.assertEqual(held.group(2), cli)

    def test_a_chart_behind_the_cli_breaks_the_version_rules(self) -> None:
        with Workspace("0.20.1", "0.20.0") as workspace:
            found = rg.problems(workspace.root)
        self.assertEqual(len(found), 1)
        self.assertIn('set appVersion to "0.20.1"', found[0])

    def test_a_chart_on_the_cli_version_passes(self) -> None:
        with Workspace("0.20.1", "0.20.1") as workspace:
            self.assertEqual(rg.problems(workspace.root), [])

    def test_moving_the_cli_moves_the_chart_and_keeps_the_rest(self) -> None:
        with Workspace("0.20.0", "0.20.0") as workspace:
            changed = rg.set_version(workspace.root, "flusso-cli", "0.20.1")
            self.assertIn(workspace.chart, changed)
            self.assertEqual(workspace.chart.read_text(), CHART.format("0.20.1"))
            self.assertEqual(rg.problems(workspace.root), [])

    def test_the_cut_moves_the_chart_to_the_next_minor(self) -> None:
        with Workspace("0.20.3", "0.20.3") as workspace:
            rg.next_minor(workspace.root, rg.Version.parse("0.21.0"))
            self.assertEqual(workspace.chart.read_text(), CHART.format("0.21.0"))


if __name__ == "__main__":
    unittest.main()
