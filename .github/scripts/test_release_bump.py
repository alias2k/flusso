"""Tests for release-bump.py, the bump pull request of a release line.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

Each case builds a git repository with a small workspace on a `release/0.19` branch, tags a
release the way publish.yml does (`<crate>-v<version>`), adds commits, and runs the bump.
"""
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
SCRIPT = HERE / "release-bump.py"
spec = importlib.util.spec_from_file_location("release_bump", SCRIPT)
bump = importlib.util.module_from_spec(spec)
spec.loader.exec_module(bump)
rg = bump.rg

REPO_URL = "https://github.com/alias2k/flusso"
CRATES = {
    "libs/kernel": ("flusso-kernel", "libs"),
    "libs/kernel/derive": ("flusso-kernel-derive", "libs"),
    "apps/cli": ("flusso-cli", "cli"),
    "sdk/query": ("flusso-query", "query"),
    "sdk/query-derive": ("flusso-query-derive", "query"),
}
ENV = {**os.environ, "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t",
       "GIT_COMMITTER_EMAIL": "t@t"}
OLD_CHANGELOG = """# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [0.19.0](https://github.com/alias2k/flusso/compare/x-v0.18.0...x-v0.19.0) - 2026-11-30

### Fixed

- an old fix
"""


class Line:
    """A repository on `branch` with every crate at `version`, tagged as released unless `tagged` is off."""

    def __init__(self, version: str = "0.19.0", tagged: bool = True, branch: str = "release/0.19") -> None:
        self.branch = branch
        self.dir = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.dir.name)
        (self.root / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["libs/kernel", "libs/kernel/derive", "apps/cli", "sdk/*"]\n'
        )
        groups: dict[str, list[str]] = {}
        lock = ["version = 4\n"]
        for path, (name, group) in CRATES.items():
            directory = self.root / path
            directory.mkdir(parents=True, exist_ok=True)
            manifest = f'[package]\nname = "{name}"\nversion = "{version}"\n'
            if name == "flusso-query":
                manifest += f'\n[dependencies]\nflusso-query-derive = {{ path = "../query-derive", version = "={version}" }}\n'
            (directory / "Cargo.toml").write_text(manifest)
            (directory / "CHANGELOG.md").write_text(OLD_CHANGELOG)
            (directory / "lib.rs").write_text("")
            groups.setdefault(group, []).append(name)
            lock.append(f'[[package]]\nname = "{name}"\nversion = "{version}"\n')
        (self.root / "release-groups.toml").write_text(
            "\n".join(f"[groups.{group}]\ncrates = {json.dumps(names)}\n" for group, names in groups.items())
        )
        (self.root / "Cargo.lock").write_text("\n".join(lock))
        self.git("init", "-q", "-b", branch)
        self.git("add", "-A")
        self.git("commit", "-qm", "chore: release v0.19.0")
        if tagged:
            for name, _ in CRATES.values():
                self.git("tag", "-a", f"{name}-v{version}", "-m", "release")

    def git(self, *args: str) -> str:
        return subprocess.run(["git", *args], cwd=self.root, env=ENV, check=True, capture_output=True, text=True).stdout

    def commit(self, path: str, message: str) -> None:
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(target.read_text() + "x\n" if target.exists() else "x\n")
        self.git("add", "-A")
        self.git("commit", "-qm", message)

    def bump(self, date: str = "2026-12-01") -> list:
        bumps = bump.plan(self.root, self.branch)
        bump.apply(self.root, bumps, date, REPO_URL)
        return bumps

    def version(self, name: str) -> str:
        return rg.crates(self.root)[name].version

    def changelog(self, path: str) -> str:
        return (self.root / path / "CHANGELOG.md").read_text()

    def __enter__(self) -> "Line":
        return self

    def __exit__(self, *_) -> None:
        self.dir.cleanup()


class Versions(unittest.TestCase):
    def test_a_changed_group_moves_one_patch_and_the_others_stay(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a sort keeps its default")

            [found] = line.bump()

            self.assertEqual((found.group, str(found.previous), str(found.version)), ("query", "0.19.0", "0.19.1"))
            self.assertEqual(line.version("flusso-query"), "0.19.1")
            self.assertEqual(line.version("flusso-query-derive"), "0.19.1")
            self.assertEqual(line.version("flusso-kernel"), "0.19.0")
            self.assertIn('version = "=0.19.1"', (line.root / "sdk/query/Cargo.toml").read_text())
            self.assertIn('name = "flusso-query-derive"\nversion = "0.19.1"', (line.root / "Cargo.lock").read_text())

    def test_nothing_changed_bumps_nothing(self) -> None:
        with Line() as line:
            line.commit("docs/x.md", "docs: outside every crate")
            line.commit("sdk/query/CHANGELOG.md", "docs: a changelog edit")

            self.assertEqual(line.bump(), [])
            self.assertEqual(line.git("status", "--porcelain"), "")

    def test_a_manifest_already_past_its_release_keeps_its_version(self) -> None:
        with Line() as line:
            rg.set_version(line.root, "flusso-cli", "0.19.3")
            line.git("commit", "-qam", "chore(release): cli 0.19.3")
            line.commit("apps/cli/lib.rs", "fix(cli): a flag")

            [found] = line.bump()

            self.assertEqual(str(found.version), "0.19.3")
            self.assertIn("## [0.19.3](https://github.com/alias2k/flusso/compare/flusso-cli-v0.19.0...flusso-cli-v0.19.3)",
                          line.changelog("apps/cli"))

    def test_a_lines_first_release_keeps_the_manifest_version(self) -> None:
        with Line("0.20.0", tagged=False, branch="release/0.20") as line:
            line.git("tag", "-a", "flusso-cli-v0.19.0", "-m", "an earlier release, reachable from the line")

            versions = {item.group: str(item.version) for item in line.bump()}

            self.assertEqual(versions, {"libs": "0.20.0", "cli": "0.20.0", "query": "0.20.0"})

    def test_a_version_off_the_line_is_refused(self) -> None:
        with Line("0.20.0") as line:
            with self.assertRaisesRegex(rg.Refused, "only the patch moves"):
                bump.plan(line.root, "release/0.19")

    def test_a_branch_that_is_no_release_line_is_refused(self) -> None:
        with Line() as line:
            with self.assertRaisesRegex(rg.Refused, "no release branch"):
                bump.plan(line.root, "main")

    def test_a_pre_release_tag_is_not_a_previous_release(self) -> None:
        with Line() as line:
            line.git("tag", "flusso-cli-v0.19.1-rc")
            line.commit("apps/cli/lib.rs", "fix(cli): a flag")

            [found] = line.bump()

            self.assertEqual(str(found.version), "0.19.1")


class Changelogs(unittest.TestCase):
    def test_the_section_takes_release_plzs_form_under_unreleased(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a sort keeps its default (#520)")
            line.commit("sdk/query/lib.rs", "feat(query)!: a new handle")
            line.commit("sdk/query/lib.rs", "a plain message\n\nwith a body")
            line.commit("sdk/query/lib.rs", "docs(query): explain it")

            line.bump()

            text = line.changelog("sdk/query")
            expected = """## [Unreleased]

## [0.19.1](https://github.com/alias2k/flusso/compare/flusso-query-v0.19.0...flusso-query-v0.19.1) - 2026-12-01

### Added

- *(query)* [**breaking**] a new handle

### Fixed

- *(query)* a sort keeps its default ([#520](https://github.com/alias2k/flusso/pull/520))

### Other

- *(query)* explain it
- a plain message

## [0.19.0]"""
            self.assertIn(expected, text)
            self.assertTrue(text.endswith("- an old fix\n"))

    def test_a_crate_without_changes_of_its_own_says_so(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")

            line.bump()

            self.assertIn("### Other\n\n- released with the query group; no change of its own",
                          line.changelog("sdk/query-derive"))

    def test_a_nested_crates_commit_is_not_its_parents(self) -> None:
        with Line() as line:
            line.commit("libs/kernel/derive/lib.rs", "fix(kernel): the derive")

            line.bump()

            self.assertIn("- *(kernel)* the derive", line.changelog("libs/kernel/derive"))
            self.assertIn("no change of its own", line.changelog("libs/kernel"))

    def test_running_again_after_the_bump_is_committed_changes_nothing(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            line.bump("2026-12-01")
            line.git("commit", "-qam", "chore(release): query 0.19.1")

            line.bump("2026-12-09")

            self.assertEqual(line.git("status", "--porcelain"), "")

    def test_a_new_fix_before_the_tag_rewrites_the_section_keeping_its_date(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            line.bump("2026-12-01")
            line.git("commit", "-qam", "chore(release): query 0.19.1")
            line.commit("sdk/query/lib.rs", "fix(query): another fix")

            [found] = line.bump("2026-12-09")

            text = line.changelog("sdk/query")
            self.assertEqual(str(found.version), "0.19.1")
            self.assertEqual(text.count("## [0.19.1]"), 1)
            self.assertIn("v0.19.1) - 2026-12-01", text)
            self.assertIn("- *(query)* another fix\n- *(query)* a fix", text)

    def test_a_missing_changelog_is_created(self) -> None:
        with Line() as line:
            (line.root / "apps/cli/CHANGELOG.md").unlink()
            line.git("commit", "-qam", "docs: drop it")
            line.commit("apps/cli/lib.rs", "fix(cli): a flag")

            line.bump()

            text = line.changelog("apps/cli")
            self.assertTrue(text.startswith("# Changelog"))
            self.assertIn("## [Unreleased]\n\n## [0.19.1]", text)


class PullRequest(unittest.TestCase):
    def test_the_body_names_each_tag_and_flags_a_breaking_commit(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query)!: a breaking fix")
            line.commit("apps/cli/lib.rs", "fix(cli): a flag")

            bumps = line.bump()
            text = bump.body("release/0.19", bumps, REPO_URL)

            self.assertEqual(bump.title(bumps), "chore(release): cli 0.19.1, query 0.19.1")
            self.assertIn("git tag query-v0.19.1 && git push origin query-v0.19.1", text)
            self.assertIn("> [!WARNING]", text)
            self.assertIn("query / flusso-query: a breaking fix", text)

    def test_the_script_writes_its_outputs(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            output = line.root.parent / f"{line.root.name}.out"
            body = line.root.parent / f"{line.root.name}.md"

            run = subprocess.run([sys.executable, str(SCRIPT), "--root", str(line.root), "--branch", "release/0.19",
                                  "--output", str(output), "--body", str(body)], capture_output=True, text=True)

            self.assertEqual(run.returncode, 0, run.stdout + run.stderr)
            self.assertIn("changed=true\ntitle=chore(release): query 0.19.1\ngroups=query-v0.19.1\n", output.read_text())
            self.assertIn("| query | 0.19.0 | 0.19.1 |", body.read_text())
            output.unlink()
            body.unlink()

    def test_the_script_refuses_with_an_error_annotation(self) -> None:
        with Line() as line:
            run = subprocess.run([sys.executable, str(SCRIPT), "--root", str(line.root), "--branch", "main"],
                                 capture_output=True, text=True)

        self.assertEqual(run.returncode, 1)
        self.assertIn("::error::`main` is no release branch", run.stdout)


if __name__ == "__main__":
    unittest.main()
