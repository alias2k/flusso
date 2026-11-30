"""Tests for check-release-trains.py, the guard that the release trains share a minor.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The guard runs over small workspaces written to a temporary directory: a root `Cargo.toml`, a
`release-plz.toml`, and one manifest per crate.
"""
import importlib.util
import pathlib
import subprocess
import sys
import tempfile
import textwrap
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SCRIPT = HERE / "check-release-trains.py"

spec = importlib.util.spec_from_file_location("check_release_trains", SCRIPT)
guard = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guard)

ALIGNED = {
    "libs/kernel": ("flusso-kernel", "0.19.0", "libs"),
    "libs/engine": ("flusso-engine", "0.19.0", "libs"),
    "apps/cli": ("flusso-cli", "0.19.2", "cli"),
    "sdk/query": ("flusso-query", "0.19.1", "query"),
    "sdk/query-derive": ("flusso-query-derive", "0.19.1", "query"),
}


class Workspace:
    """A workspace on disk: `crates` maps a directory to (name, version, group or None)."""

    def __init__(self, crates: dict, extra_manifest: dict | None = None) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.dir.name)
        members = ", ".join(f'"{path}"' for path in sorted({p.split("/")[0] + "/*" for p in crates}))
        (self.root / "Cargo.toml").write_text(f"[workspace]\nmembers = [{members}]\n")
        packages = []
        for path, (name, version, group) in crates.items():
            manifest = f'[package]\nname = "{name}"\nversion = "{version}"\n'
            manifest += (extra_manifest or {}).get(path, "")
            (self.root / path).mkdir(parents=True)
            (self.root / path / "Cargo.toml").write_text(manifest)
            if group is not None:
                packages.append(f'[[package]]\nname = "{name}"\nversion_group = "{group}"\n')
        (self.root / "release-plz.toml").write_text("[workspace]\n\n" + "\n".join(packages))

    def problems(self) -> list[str]:
        return guard.problems(self.root)

    def __enter__(self) -> "Workspace":
        return self

    def __exit__(self, *_) -> None:
        self.dir.cleanup()


def changed(**crates) -> dict:
    return {**ALIGNED, **crates}


class Trains(unittest.TestCase):
    def test_aligned_trains_pass(self) -> None:
        with Workspace(ALIGNED) as workspace:
            self.assertEqual(workspace.problems(), [])

    def test_a_patch_difference_across_trains_passes(self) -> None:
        crates = changed(**{"apps/cli": ("flusso-cli", "0.19.7", "cli")})
        with Workspace(crates) as workspace:
            self.assertEqual(workspace.problems(), [])

    def test_a_minor_difference_across_trains_fails_naming_both(self) -> None:
        crates = changed(
            **{
                "sdk/query": ("flusso-query", "0.18.1", "query"),
                "sdk/query-derive": ("flusso-query-derive", "0.18.1", "query"),
            }
        )
        with Workspace(crates) as workspace:
            [problem] = workspace.problems()
        self.assertIn("major.minor", problem)
        self.assertIn("query 0.18.1", problem)
        self.assertIn("libs 0.19.0", problem)

    def test_a_major_difference_across_trains_fails(self) -> None:
        crates = changed(**{"apps/cli": ("flusso-cli", "1.19.0", "cli")})
        with Workspace(crates) as workspace:
            [problem] = workspace.problems()
        self.assertIn("cli 1.19.0", problem)

    def test_a_difference_inside_a_train_fails_naming_its_crates(self) -> None:
        crates = changed(**{"sdk/query-derive": ("flusso-query-derive", "0.19.2", "query")})
        with Workspace(crates) as workspace:
            [problem] = workspace.problems()
        self.assertIn("'query'", problem)
        self.assertIn("flusso-query 0.19.1", problem)
        self.assertIn("flusso-query-derive 0.19.2", problem)

    def test_an_ungrouped_publishable_crate_fails(self) -> None:
        crates = changed(**{"libs/new": ("flusso-new", "0.19.0", None)})
        with Workspace(crates) as workspace:
            [problem] = workspace.problems()
        self.assertIn("flusso-new 0.19.0", problem)
        self.assertIn("no version_group", problem)

    def test_a_crate_that_does_not_publish_is_ignored(self) -> None:
        crates = changed(
            **{"dev/bench": ("flusso-bench", "0.1.0", None), "dev/e2e": ("flusso-e2e", "0.0.0", None)}
        )
        manifest = {"dev/bench": "publish = false\n", "dev/e2e": "publish = []\n"}
        with Workspace(crates, manifest) as workspace:
            self.assertEqual(workspace.problems(), [])

    def test_a_grouped_name_with_no_crate_fails(self) -> None:
        with Workspace(ALIGNED) as workspace:
            with (workspace.root / "release-plz.toml").open("a") as file:
                file.write('\n[[package]]\nname = "flusso-gone"\nversion_group = "libs"\n')
            [problem] = workspace.problems()
        self.assertIn("flusso-gone", problem)

    def test_a_version_inherited_from_the_workspace_is_read(self) -> None:
        crates = changed(**{"libs/engine": ("flusso-engine", "0.0.0", "libs")})
        manifest = {"libs/engine": ""}
        with Workspace(crates, manifest) as workspace:
            engine = workspace.root / "libs/engine/Cargo.toml"
            engine.write_text('[package]\nname = "flusso-engine"\nversion.workspace = true\n')
            with (workspace.root / "Cargo.toml").open("a") as file:
                file.write('\n[workspace.package]\nversion = "0.18.0"\n')
            [problem] = workspace.problems()
        self.assertIn("flusso-engine 0.18.0", problem)

    def test_an_excluded_member_is_not_read(self) -> None:
        crates = changed(**{"libs/fuzz": ("flusso-fuzz", "0.1.0", None)})
        with Workspace(crates) as workspace:
            root = workspace.root / "Cargo.toml"
            root.write_text(root.read_text() + 'exclude = ["libs/fuzz"]\n')
            self.assertEqual(workspace.problems(), [])

    def test_the_script_exits_1_and_prints_each_problem(self) -> None:
        crates = changed(**{"apps/cli": ("flusso-cli", "0.20.0", "cli")})
        with Workspace(crates) as workspace:
            run = subprocess.run(
                [sys.executable, str(SCRIPT), str(workspace.root)], capture_output=True, text=True
            )
        self.assertEqual(run.returncode, 1)
        self.assertIn("cli 0.20.0", run.stdout)

    def test_the_script_exits_0_on_aligned_trains(self) -> None:
        with Workspace(ALIGNED) as workspace:
            run = subprocess.run(
                [sys.executable, str(SCRIPT), str(workspace.root)], capture_output=True, text=True
            )
        self.assertEqual((run.returncode, run.stdout), (0, ""))


if __name__ == "__main__":
    unittest.main()
