"""Tests for release_groups.py, the rules the release workflows share.

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

The workspace-reading cases run over small git repositories written to a temporary directory; the
publish order runs over `fixtures/release/metadata.json`, the workspace's real `cargo metadata
--no-deps` output cut to the fields read. `cargo`, `gh` and the crates.io index are stood in for by
scripts on the PATH and a `file://` index.
"""
import io
import json
import os
import pathlib
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import release_groups as rg  # noqa: E402

METADATA = json.loads((HERE / "fixtures/release/metadata.json").read_text())
V = rg.Version.parse

CRATES = {
    "libs/kernel": ("flusso-kernel", "libs"),
    "libs/config": ("flusso-config", "libs"),
    "apps/cli": ("flusso-cli", "cli"),
    "sdk/query": ("flusso-query", "query"),
    "sdk/query-derive": ("flusso-query-derive", "query"),
}
GIT_ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"}


def run(root: pathlib.Path, *args: str) -> str:
    return subprocess.run(args, cwd=root, check=True, capture_output=True, text=True,
                          env={**os.environ, **GIT_ENV}).stdout


class Repo:
    """A git repository holding a workspace with every crate at `version`, committed on `main`."""

    def __init__(self, version: str = "0.19.1", versions: dict[str, str] | None = None) -> None:
        self.dir = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.dir.name)
        (self.root / "Cargo.toml").write_text('[workspace]\nmembers = ["libs/*", "apps/*", "sdk/*"]\n')
        groups: dict[str, list[str]] = {}
        lock = []
        for path, (name, group) in CRATES.items():
            crate_version = (versions or {}).get(name, version)
            (self.root / path).mkdir(parents=True)
            manifest = f'[package]\nname = "{name}"\nversion = "{crate_version}"\n'
            if name == "flusso-query":
                manifest += f'\n[dependencies]\nflusso-query-derive = {{ path = "../query-derive", version = "={crate_version}" }}\n'
            (self.root / path / "Cargo.toml").write_text(manifest)
            groups.setdefault(group, []).append(name)
            lock.append(f'[[package]]\nname = "{name}"\nversion = "{crate_version}"\n')
        tables = [f"[groups.{group}]\ncrates = {json.dumps(names)}\n" for group, names in groups.items()]
        (self.root / "release-groups.toml").write_text("\n".join(tables))
        (self.root / "Cargo.lock").write_text("version = 4\n\n" + "\n".join(lock))
        run(self.root, "git", "init", "-q", "-b", "main")
        run(self.root, "git", "add", "-A")
        run(self.root, "git", "commit", "-qm", "init")

    def head(self) -> str:
        return run(self.root, "git", "rev-parse", "HEAD").strip()

    def __enter__(self) -> "Repo":
        return self

    def __exit__(self, *_) -> None:
        self.dir.cleanup()


def write_script(directory: pathlib.Path, name: str, body: str) -> None:
    path = directory / name
    path.write_text("#!/usr/bin/env bash\n" + body)
    path.chmod(path.stat().st_mode | stat.S_IEXEC)


RULES = [{"type": "required_status_checks", "parameters": {"required_status_checks": [
    {"context": "clippy + tests", "integration_id": 15368},
    {"context": "manual (build + links)", "integration_id": 15368},
]}}, {"type": "pull_request", "parameters": {}}]


def check_run(name: str, conclusion: str | None, run_id: int, status: str = "completed", app: int = 15368) -> dict:
    return {"id": run_id, "name": name, "status": status, "conclusion": conclusion, "app": {"id": app}}


TAGGER = ("flusso release", "release@example.invalid")
PASSED = [check_run("clippy + tests", "success", 1), check_run("manual (build + links)", "skipped", 2)]


class Versions(unittest.TestCase):
    def test_a_pre_release_orders_before_its_release(self) -> None:
        self.assertLess(V("0.20.0-nightly"), V("0.20.0"))
        self.assertGreater(V("0.20.0-nightly"), V("0.19.9"))

    def test_a_version_orders_by_number_not_by_text(self) -> None:
        self.assertGreater(V("0.19.10"), V("0.19.9"))

    def test_text_that_is_no_version_parses_to_none(self) -> None:
        self.assertIsNone(V("0.19"))
        self.assertIsNone(V("v0.19.0"))
        self.assertIsNone(V("0.019.0"))


class GroupTags(unittest.TestCase):
    TRAINS = {"libs": [], "cli": [], "query": []}

    def test_a_group_tag_names_its_group_and_version(self) -> None:
        self.assertEqual(rg.parse_group_tag("libs-v0.19.1", self.TRAINS), ("libs", V("0.19.1")))

    def test_a_crate_tag_is_no_release(self) -> None:
        with self.assertRaisesRegex(rg.Refused, "not a group tag"):
            rg.parse_group_tag("flusso-cli-v0.19.1", self.TRAINS)

    def test_a_pre_release_tag_is_no_release(self) -> None:
        with self.assertRaisesRegex(rg.Refused, "pre-release"):
            rg.parse_group_tag("cli-v0.19.1-rc.1", self.TRAINS)

    def test_a_tag_without_a_full_version_is_refused(self) -> None:
        with self.assertRaisesRegex(rg.Refused, "names no version"):
            rg.parse_group_tag("query-v0.19", self.TRAINS)


class Latest(unittest.TestCase):
    TAGS = ["flusso-cli-v0.18.0", "flusso-cli-v0.18.1", "flusso-cli-v0.19.0", "flusso-cli-v0.20.0-nightly"]

    def test_a_patch_of_an_older_line_is_not_latest(self) -> None:
        self.assertFalse(rg.is_latest(V("0.18.2"), self.TAGS + ["flusso-cli-v0.18.2"], "flusso-cli-v"))

    def test_the_highest_version_is_latest_whatever_was_pushed_after_it(self) -> None:
        self.assertTrue(rg.is_latest(V("0.19.0"), self.TAGS + ["flusso-cli-v0.18.2"], "flusso-cli-v"))

    def test_a_pre_release_is_never_latest_nor_keeps_a_release_from_it(self) -> None:
        self.assertFalse(rg.is_latest(V("0.20.0-nightly"), self.TAGS, "flusso-cli-v"))
        self.assertTrue(rg.is_latest(V("0.19.1"), self.TAGS, "flusso-cli-v"))

    def test_another_crates_tags_do_not_count(self) -> None:
        self.assertTrue(rg.is_latest(V("0.19.0"), self.TAGS + ["flusso-query-v0.19.5"], "flusso-cli-v"))

    def test_ls_remote_output_is_read_as_tag_names(self) -> None:
        listed = "aaa\trefs/tags/flusso-cli-v0.19.0\nbbb\trefs/tags/flusso-cli-v0.19.0^{}\n"
        self.assertEqual(rg.tag_names(listed), ["flusso-cli-v0.19.0"])

    def test_the_command_prints_whether_a_version_is_latest(self) -> None:
        listed = "aaa\trefs/tags/flusso-cli-v0.19.0\n"
        result = subprocess.run([sys.executable, str(HERE / "release_groups.py"), "latest", "--prefix",
                                 "flusso-cli-v", "--version", "0.18.2"], input=listed, capture_output=True, text=True)
        self.assertEqual(result.stdout.strip(), "false")


class Manual(unittest.TestCase):
    def test_an_older_lines_patch_pushed_last_does_not_move_the_root(self) -> None:
        newest_first = ["flusso-cli-v0.18.2", "flusso-config-v0.19.0", "flusso-cli-v0.19.0", "flusso-cli-v0.18.1"]
        self.assertEqual(rg.manual_candidates(newest_first)[0], "flusso-config-v0.19.0")

    def test_inside_the_highest_line_the_newest_tag_wins_over_a_higher_patch(self) -> None:
        newest_first = ["flusso-cli-v0.19.1", "flusso-config-v0.19.3"]
        self.assertEqual(rg.manual_candidates(newest_first)[0], "flusso-cli-v0.19.1")

    def test_pre_releases_and_other_crates_are_left_out(self) -> None:
        tags = ["flusso-cli-v0.20.0-nightly", "flusso-kernel-v0.21.0", "flusso-query-v0.19.0"]
        self.assertEqual(rg.manual_candidates(tags), ["flusso-query-v0.19.0"])


class Schemas(unittest.TestCase):
    def test_the_last_tag_is_the_highest_version_whatever_its_crates_name(self) -> None:
        tags = ["flusso-config-v0.19.0", "flusso-config-v0.18.2", "flusso-schema-index-yaml-v0.15.1",
                "flusso-config-v0.16.0"]
        order = rg.schema_order(tags)
        self.assertEqual(order[-1], "flusso-config-v0.19.0")
        self.assertEqual(order[0], "flusso-schema-index-yaml-v0.15.1")

    def test_patches_ascend_inside_a_minor(self) -> None:
        tags = ["flusso-config-v0.18.10", "flusso-config-v0.18.2", "flusso-config-v0.18.9"]
        self.assertEqual(rg.schema_order(tags), ["flusso-config-v0.18.2", "flusso-config-v0.18.9", "flusso-config-v0.18.10"])


class PublishOrder(unittest.TestCase):
    def test_every_crate_comes_after_what_it_depends_on(self) -> None:
        names = ["flusso-kernel", "flusso-kernel-derive", "flusso-source", "flusso-stream", "flusso-sink",
                 "flusso-config", "flusso-source-postgres", "flusso-stream-channel", "flusso-sink-opensearch",
                 "flusso-sink-stdout", "flusso-engine", "flusso-script", "flusso-daemon"]

        order = rg.publish_order(METADATA, names)

        self.assertEqual(sorted(order), sorted(names))
        position = {name: index for index, name in enumerate(order)}
        for package in METADATA["packages"]:
            for dependency in package["dependencies"]:
                if package["name"] in position and dependency["name"] in position and dependency["req"] != "*":
                    self.assertLess(position[dependency["name"]], position[package["name"]],
                                    f"{dependency['name']} before {package['name']}")

    def test_the_kernel_derive_publishes_before_the_kernel(self) -> None:
        self.assertEqual(rg.publish_order(METADATA, ["flusso-kernel", "flusso-kernel-derive"]),
                         ["flusso-kernel-derive", "flusso-kernel"])

    def test_the_exact_pinned_derive_publishes_before_the_query_client(self) -> None:
        self.assertEqual(rg.publish_order(METADATA, ["flusso-query", "flusso-query-derive"]),
                         ["flusso-query-derive", "flusso-query"])

    def test_a_path_only_dev_dependency_orders_nothing(self) -> None:
        self.assertEqual(rg.publish_order(METADATA, ["flusso-cli", "flusso-design"]), ["flusso-design", "flusso-cli"])

    def test_a_cycle_is_refused_naming_its_crates(self) -> None:
        metadata = {"packages": [
            {"name": "a", "dependencies": [{"name": "b", "kind": None, "req": "^0.1"}]},
            {"name": "b", "dependencies": [{"name": "a", "kind": "dev", "req": "^0.1"}]},
        ]}
        with self.assertRaisesRegex(rg.Refused, "a, b form a cycle"):
            rg.publish_order(metadata, ["a", "b"])


class Checks(unittest.TestCase):
    def test_passing_and_skipped_runs_satisfy_the_required_checks(self) -> None:
        self.assertEqual(rg.failed_checks(rg.required_checks(RULES), PASSED), [])

    def test_a_missing_failed_or_running_check_is_named(self) -> None:
        runs = [check_run("clippy + tests", "failure", 1), check_run("manual (build + links)", None, 2, "in_progress")]
        failed = rg.failed_checks(rg.required_checks(RULES), runs)
        self.assertEqual(failed, ["`clippy + tests` ended failure", "`manual (build + links)` is in_progress"])
        self.assertEqual(rg.failed_checks(rg.required_checks(RULES), []),
                         ["`clippy + tests` has not run on this commit", "`manual (build + links)` has not run on this commit"])

    def test_the_newest_run_of_a_check_decides(self) -> None:
        runs = PASSED + [check_run("clippy + tests", "failure", 0)]
        self.assertEqual(rg.failed_checks(rg.required_checks(RULES), runs), [])

    def test_a_run_of_the_same_name_from_another_app_does_not_count(self) -> None:
        runs = [check_run("clippy + tests", "success", 1, app=1), PASSED[1]]
        self.assertEqual(rg.failed_checks(rg.required_checks(RULES), runs), ["`clippy + tests` has not run on this commit"])

    def test_check_runs_are_read_as_one_response_or_one_per_line(self) -> None:
        self.assertEqual(rg.read_check_runs(json.dumps({"check_runs": PASSED})), PASSED)
        self.assertEqual(rg.read_check_runs("\n".join(json.dumps(run) for run in PASSED)), PASSED)


class CheckTag(unittest.TestCase):
    """`check_tag` over a repository whose `origin/release/0.19` is its `main`."""

    def check(self, repo: Repo, tag: str, sha: str | None = None, rules=RULES, runs=PASSED,
              available=None, published=None, commit_of=None) -> tuple:
        run(repo.root, "git", "update-ref", "refs/remotes/origin/release/0.19", "HEAD")
        released(repo, "flusso-kernel", "flusso-config")
        return rg.check_tag(
            repo.root, tag, sha or repo.head(), rules, runs, METADATA,
            published=published or (lambda name, version: False),
            available=available or (lambda name, version: True),
            commit_of=commit_of or (lambda name, version: None),
        )

    def test_a_tag_on_its_line_with_its_version_and_passing_checks_releases(self) -> None:
        with Repo("0.19.1") as repo:
            self.assertEqual(self.check(repo, "query-v0.19.1"), ("query", V("0.19.1")))

    def test_a_tag_whose_line_does_not_exist_is_refused(self) -> None:
        with Repo("0.18.1") as repo:
            run(repo.root, "git", "update-ref", "refs/remotes/origin/release/0.19", "HEAD")
            with self.assertRaisesRegex(rg.Refused, "no `release/0.18` branch"):
                rg.check_tag(repo.root, "query-v0.18.1", repo.head(), RULES, PASSED, METADATA,
                             published=lambda *_: False, available=lambda *_: True)

    def test_a_commit_off_the_line_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            run(repo.root, "git", "update-ref", "refs/remotes/origin/release/0.19", "HEAD")
            run(repo.root, "git", "commit", "-q", "--allow-empty", "-m", "on main only")
            with self.assertRaisesRegex(rg.Refused, "not on `release/0.19`"):
                rg.check_tag(repo.root, "query-v0.19.1", repo.head(), RULES, PASSED, METADATA,
                             published=lambda *_: False, available=lambda *_: True)

    def test_a_version_the_manifests_do_not_hold_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            with self.assertRaisesRegex(rg.Refused, "the query group holds flusso-query 0.19.1"):
                self.check(repo, "query-v0.19.2")

    def test_a_line_without_required_checks_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            with self.assertRaisesRegex(rg.Refused, "no required status checks"):
                self.check(repo, "query-v0.19.1", rules=[])

    def test_a_failed_required_check_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            with self.assertRaisesRegex(rg.Refused, "`clippy \\+ tests` ended failure"):
                self.check(repo, "query-v0.19.1", runs=[check_run("clippy + tests", "failure", 1), PASSED[1]])

    def test_broken_version_rules_are_refused(self) -> None:
        with Repo("0.19.1", {"flusso-kernel": "0.19.1", "flusso-config": "0.19.2"}) as repo:
            with self.assertRaisesRegex(rg.Refused, "the version rules fail"):
                self.check(repo, "query-v0.19.1")

    def test_a_dependency_of_another_group_not_on_crates_io_is_refused(self) -> None:
        with Repo("0.19.1", {"flusso-kernel": "0.19.2", "flusso-config": "0.19.2"}) as repo:
            with self.assertRaisesRegex(rg.Refused, "flusso-config 0.19.2 \\(`libs-v0.19.2`\\)"):
                self.check(repo, "query-v0.19.1", available=lambda name, version: name != "flusso-config")

    def test_a_dependency_group_with_a_change_no_release_holds_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            released(repo, "flusso-kernel", "flusso-config")
            (repo.root / "libs/config/lib.rs").write_text("fixed")
            run(repo.root, "git", "add", "-A")
            run(repo.root, "git", "commit", "-qm", "fix(config): a fix after the libs release")

            with self.assertRaisesRegex(rg.Refused, "libs \\(flusso-config has 1 change\\(s\\) since flusso-config-v0.19.1, "
                                                    "newest [0-9a-f]{12} \"fix\\(config\\): a fix after the libs release\""):
                self.check(repo, "query-v0.19.1")

    def test_a_dependency_group_changed_only_where_no_package_reaches_passes(self) -> None:
        with Repo("0.19.1") as repo:
            released(repo, "flusso-kernel", "flusso-config")
            (repo.root / "libs/config/CHANGELOG.md").write_text("notes")
            (repo.root / "docs.md").write_text("docs")
            run(repo.root, "git", "add", "-A")
            run(repo.root, "git", "commit", "-qm", "docs: outside every package")

            self.assertEqual(self.check(repo, "query-v0.19.1"), ("query", V("0.19.1")))

    def test_a_group_depending_on_none_is_never_held_back(self) -> None:
        with Repo("0.19.1") as repo:
            self.assertEqual(rg.dependency_groups(METADATA, rg.crates(repo.root), rg.groups(repo.root), "libs"), [])
            self.assertEqual(rg.dependency_groups(METADATA, rg.crates(repo.root), rg.groups(repo.root), "query"), ["libs"])

    def test_report_mode_warns_and_still_names_the_group(self) -> None:
        with Repo("0.19.1") as repo, tempfile.TemporaryDirectory() as base:
            run(repo.root, "git", "update-ref", "refs/remotes/origin/release/0.19", "HEAD")
            files = {name: pathlib.Path(base) / name for name in ("rules", "runs", "metadata", "out")}
            files["rules"].write_text("[]")
            files["runs"].write_text("")
            files["metadata"].write_text(json.dumps(METADATA))
            result = subprocess.run(
                [sys.executable, str(HERE / "release_groups.py"), "check-tag", "--tag", "query-v0.19.1", "--sha",
                 repo.head(), "--rules", str(files["rules"]), "--check-runs", str(files["runs"]), "--metadata",
                 str(files["metadata"]), "--root", str(repo.root), "--output", str(files["out"]), "--report"],
                capture_output=True, text=True,
            )

            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("::warning::the tag would be refused: `release/0.19` has no required status checks", result.stdout)
            self.assertIn("group=query\nversion=0.19.1\n", files["out"].read_text())

    def test_a_dependency_published_then_yanked_is_missing(self) -> None:
        with Repo("0.19.1") as repo:
            os.environ["RELEASE_INDEX_URL"] = self.index_with_yanked(repo.root.parent)
            try:
                self.assertFalse(rg.is_available("flusso-config", "0.19.1"))
                self.assertTrue(rg.is_published("flusso-config", "0.19.1"))
                self.assertTrue(rg.is_available("flusso-config", "0.19.0"))
            finally:
                del os.environ["RELEASE_INDEX_URL"]

    def index_with_yanked(self, base: pathlib.Path) -> str:
        index = pathlib.Path(tempfile.mkdtemp(dir=base))
        path = index / rg.index_path("flusso-config")
        path.parent.mkdir(parents=True)
        path.write_text('{"vers":"0.19.0","yanked":false}\n{"vers":"0.19.1","yanked":true}\n')
        return index.as_uri()

    def test_a_crate_published_from_another_commit_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            with self.assertRaisesRegex(rg.Refused, "flusso-query 0.19.1 is on crates.io from 0123456789ab.*never moved"):
                self.check(repo, "query-v0.19.1", published=lambda name, version: name == "flusso-query",
                           commit_of=lambda name, version: "0123456789abcdef")

    def test_a_crate_published_with_no_commit_recorded_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            with self.assertRaisesRegex(rg.Refused, "from an unknown commit"):
                self.check(repo, "query-v0.19.1", published=lambda *_: True)

    def test_a_partial_publish_from_the_same_commit_passes_on_a_re_run(self) -> None:
        with Repo("0.19.1") as repo:
            head = repo.head()
            found = self.check(repo, "query-v0.19.1", published=lambda name, version: name == "flusso-query-derive",
                               commit_of=lambda name, version: head)

        self.assertEqual(found, ("query", V("0.19.1")))

    def test_a_crate_tag_at_another_commit_is_refused(self) -> None:
        with Repo("0.19.1") as repo:
            run(repo.root, "git", "tag", "flusso-query-v0.19.1")
            run(repo.root, "git", "commit", "-q", "--allow-empty", "-m", "a fix after the first try")
            with self.assertRaisesRegex(rg.Refused, "`flusso-query-v0.19.1` is at"):
                self.check(repo, "query-v0.19.1")


class Binaries(unittest.TestCase):
    PLAN = {"ci": {"github": {"artifacts_matrix": {"include": [
        {"targets": ["aarch64-apple-darwin"]}, {"targets": ["x86_64-unknown-linux-gnu"]},
        {"targets": ["x86_64-pc-windows-msvc"]},
    ]}}}}

    def test_every_planned_target_needs_its_archive(self) -> None:
        assets = ["flusso-cli-aarch64-apple-darwin.tar.xz", "flusso-cli-x86_64-unknown-linux-gnu.tar.xz",
                  "flusso-cli-x86_64-pc-windows-msvc.zip", "flusso-cli-installer.sh", "sha256.sum"]

        self.assertEqual(rg.missing_binaries(self.PLAN, assets), [])

    def test_a_missing_leg_is_named_even_beside_other_assets(self) -> None:
        assets = ["flusso-cli-x86_64-unknown-linux-gnu.tar.xz", "flusso-cli-installer.sh",
                  "flusso-cli-aarch64-apple-darwin.tar.xz.sha256"]

        self.assertEqual(rg.missing_binaries(self.PLAN, assets), ["aarch64-apple-darwin", "x86_64-pc-windows-msvc"])

    def test_the_command_fails_naming_the_missing_targets(self) -> None:
        with tempfile.TemporaryDirectory() as base:
            plan = pathlib.Path(base) / "plan.json"
            plan.write_text(json.dumps(self.PLAN))
            result = subprocess.run([sys.executable, str(HERE / "release_groups.py"), "binaries-check", "--plan", str(plan)],
                                    input="flusso-cli-x86_64-unknown-linux-gnu.tar.xz\n", capture_output=True, text=True)

        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::the release holds no archive for aarch64-apple-darwin, x86_64-pc-windows-msvc", result.stdout)


class Errors(unittest.TestCase):
    def test_a_network_failure_is_an_error_line_not_a_traceback(self) -> None:
        with Repo("0.19.1") as repo, tempfile.TemporaryDirectory() as base:
            metadata = pathlib.Path(base) / "metadata.json"
            metadata.write_text(json.dumps(METADATA))
            env = {**os.environ, "RELEASE_INDEX_URL": "http://127.0.0.1:9"}
            result = subprocess.run([sys.executable, str(HERE / "release_groups.py"), "publish", "--group", "query",
                                     "--metadata", str(metadata), "--root", str(repo.root), "--dry-run"],
                                    capture_output=True, text=True, env=env)

        self.assertEqual(result.returncode, 1)
        self.assertIn("::error::publish failed:", result.stdout)
        self.assertNotIn("Traceback", result.stderr)


class Registry(unittest.TestCase):
    """The registry reads, over a `file://` copy of the index and of the download host."""

    def test_the_commit_a_crate_was_packaged_from_is_read_from_its_vcs_info(self) -> None:
        with tempfile.TemporaryDirectory() as base:
            crate = pathlib.Path(base) / "flusso-query" / "flusso-query-0.19.1.crate"
            crate.parent.mkdir()
            write_crate(crate, "flusso-query-0.19.1/.cargo_vcs_info.json", b'{"git": {"sha1": "abc123"}}')
            missing = pathlib.Path(base) / "flusso-cli" / "flusso-cli-0.19.1.crate"
            missing.parent.mkdir()
            write_crate(missing, "flusso-cli-0.19.1/Cargo.toml", b"")
            os.environ["RELEASE_DOWNLOAD_URL"] = pathlib.Path(base).as_uri()
            try:
                self.assertEqual(rg.published_commit("flusso-query", "0.19.1"), "abc123")
                self.assertIsNone(rg.published_commit("flusso-cli", "0.19.1"))
                self.assertIsNone(rg.published_commit("flusso-query", "0.19.9"))
            finally:
                del os.environ["RELEASE_DOWNLOAD_URL"]


def released(repo: "Repo", *names: str) -> None:
    """Tag each crate at its version at HEAD, as publish.yml does after a release."""
    for name in names:
        version = rg.crates(repo.root)[name].version
        if not run(repo.root, "git", "tag", "--list", f"{name}-v{version}").strip():
            run(repo.root, "git", "tag", "-a", f"{name}-v{version}", "-m", "release")


def write_crate(path: pathlib.Path, member: str, content: bytes) -> None:
    with tarfile.open(path, "w:gz") as archive:
        info = tarfile.TarInfo(member)
        info.size = len(content)
        archive.addfile(info, io.BytesIO(content))


class Publishing(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.bin = pathlib.Path(self.tmp.name) / "bin"
        self.bin.mkdir()
        self.log = pathlib.Path(self.tmp.name) / "log"
        write_script(self.bin, "cargo", f'echo "cargo $*" >> "{self.log}"\n')
        self.index = pathlib.Path(self.tmp.name) / "index"
        path = self.index / rg.index_path("flusso-query-derive")
        path.parent.mkdir(parents=True)
        path.write_text('{"name":"flusso-query-derive","vers":"0.19.0"}\n{"name":"flusso-query-derive","vers":"0.19.1"}\n')
        self.env = {"PATH": f"{self.bin}{os.pathsep}{os.environ['PATH']}", "RELEASE_INDEX_URL": self.index.as_uri()}
        self.saved = {key: os.environ.get(key) for key in self.env}
        os.environ.update(self.env)

    def tearDown(self) -> None:
        for key, value in self.saved.items():
            if value is None:
                os.environ.pop(key, None)
            else:
                os.environ[key] = value
        self.tmp.cleanup()

    def test_the_index_path_follows_crates_io_layout(self) -> None:
        self.assertEqual(rg.index_path("flusso-cli"), "fl/us/flusso-cli")
        self.assertEqual(rg.index_path("abc"), "3/a/abc")
        self.assertEqual(rg.index_path("ab"), "2/ab")

    def test_a_version_is_published_only_when_the_index_lists_it(self) -> None:
        self.assertTrue(rg.is_published("flusso-query-derive", "0.19.1"))
        self.assertFalse(rg.is_published("flusso-query-derive", "0.19.2"))
        self.assertFalse(rg.is_published("flusso-query", "0.19.1"))

    def test_a_published_crate_is_skipped_and_the_rest_publish_in_order(self) -> None:
        with Repo("0.19.1") as repo:
            ran = rg.publish(repo.root, "query", METADATA, dry_run=False)

        self.assertEqual(ran, ["cargo", "publish", "-p", "flusso-query"])
        self.assertEqual(self.log.read_text(), "cargo publish -p flusso-query\n")

    def test_a_dry_run_runs_one_cargo_publish_dry_run_for_the_whole_group(self) -> None:
        with Repo("0.19.2") as repo:
            ran = rg.publish(repo.root, "query", METADATA, dry_run=True)

        self.assertEqual(ran, ["cargo", "publish", "--dry-run", "-p", "flusso-query-derive", "-p", "flusso-query"])
        self.assertEqual(self.log.read_text(), "cargo publish --dry-run -p flusso-query-derive -p flusso-query\n")

    def test_a_group_wholly_published_runs_nothing(self) -> None:
        with Repo("0.19.1") as repo:
            ran = rg.publish(repo.root, "query", METADATA, dry_run=False, published=lambda *_: True)

        self.assertEqual(ran, [])
        self.assertFalse(self.log.exists())


class TagAndRelease(unittest.TestCase):
    """Per-crate tags pushed to a bare remote, releases through a stand-in `gh` that logs its calls."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        base = pathlib.Path(self.tmp.name)
        self.remote = base / "remote.git"
        subprocess.run(["git", "init", "-q", "--bare", str(self.remote)], check=True)
        self.bin = base / "bin"
        self.bin.mkdir()
        self.log = base / "gh.log"
        self.existing = base / "existing"
        self.existing.write_text("")
        write_script(self.bin, "gh", f"""
if [ "$1 $2" = "release view" ]; then grep -qx "$3" "{self.existing}"; exit $?; fi
printf '%s\\n' "$*" >> "{self.log}"
""")
        self.path = os.environ["PATH"]
        os.environ["PATH"] = f"{self.bin}{os.pathsep}{self.path}"

    def tearDown(self) -> None:
        os.environ["PATH"] = self.path
        self.tmp.cleanup()

    def repo(self, version: str) -> Repo:
        repo = Repo(version)
        run(repo.root, "git", "remote", "add", "origin", str(self.remote))
        (repo.root / "apps/cli/CHANGELOG.md").write_text(
            f"# Changelog\n\n## [Unreleased]\n\n## [{version}](link) - 2026-11-30\n\n### Fixed\n\n- a fix\n\n## [0.0.1]\n\n- old\n"
        )
        return repo

    def remote_tags(self) -> list[str]:
        return rg.tag_names(subprocess.run(["git", "ls-remote", "--tags", str(self.remote)],
                                           capture_output=True, text=True, check=True).stdout)

    def test_each_crate_is_tagged_at_the_commit_and_gets_a_release(self) -> None:
        with self.repo("0.19.1") as repo:
            rg.tag_and_release(repo.root, "query", "0.19.1", repo.head(), TAGGER)

        self.assertEqual(sorted(self.remote_tags()), ["flusso-query-derive-v0.19.1", "flusso-query-v0.19.1"])
        calls = self.log.read_text().splitlines()
        self.assertEqual(len(calls), 2)
        self.assertTrue(all("--latest=false" in call and "--verify-tag" in call for call in calls))

    def test_the_cli_release_is_a_draft_until_its_binaries_publish_it(self) -> None:
        with self.repo("0.19.1") as repo:
            rg.tag_and_release(repo.root, "cli", "0.19.1", repo.head(), TAGGER)

        [call] = self.log.read_text().splitlines()
        self.assertIn("release create flusso-cli-v0.19.1", call)
        self.assertIn("--draft", call)
        self.assertNotIn("--latest", call)

    def test_a_rerun_keeps_what_exists(self) -> None:
        with self.repo("0.19.1") as repo:
            rg.tag_and_release(repo.root, "cli", "0.19.1", repo.head(), TAGGER)
            self.existing.write_text("flusso-cli-v0.19.1\n")
            rg.tag_and_release(repo.root, "cli", "0.19.1", repo.head(), TAGGER)

        self.assertEqual(self.log.read_text().count("release create flusso-cli-v0.19.1"), 1)
        self.assertEqual(self.log.read_text().count("release create"), 1)

    def test_a_tag_at_another_commit_stops_the_run(self) -> None:
        with self.repo("0.19.1") as repo:
            rg.tag_and_release(repo.root, "cli", "0.19.1", repo.head(), TAGGER)
            run(repo.root, "git", "commit", "-q", "--allow-empty", "-m", "later")
            with self.assertRaisesRegex(rg.Refused, "at another commit"):
                rg.tag_and_release(repo.root, "cli", "0.19.1", repo.head(), TAGGER)

    def test_the_tags_are_made_by_the_tagger_given(self) -> None:
        with self.repo("0.19.1") as repo:
            rg.tag_and_release(repo.root, "query", "0.19.1", repo.head(), TAGGER)
            tagger = run(repo.root, "git", "for-each-ref", "--format=%(taggername) %(taggeremail)",
                         "refs/tags/flusso-query-v0.19.1")

        self.assertEqual(tagger.strip(), "flusso release <release@example.invalid>")

    def test_a_failed_push_says_what_git_said(self) -> None:
        with self.repo("0.19.1") as repo:
            run(repo.root, "git", "remote", "set-url", "origin", str(pathlib.Path(self.tmp.name) / "nowhere.git"))
            with self.assertRaisesRegex(rg.CommandFailed, "git ls-remote --tags origin.*nowhere.git"):
                rg.tag_and_release(repo.root, "query", "0.19.1", repo.head(), TAGGER)

    def test_the_notes_are_the_versions_changelog_section(self) -> None:
        with self.repo("0.19.1") as repo:
            crate = rg.crates(repo.root)["flusso-cli"]
            self.assertEqual(rg.changelog_section(repo.root, crate, "0.19.1"), "### Fixed\n\n- a fix\n")
            self.assertIn("No changelog entry", rg.changelog_section(repo.root, crate, "0.19.9"))


class SetVersion(unittest.TestCase):
    def test_the_manifest_the_lock_and_the_exact_pin_move_together(self) -> None:
        with Repo("0.19.0") as repo:
            changed = rg.set_version(repo.root, "flusso-query-derive", "0.19.1")
            rg.set_version(repo.root, "flusso-query", "0.19.1")

            self.assertEqual({path.name for path in changed}, {"Cargo.toml", "Cargo.lock"})
            self.assertIn('version = "=0.19.1"', (repo.root / "sdk/query/Cargo.toml").read_text())
            self.assertIn('name = "flusso-query-derive"\nversion = "0.19.1"', (repo.root / "Cargo.lock").read_text())
            self.assertEqual(rg.crates(repo.root)["flusso-query"].version, "0.19.1")
            self.assertEqual(rg.crates(repo.root)["flusso-kernel"].version, "0.19.0")

    def test_a_pre_release_version_reaches_the_binary_crate_only(self) -> None:
        with Repo("0.20.0") as repo:
            rg.set_version(repo.root, "flusso-cli", "0.20.0-nightly")

            self.assertEqual(rg.crates(repo.root)["flusso-cli"].version, "0.20.0-nightly")
            self.assertIn('name = "flusso-cli"\nversion = "0.20.0-nightly"', (repo.root / "Cargo.lock").read_text())
            self.assertEqual(rg.crates(repo.root)["flusso-config"].version, "0.20.0")


class Prerelease(unittest.TestCase):
    NONE = staticmethod(lambda tag: None)

    def test_main_builds_a_nightly_of_its_cli_version(self) -> None:
        with Repo("0.20.0") as repo:
            found = rg.prerelease(repo.root, "refs/heads/main", repo.head(), ["flusso-cli-v0.19.0-nightly"],
                                  release_of=self.NONE)

        self.assertEqual((found.channel, str(found.version), found.tag), ("nightly", "0.20.0-nightly", "flusso-cli-v0.20.0-nightly"))
        self.assertEqual(found.draft, "flusso-cli-v0.20.0-nightly-next")
        self.assertEqual(found.docker_tags, ["nightly"])
        self.assertTrue(found.build)
        self.assertEqual(found.stale, ["flusso-cli-v0.19.0-nightly"])

    def test_a_nightly_published_with_assets_from_this_commit_is_not_built_again_unless_forced(self) -> None:
        built = {"isDraft": False, "assets": [{"name": "flusso-cli-x86_64-unknown-linux-gnu.tar.xz"}]}
        with Repo("0.20.0") as repo:
            run(repo.root, "git", "tag", "flusso-cli-v0.20.0-nightly")
            tags = ["flusso-cli-v0.20.0-nightly"]

            self.assertFalse(rg.prerelease(repo.root, "refs/heads/main", repo.head(), tags, release_of=lambda tag: built).build)
            self.assertTrue(rg.prerelease(repo.root, "refs/heads/main", repo.head(), tags, True, lambda tag: built).build)
            run(repo.root, "git", "commit", "-q", "--allow-empty", "-m", "moved")
            self.assertTrue(rg.prerelease(repo.root, "refs/heads/main", repo.head(), tags, release_of=lambda tag: built).build)

    def test_a_nightly_without_assets_or_still_a_draft_is_built_again(self) -> None:
        with Repo("0.20.0") as repo:
            run(repo.root, "git", "tag", "flusso-cli-v0.20.0-nightly")
            for release in ({"isDraft": False, "assets": []}, {"isDraft": True, "assets": [{"name": "x"}]}, None):
                with self.subTest(release=release):
                    found = rg.prerelease(repo.root, "refs/heads/main", repo.head(), ["flusso-cli-v0.20.0-nightly"],
                                          release_of=lambda tag, release=release: release)
                    self.assertTrue(found.build)

    def test_a_line_builds_the_next_patch_once_its_version_is_released(self) -> None:
        with Repo("0.19.0") as repo:
            tags = ["flusso-cli-v0.19.0", "flusso-cli-v0.19.1-rc", "flusso-cli-v0.18.3-rc"]
            found = rg.prerelease(repo.root, "refs/heads/release/0.19", repo.head(), tags, release_of=self.NONE)

        self.assertEqual((str(found.version), found.tag), ("0.19.1-rc", "flusso-cli-v0.19.1-rc"))
        self.assertEqual(found.docker_tags, ["0.19-rc"])
        self.assertEqual(found.stale, [])
        self.assertTrue(found.build)

    def test_a_bumped_line_builds_its_untagged_version(self) -> None:
        with Repo("0.19.2") as repo:
            found = rg.prerelease(repo.root, "refs/heads/release/0.19", repo.head(),
                                  ["flusso-cli-v0.19.1", "flusso-cli-v0.19.1-rc"], release_of=self.NONE)

        self.assertEqual(str(found.version), "0.19.2-rc")
        self.assertEqual(found.stale, ["flusso-cli-v0.19.1-rc"])

    def test_a_line_holding_another_minor_is_refused(self) -> None:
        with Repo("0.20.0") as repo:
            with self.assertRaisesRegex(rg.Refused, "not a 0.19.x version"):
                rg.prerelease(repo.root, "refs/heads/release/0.19", repo.head(), [], release_of=self.NONE)

    def test_another_branch_builds_nothing(self) -> None:
        with Repo("0.20.0") as repo:
            with self.assertRaisesRegex(rg.Refused, "builds no pre-release"):
                rg.prerelease(repo.root, "refs/heads/feat/x", repo.head(), [], release_of=self.NONE)


if __name__ == "__main__":
    unittest.main()
