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
RULES = [{"type": "required_status_checks", "parameters": {"required_status_checks": [{"context": "clippy + tests"}]}}]
PASSED = [{"id": 1, "name": "clippy + tests", "status": "completed", "conclusion": "success"}]
# No test reads the real crates.io: the index and the download host are empty local folders.
EMPTY = tempfile.mkdtemp()
os.environ["RELEASE_INDEX_URL"] = pathlib.Path(EMPTY).as_uri()
os.environ["RELEASE_DOWNLOAD_URL"] = pathlib.Path(EMPTY).as_uri()
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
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

    def bump(self, date: str = "2026-12-01", published=None, commit_of=None) -> list:
        bumps = bump.plan(self.root, self.branch, published=published, commit_of=commit_of)
        bump.apply(self.root, bumps, date, REPO_URL)
        return bumps

    def head(self) -> str:
        return self.git("rev-parse", "HEAD").strip()

    def merge_bump(self, date: str = "2026-12-01", **known) -> list:
        """Write the bump on this branch and commit it as release-pr.yml does (with its trailer)."""
        bumps = self.bump(date, **known)
        self.git("add", "-A")
        self.git("commit", "-qm", bump.title(bumps), "-m", f"Bump-Date: {date}")
        return bumps

    def version(self, name: str) -> str:
        return rg.crates(self.root)[name].version

    def set_root(self, tables: str, message: str = "chore: workspace") -> None:
        """Write the root manifest's workspace tables after its `[workspace]` members, and commit."""
        root = self.root / "Cargo.toml"
        members = root.read_text().split("\n\n")[0]
        root.write_text(members + "\n\n" + tables)
        self.git("add", "-A")
        self.git("commit", "-qm", message)

    def inherit(self, manifest: str, table: str, dependency: str) -> None:
        path = self.root / manifest
        path.write_text(path.read_text() + f"\n[{table}]\n{dependency}.workspace = true\n")
        self.git("commit", "-qam", f"chore: {manifest} inherits {dependency}")

    def retag(self) -> None:
        """Tag every crate's current version again at HEAD, as if it were released here."""
        for name, _ in CRATES.values():
            self.git("tag", "-f", "-a", f"{name}-v{self.version(name)}", "-m", "release")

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

- *(query)* a sort keeps its default ([#520](https://github.com/alias2k/flusso/issues/520))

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
            self.assertIn("gh workflow run release-line.yml --ref release/0.19", text)
            self.assertIn("releases `cli-v0.19.1`, `query-v0.19.1` behind one approval", text)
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


class WhatCounts(unittest.TestCase):
    """What a commit must change to move a group: what the crate publishes, or what the binaries ship."""

    def bumped(self, line: Line) -> dict[str, str]:
        return {item.group: str(item.version) for item in line.bump()}

    def test_a_file_the_manifest_excludes_bumps_nothing(self) -> None:
        with Line() as line:
            manifest = line.root / "sdk/query/Cargo.toml"
            manifest.write_text(manifest.read_text().replace('version = "0.19.0"\n', 'version = "0.19.0"\nexclude = ["tests/fixtures"]\n', 1))
            line.git("commit", "-qam", "chore: exclude the fixtures")
            line.git("tag", "-f", "-a", "flusso-query-v0.19.0", "-m", "release")
            line.git("tag", "-f", "-a", "flusso-query-derive-v0.19.0", "-m", "release")
            line.commit("sdk/query/tests/fixtures/tls/cert.pem", "test(query): a new certificate")

            self.assertEqual(self.bumped(line), {})

    def test_with_an_include_list_only_the_files_it_names_count(self) -> None:
        with Line() as line:
            manifest = line.root / "apps/cli/Cargo.toml"
            manifest.write_text(manifest.read_text().replace('version = "0.19.0"\n', 'version = "0.19.0"\ninclude = ["src/**", "Cargo.toml"]\n', 1))
            line.git("commit", "-qam", "chore: include")
            for name in ("flusso-cli",):
                line.git("tag", "-f", "-a", f"{name}-v0.19.0", "-m", "release")
            line.commit("apps/cli/notes.md", "docs(cli): notes outside the package")
            self.assertEqual(self.bumped(line), {})

            line.commit("apps/cli/src/main.rs", "fix(cli): a flag")
            self.assertEqual(self.bumped(line), {"cli": "0.19.1"})

    def test_a_document_the_package_carries_counts(self) -> None:
        with Line() as line:
            line.commit("apps/cli/ADOPTIONS.md", "fix(cli): adopt flusso-kernel 0.19.1 (a fix)")

            self.assertEqual(self.bumped(line), {"cli": "0.19.1"})

    def test_a_workspace_dependency_reaches_exactly_the_crates_inheriting_it(self) -> None:
        with Line() as line:
            line.inherit("sdk/query-derive/Cargo.toml", "dependencies", "serde")
            line.inherit("apps/cli/Cargo.toml", "dev-dependencies", "serde")
            line.set_root('[workspace.dependencies]\nserde = "1.0.200"\n')
            line.retag()
            line.set_root('[workspace.dependencies]\nserde = "1.0.228"\n', "chore(deps): bump serde")

            self.assertEqual(self.bumped(line), {"query": "0.19.1"})
            self.assertIn("- *(deps)* bump serde", line.changelog("sdk/query-derive"))

    def test_a_workspace_package_key_reaches_the_crates_inheriting_it(self) -> None:
        with Line() as line:
            manifest = line.root / "libs/kernel/Cargo.toml"
            manifest.write_text(manifest.read_text().replace("[package]\n", "[package]\nrust-version.workspace = true\n", 1))
            line.set_root('[workspace.package]\nrust-version = "1.85"\n')
            line.retag()
            line.set_root('[workspace.package]\nrust-version = "1.88"\n', "chore: raise the minimum Rust")

            self.assertEqual(self.bumped(line), {"libs": "0.19.1"})

    def test_a_release_profile_counts_for_the_binary(self) -> None:
        with Line() as line:
            line.set_root('[profile.release]\nlto = "thin"\n', "perf: thin LTO")

            self.assertEqual(self.bumped(line), {"cli": "0.19.1"})

    def test_an_external_package_in_the_lock_counts_for_the_binary_and_a_member_version_does_not(self) -> None:
        with Line() as line:
            cli = line.root / "apps/cli/Cargo.toml"
            cli.write_text(cli.read_text() + '\n[dependencies]\nopenssl = "0.10"\n')
            lock = line.root / "Cargo.lock"
            lock.write_text(lock.read_text().replace('name = "flusso-cli"\nversion = "0.19.0"\n',
                                                     'name = "flusso-cli"\nversion = "0.19.0"\ndependencies = ["openssl"]\n')
                            + '\n[[package]]\nname = "openssl"\nversion = "0.10.70"\n'
                            'source = "registry+https://github.com/rust-lang/crates.io-index"\n')
            line.git("commit", "-qam", "chore: lock")
            line.retag()
            lock.write_text(lock.read_text().replace('name = "flusso-kernel"\nversion = "0.19.0"', 'name = "flusso-kernel"\nversion = "0.19.9"'))
            line.git("commit", "-qam", "chore: a member version only")
            self.assertEqual(self.bumped(line), {})

            lock.write_text(lock.read_text().replace('version = "0.10.70"', 'version = "0.10.72"'))
            line.git("commit", "-qam", "fix(deps): openssl 0.10.72 for an advisory")
            self.assertEqual(self.bumped(line), {"cli": "0.19.1"})
            self.assertIn("openssl 0.10.72 for an advisory", line.changelog("apps/cli"))

    def test_a_lock_change_only_another_shipped_program_reaches_counts(self) -> None:
        for name in ("flusso-design", "flusso-dashboard"):
            with self.subTest(program=name), Line() as line:
                program = line.root / "apps/program"
                program.mkdir()
                (program / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "0.19.0"\npublish = false\n\n[dependencies]\nopen = "5"\n')
                root = line.root / "Cargo.toml"
                root.write_text(root.read_text().replace('"apps/cli"', '"apps/cli", "apps/program"'))
                lock = line.root / "Cargo.lock"
                lock.write_text(lock.read_text() + f'\n[[package]]\nname = "{name}"\nversion = "0.19.0"\n'
                                'dependencies = ["open"]\n'
                                f'\n[[package]]\nname = "open"\nversion = "5.0.0"\nsource = "{REGISTRY}"\n')
                line.git("add", "-A")
                line.git("commit", "-qm", "chore: another program")
                line.retag()
                lock.write_text(lock.read_text().replace('version = "5.0.0"', 'version = "5.0.1"'))
                line.git("commit", "-qam", "fix(deps): open 5.0.1 for an advisory")

                self.assertEqual(self.bumped(line), {"cli": "0.19.1"})

    def test_a_lock_change_the_binary_never_reaches_moves_nothing(self) -> None:
        with Line() as line:
            lock = line.root / "Cargo.lock"
            lock.write_text(lock.read_text() + '\n[[package]]\nname = "pulldown-cmark"\nversion = "0.13.0"\n'
                            'source = "registry+https://github.com/rust-lang/crates.io-index"\n')
            line.git("commit", "-qam", "test: a manual guard's parser")

            self.assertEqual(self.bumped(line), {})

    def test_a_dependency_of_a_reached_package_counts(self) -> None:
        with Line() as line:
            cli = line.root / "apps/cli/Cargo.toml"
            cli.write_text(cli.read_text() + '\n[dependencies]\nreqwest = "0.13"\n')
            lock = line.root / "Cargo.lock"
            lock.write_text(lock.read_text().replace('name = "flusso-cli"\nversion = "0.19.0"\n',
                                                     'name = "flusso-cli"\nversion = "0.19.0"\ndependencies = ["reqwest"]\n')
                            + f'\n[[package]]\nname = "reqwest"\nversion = "0.13.0"\nsource = "{REGISTRY}"\n'
                            'dependencies = ["rustls 0.23.1"]\n'
                            f'\n[[package]]\nname = "rustls"\nversion = "0.23.1"\nsource = "{REGISTRY}"\n')
            line.git("commit", "-qam", "chore: lock")
            line.retag()
            lock.write_text(lock.read_text().replace('"rustls 0.23.1"', '"rustls 0.23.2"').replace(
                'name = "rustls"\nversion = "0.23.1"', 'name = "rustls"\nversion = "0.23.2"'))
            line.git("commit", "-qam", "fix(deps): rustls 0.23.2")

            self.assertEqual(self.bumped(line), {"cli": "0.19.1"})

    def test_what_builds_the_binaries_counts_for_the_cli(self) -> None:
        for path in ("Dockerfile", "dist-workspace.toml", ".cargo/config.toml", ".dockerignore"):
            with self.subTest(path=path), Line() as line:
                line.commit(path, "chore: how the binary is built")

                self.assertEqual(self.bumped(line), {"cli": "0.19.1"})

    def test_a_release_workflow_counts_for_nothing(self) -> None:
        with Line() as line:
            line.commit(".github/workflows/release.yml", "ci: a runner")

            self.assertEqual(self.bumped(line), {})

    def test_a_test_only_change_is_a_patch_of_its_crate(self) -> None:
        with Line() as line:
            line.commit("sdk/query/tests/sort.rs", "test(query): a sort case")

            self.assertEqual(self.bumped(line), {"query": "0.19.1"})

    def test_the_toolchain_counts_for_the_binary(self) -> None:
        with Line() as line:
            line.commit("rust-toolchain.toml", "chore: a newer toolchain")

            self.assertEqual(self.bumped(line), {"cli": "0.19.1"})


class TakenVersions(unittest.TestCase):
    """A release that stopped half-way made its version from one commit; later changes are the next patch."""

    def test_a_group_tag_whose_publish_failed_moves_the_next_bump_to_the_next_patch(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): the first fix")
            line.merge_bump()
            made = line.head()
            line.git("tag", "-a", "query-v0.19.1", "-m", "button", made)
            line.commit("sdk/query/lib.rs", "fix(query): the code the publish needed")

            [found] = line.bump()

            self.assertEqual((found.group, str(found.version)), ("query", "0.19.2"))
            self.assertEqual(found.taken, [bump.Taken(rg.Version.parse("0.19.1"), made, [])])
            text = line.changelog("sdk/query")
            v2 = text[text.index("## [0.19.2]"):text.index("## [0.19.1]")]
            self.assertIn("the code the publish needed", v2)
            self.assertIn("the first fix", v2, "0.19.1 never shipped: its change is listed again")
            self.assertIn("compare/flusso-query-v0.19.0...flusso-query-v0.19.2", v2)
            self.assertIn("query 0.19.1 was used up with nothing published", bump.body(line.branch, [found], REPO_URL))

    def test_a_crate_that_shipped_the_taken_version_lists_only_what_came_after(self) -> None:
        with Line() as line:
            line.commit("sdk/query-derive/lib.rs", "fix(derive): the first derive fix")
            line.commit("sdk/query/lib.rs", "fix(query): the first query fix")
            line.merge_bump()
            made = line.head()
            line.commit("sdk/query-derive/lib.rs", "fix(derive): a later derive fix")

            [found] = line.bump(published=lambda name, version: (name, version) == ("flusso-query-derive", "0.19.1"),
                                commit_of=lambda *_: made)

            self.assertEqual(found.taken, [bump.Taken(rg.Version.parse("0.19.1"), made, ["flusso-query-derive"])])
            derive = line.changelog("sdk/query-derive")
            derive = derive[derive.index("## [0.19.2]"):derive.index("## [0.19.1]")]
            self.assertIn("a later derive fix", derive)
            self.assertNotIn("the first derive fix", derive)
            self.assertIn("compare/flusso-query-derive-v0.19.1...flusso-query-derive-v0.19.2", derive)
            query = line.changelog("sdk/query")
            query = query[query.index("## [0.19.2]"):query.index("## [0.19.1]")]
            self.assertIn("the first query fix", query, "flusso-query never shipped 0.19.1")
            self.assertIn("compare/flusso-query-v0.19.0...flusso-query-v0.19.2", query)
            self.assertIn("flusso-query-derive shipped it; flusso-query did not", bump.body(line.branch, [found], REPO_URL))

    def test_the_stuck_line_releases_again_through_the_next_patch(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): the first fix")
            line.merge_bump()
            line.git("tag", "-a", "query-v0.19.1", "-m", "button", line.head())
            line.commit("sdk/query/lib.rs", "fix(query): the code the publish needed")
            line.git("update-ref", "refs/remotes/origin/release/0.19", "HEAD")
            metadata = {"packages": []}

            with self.assertRaisesRegex(rg.Refused, "re-run the failed jobs of the run that started it.*next patch"):
                rg.check_tag(line.root, "query-v0.19.1", line.head(), RULES, PASSED, metadata,
                             published=lambda *_: False, available=lambda *_: True, commit_of=lambda *_: None)
            line.merge_bump()
            line.git("update-ref", "refs/remotes/origin/release/0.19", "HEAD")

            self.assertEqual(rg.check_tag(line.root, "query-v0.19.2", line.head(), RULES, PASSED, metadata,
                                          published=lambda *_: False, available=lambda *_: True,
                                          commit_of=lambda *_: None), ("query", rg.Version.parse("0.19.2")))
            on_registry = lambda _, version: version == "0.19.0"  # noqa: E731
            self.assertEqual([(g, str(v)) for g, v in rg.pending(line.root, metadata, published=on_registry)],
                             [("query", "0.19.2")])

    def test_a_crate_on_crates_io_takes_the_version_from_the_commit_it_names(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): the first fix")
            line.merge_bump()
            made = line.head()
            line.commit("sdk/query/lib.rs", "fix(query): a second fix")

            [found] = line.bump(published=lambda name, version: (name, version) == ("flusso-query-derive", "0.19.1"),
                                commit_of=lambda *_: made)

            self.assertEqual(str(found.version), "0.19.2")
            self.assertEqual(found.taken, [bump.Taken(rg.Version.parse("0.19.1"), made, ["flusso-query-derive"])])

    def test_a_taken_version_with_nothing_new_since_is_left_for_the_press_to_finish(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            line.merge_bump()
            line.git("tag", "-a", "query-v0.19.1", "-m", "button", line.head())
            line.commit("docs/page.md", "docs: nothing a package holds")

            self.assertEqual(line.bump(), [])

    def test_a_fix_pushed_after_the_bump_merged_and_before_any_tag_joins_the_version(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): the first fix")
            line.merge_bump()
            line.commit("sdk/query/lib.rs", "fix(query): pushed before the press")

            [found] = line.bump()

            self.assertEqual(str(found.version), "0.19.1")
            v1 = line.changelog("sdk/query").split("## [0.19.0]")[0]
            self.assertIn("the first fix", v1)
            self.assertIn("pushed before the press", v1)


class FirstVersionOfALine(unittest.TestCase):
    """A freshly cut line holds X.Y.0, published nowhere: its bump writes the changelogs and moves no version."""

    def cut(self) -> Line:
        line = Line(branch="main")
        line.commit("sdk/query/lib.rs", "fix(query): on the previous line already")
        line.git("update-ref", "refs/remotes/origin/release/0.19", "HEAD")
        rg.next_minor(line.root, rg.Version.parse("0.20.0"))
        line.git("commit", "-qam", "chore: main is 0.20")
        line.commit("sdk/query/lib.rs", "feat(query): a new handle")
        line.commit("libs/kernel/lib.rs", "fix(kernel): after the cut")
        line.git("switch", "-q", "-c", "release/0.20")
        line.branch = "release/0.20"
        return line

    def test_every_group_gets_its_x_y_0_section_and_no_version_moves(self) -> None:
        with self.cut() as line:
            bumps = line.bump()

            self.assertEqual({b.group: str(b.version) for b in bumps}, {"libs": "0.20.0", "cli": "0.20.0", "query": "0.20.0"})
            self.assertEqual(line.version("flusso-query"), "0.20.0")
            changed = line.git("status", "--porcelain").split()
            self.assertTrue(all(path.endswith("CHANGELOG.md") or path == "M" for path in changed), changed)
            query = line.changelog("sdk/query")
            self.assertIn("## [0.20.0]", query)
            self.assertIn("a new handle", query)
            self.assertNotIn("on the previous line already", query)
            self.assertNotIn("main is 0.20", query)
            self.assertIn("after the cut", line.changelog("libs/kernel"))
            self.assertIn("released with the cli group; no change of its own", line.changelog("apps/cli"))

    def test_a_new_minor_flags_no_feature_or_breaking_change(self) -> None:
        with self.cut() as line:
            text = bump.body(line.branch, line.bump(), REPO_URL)

        self.assertNotIn("[!NOTE]", text)
        self.assertNotIn("[!WARNING]", text)

    def test_the_release_notes_are_that_section(self) -> None:
        with self.cut() as line:
            line.merge_bump()

            notes = rg.changelog_section(line.root, rg.crates(line.root)["flusso-query"], "0.20.0")

            self.assertIn("a new handle", notes)


class CheckBump(unittest.TestCase):
    """The button merges a bump only when it is exactly what the bump script writes on the line's tip."""

    def pr(self, line: Line, date: str = "2026-12-01") -> tuple[str, str]:
        tip = line.head()
        line.git("switch", "-q", "-c", "release-bump/0.19")
        line.merge_bump(date, published=lambda *_: False)
        head = line.head()
        line.git("switch", "-q", "release/0.19")
        return head, tip

    def check(self, line: Line, head: str, tip: str) -> None:
        rg.check_bump(line.root, "release/0.19", head, tip, published=lambda *_: False, commit_of=lambda *_: None)

    def test_the_apps_bump_on_the_tip_passes(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            head, tip = self.pr(line, "2026-11-28")

            self.check(line, head, tip)

    def test_a_bump_carrying_anything_more_is_refused(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            head, tip = self.pr(line)
            line.git("switch", "-q", "release-bump/0.19")
            (line.root / "sdk/query/build.rs").write_text("fn main() { /* reads CARGO_REGISTRY_TOKEN */ }\n")
            line.git("add", "-A")
            line.git("commit", "-q", "--amend", "--no-edit")
            tampered = line.head()
            line.git("switch", "-q", "release/0.19")

            with self.assertRaisesRegex(rg.Refused, "(?s)holds something else than the bump script writes.*build.rs"):
                self.check(line, tampered, tip)

    def test_a_second_commit_on_the_bump_is_refused(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            head, tip = self.pr(line)
            line.git("switch", "-q", "release-bump/0.19")
            line.commit("sdk/query/build.rs", "chore: one more")
            two = line.head()
            line.git("switch", "-q", "release/0.19")

            with self.assertRaisesRegex(rg.Refused, "is not one commit on the line's tip"):
                self.check(line, two, tip)

    def test_a_bump_made_before_the_line_moved_is_refused(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            head, _ = self.pr(line)
            line.commit("sdk/query/lib.rs", "fix(query): pushed since")

            with self.assertRaisesRegex(rg.Refused, "is not one commit on the line's tip.*release-pr.yml rebuilds it"):
                self.check(line, head, line.head())

    def test_a_bump_without_its_trailer_is_refused(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix")
            tip = line.head()
            line.git("switch", "-q", "-c", "release-bump/0.19")
            line.bump()
            line.git("commit", "-qam", "chore(release): query 0.19.1")
            head = line.head()

            with self.assertRaisesRegex(rg.Refused, "carries no `Bump-Date:` trailer"):
                self.check(line, head, tip)


    def test_a_bump_whose_message_is_not_the_scripts_is_refused(self) -> None:
        for message in (["chore(release): query 0.19.1 and more"],
                        ["chore(release): query 0.19.1", "Bump-Date: 2026-12-01\nSigned-off-by: someone"]):
            with Line() as line:
                line.commit("sdk/query/lib.rs", "fix(query): a fix")
                tip = line.head()
                line.git("switch", "-q", "-c", "release-bump/0.19")
                line.bump(published=lambda *_: False)
                line.git("add", "-A")
                line.git("commit", "-q", *[part for text in message for part in ("-m", text)],
                         *([] if len(message) > 1 else ["-m", "Bump-Date: 2026-12-01"]))
                head = line.head()

                with self.assertRaisesRegex(rg.Refused, "message is not the one release-pr.yml writes"):
                    self.check(line, head, tip)


class NoBumpOwed(unittest.TestCase):
    """With no bump pull request open, the button ends green only when the line owes none."""

    def test_a_line_with_nothing_to_bump_passes(self) -> None:
        with Line() as line:
            line.commit("docs/page.md", "docs: nothing a package holds")
            rg.no_bump_owed(line.root, "release/0.19", line.head(), published=lambda *_: False, commit_of=lambda *_: None)

    def test_a_line_whose_bump_never_came_is_refused_naming_the_run(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "fix(query): a fix nobody proposed to release")
            with self.assertRaisesRegex(rg.Refused, r"(?s)no bump pull request is open.*query 0.19.1.*"
                                                    r"release-pr.yml did not run or failed.*runs/7"):
                rg.no_bump_owed(line.root, "release/0.19", line.head(), "https://github.com/o/r/actions/runs/7",
                                published=lambda *_: False, commit_of=lambda *_: None)


class PullRequestLinks(unittest.TestCase):
    def test_a_number_that_names_no_merged_pull_request_links_the_issue(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "ci(query): the release process (#529)")

            line.bump()

            self.assertIn("([#529](https://github.com/alias2k/flusso/issues/529))", line.changelog("sdk/query"))

    def test_a_backport_links_its_pull_request_and_the_original(self) -> None:
        with Line() as line:
            line.git("branch", "main")
            line.git("switch", "-q", "-c", "work")
            line.commit("sdk/query/lib.rs", "fix(query): a sort keeps its default")
            original = line.git("rev-parse", "HEAD").strip()
            line.git("switch", "-q", "main")
            line.git("merge", "-q", "--no-ff", "work", "-m", "Merge pull request #520 from alias2k/fix/sort")
            line.git("update-ref", "refs/remotes/origin/main", "main")
            line.git("switch", "-q", "release/0.19")
            line.git("switch", "-q", "-c", "backport")
            line.git("cherry-pick", "-x", original)
            line.git("switch", "-q", "release/0.19")
            line.git("merge", "-q", "--no-ff", "backport", "-m", "Merge pull request #540 from alias2k/backport/sort")

            line.bump()

            self.assertIn("- *(query)* a sort keeps its default ([#540](https://github.com/alias2k/flusso/pull/540), "
                          "backport of [#520](https://github.com/alias2k/flusso/pull/520))", line.changelog("sdk/query"))


    def test_an_entry_links_the_pull_request_that_merged_it(self) -> None:
        with Line() as line:
            line.git("switch", "-q", "-c", "fix/sort")
            line.commit("sdk/query/lib.rs", "fix(query): a sort keeps its default")
            line.git("switch", "-q", "release/0.19")
            line.git("merge", "-q", "--no-ff", "fix/sort", "-m", "Merge pull request #520 from alias2k/fix/sort")
            line.commit("sdk/query/lib.rs", "fix(query): pushed straight to the line")

            line.bump()

            text = line.changelog("sdk/query")
            self.assertIn("- *(query)* a sort keeps its default ([#520](https://github.com/alias2k/flusso/pull/520))", text)
            self.assertIn("- *(query)* pushed straight to the line\n", text)

    def test_a_feat_commit_on_a_line_is_flagged(self) -> None:
        with Line() as line:
            line.commit("sdk/query/lib.rs", "feat(query): a new handle")

            text = bump.body("release/0.19", line.bump(), REPO_URL)

        self.assertIn("> [!NOTE]", text)
        self.assertIn("query / flusso-query: a new handle", text)


if __name__ == "__main__":
    unittest.main()
