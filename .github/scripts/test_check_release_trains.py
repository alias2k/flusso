"""Tests for check-release-trains.py, the guard of the release version rules.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The guard runs over small workspaces written to a temporary directory: a root `Cargo.toml`, a
`release-groups.toml`, and one manifest per crate.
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
        grouped: dict[str, list[str]] = {}
        for path, (name, version, group) in crates.items():
            manifest = f'[package]\nname = "{name}"\nversion = "{version}"\n'
            manifest += (extra_manifest or {}).get(path, "")
            (self.root / path).mkdir(parents=True)
            (self.root / path / "Cargo.toml").write_text(manifest)
            if group is not None:
                grouped.setdefault(group, []).append(name)
        self.write_groups(grouped)

    def write_groups(self, grouped: dict[str, list[str]]) -> None:
        tables = [f"[groups.{group}]\ncrates = {names!r}\n" for group, names in grouped.items()]
        (self.root / "release-groups.toml").write_text("\n".join(tables).replace("'", '"'))

    def problems(self, branch: str | None = None, lines: list[tuple[int, int]] | None = None) -> list[str]:
        return guard.problems(self.root, branch, "main", lines)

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
        self.assertIn("no group", problem)

    def test_a_crate_that_does_not_publish_is_ignored(self) -> None:
        crates = changed(
            **{"dev/bench": ("flusso-bench", "0.1.0", None), "dev/e2e": ("flusso-e2e", "0.0.0", None)}
        )
        manifest = {"dev/bench": "publish = false\n", "dev/e2e": "publish = []\n"}
        with Workspace(crates, manifest) as workspace:
            self.assertEqual(workspace.problems(), [])

    def test_a_grouped_name_with_no_crate_fails(self) -> None:
        with Workspace(ALIGNED) as workspace:
            groups = {group: [name for name, _, g in ALIGNED.values() if g == group] for group in ("libs", "cli", "query")}
            groups["libs"].append("flusso-gone")
            workspace.write_groups(groups)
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


class Branches(unittest.TestCase):
    def test_a_release_line_holding_its_own_minor_passes(self) -> None:
        with Workspace(ALIGNED) as workspace:
            self.assertEqual(workspace.problems("release/0.19"), [])

    def test_a_release_line_holding_another_minor_fails_naming_each_crate(self) -> None:
        with Workspace(ALIGNED) as workspace:
            [problem] = workspace.problems("release/0.18")
        self.assertIn("`release/0.18` every publishable crate is 0.18.*", problem)
        self.assertIn("flusso-cli 0.19.2", problem)
        self.assertIn("flusso-kernel 0.19.0", problem)

    def test_a_release_line_holding_another_major_fails(self) -> None:
        with Workspace(ALIGNED) as workspace:
            [problem] = workspace.problems("release/1.19")
        self.assertIn("1.19.*", problem)

    def test_main_past_the_newest_line_passes(self) -> None:
        with Workspace(ALIGNED) as workspace:
            self.assertEqual(workspace.problems("main", [(0, 17), (0, 18)]), [])

    def test_main_on_the_newest_line_fails_asking_for_the_next_minor(self) -> None:
        with Workspace(ALIGNED) as workspace:
            [problem] = workspace.problems("main", [(0, 18), (0, 19)])
        self.assertIn("`release/0.19` is the newest line", problem)
        self.assertIn("bump `main` to 0.20.0", problem)

    def test_main_behind_the_newest_line_fails(self) -> None:
        with Workspace(ALIGNED) as workspace:
            [problem] = workspace.problems("main", [(0, 20)])
        self.assertIn("0.21.0", problem)

    def test_main_two_minors_past_the_newest_line_fails(self) -> None:
        with Workspace(ALIGNED) as workspace:
            [problem] = workspace.problems("main", [(0, 17)])
        self.assertIn("holds 0.18.*", problem)

    def test_main_on_another_major_fails(self) -> None:
        crates = {path: (name, "1.0.0", group) for path, (name, _, group) in ALIGNED.items()}
        with Workspace(crates) as workspace:
            [problem] = workspace.problems("main", [(0, 19)])
        self.assertIn("a major release changes this rule first", problem)

    def test_main_without_release_lines_checks_only_the_groups(self) -> None:
        with Workspace(ALIGNED) as workspace:
            self.assertEqual(workspace.problems("main", []), [])

    def test_a_crate_that_does_not_publish_is_off_the_line_rule(self) -> None:
        crates = changed(**{"dev/bench": ("flusso-bench", "0.0.0", None)})
        with Workspace(crates, {"dev/bench": "publish = false\n"}) as workspace:
            self.assertEqual(workspace.problems("release/0.19"), [])
            self.assertEqual(workspace.problems("main", [(0, 18)]), [])

    def test_another_branch_checks_only_the_groups(self) -> None:
        with Workspace(ALIGNED) as workspace:
            self.assertEqual(workspace.problems("feat/x", [(0, 19)]), [])

    def test_the_lines_are_read_from_ls_remote_output(self) -> None:
        listed = "abc\trefs/heads/release/0.18\ndef\trefs/heads/release/0.19\n0\trefs/heads/release/next\n"
        self.assertEqual(guard.release_groups.release_lines(listed), [(0, 18), (0, 19)])

    def test_the_script_reads_the_branch_and_the_lines(self) -> None:
        with Workspace(ALIGNED) as workspace:
            run = subprocess.run(
                [sys.executable, str(SCRIPT), str(workspace.root), "--branch", "main",
                 "--release-lines", "aaa refs/heads/release/0.19"],
                capture_output=True, text=True,
            )
        self.assertEqual(run.returncode, 1)
        self.assertIn("bump `main` to 0.20.0", run.stdout)


if __name__ == "__main__":
    unittest.main()
