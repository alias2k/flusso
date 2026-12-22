"""Tests for change_class.py: which CI jobs a change runs (issues #402, #518).

    python3 -m unittest discover -s .github/scripts -p 'test_*.py'

Three parts: the rule over hand-written change sets (placement, the dependency graph, one case per
job on each side, versions-only manifests, mixed changes, renames, deletions); the action end to
end over throwaway repositories (the whole change of a pull request or a push, the base's copy
judging, failures running everything); and guards over this checkout that keep the rule true as
the repo moves: every tracked file is placed, and every tracked file outside a crate that a Rust
string literal or a crate's config file names is covered by `RUST_READS` (a read from anything
else, as the derive's walk up to `flusso.toml`, is listed there by hand).
"""
import functools
import importlib.util
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import textwrap
import unittest

HERE = pathlib.Path(__file__).resolve().parent
REPO = HERE.parent.parent
FIXTURES = HERE / "fixtures" / "change-class"

spec = importlib.util.spec_from_file_location("change_class", HERE / "change_class.py")
rule = importlib.util.module_from_spec(spec)
sys.modules["change_class"] = rule
spec.loader.exec_module(rule)

parts_spec = importlib.util.spec_from_file_location("test_parts_script", HERE / "test-parts.py")
parts = importlib.util.module_from_spec(parts_spec)
sys.modules["test_parts_script"] = parts
parts_spec.loader.exec_module(parts)

Change = rule.Change


def classify(*changes: Change, event: str = "pull_request", root: pathlib.Path = REPO, base: str | None = "main",
             default: str | None = "main", base_text=None):
    return rule.classify(event, list(changes), root, base, default, base_text)


# The two editor-schema suites, as the tests a changed config, schema or page selects (issue #566).
CONFIG_SUITE = ("flusso-cli", "kind(bin) & test(~schema_cmd::suite::)")
INDEX_SUITE = ("flusso-config", "binary(index_schema)")
SCHEMA_SUITES = " | ".join(f"(package({package}) & {tests})" for package, tests in (CONFIG_SUITE, INDEX_SUITE))


def m(path: str) -> Change:
    return Change("M", path)


def ran(plan) -> set[str]:
    return {job for job in rule.JOBS if plan.run(job)}


def tracked(*patterns: str) -> list[str]:
    return subprocess.run(
        ["git", "-C", str(REPO), "ls-files", "--", *patterns], check=True, capture_output=True, text=True
    ).stdout.splitlines()


@functools.cache
def workspace() -> "rule.Workspace":
    return rule.Workspace(REPO)


class Placement(unittest.TestCase):
    def place(self, path: str, modified: bool = True):
        return rule.Placer(REPO, None).place(path, modified)

    def test_what_steers_every_build_affects_everything(self) -> None:
        for path in (
            "rust-toolchain.toml",
            ".config/nextest.toml",
            ".cargo/config.toml",
            ".github/workflows/ci.yml",
            ".github/actions/pinned-rust/action.yml",
            ".github/scripts/test-parts.py",
            ".github/scripts/change_class.py",
            ".github/scripts/check-release-trains.py",
            ".github/scripts/check-ahash-seed.py",
        ):
            with self.subTest(path):
                self.assertTrue(self.place(path).everything)

    def test_a_file_in_a_crate_affects_that_crate(self) -> None:
        cases = {
            "libs/2-engine/src/ingest.rs": "flusso-engine",
            "libs/2-engine/README.md": "flusso-engine",
            "libs/0-kernel/derive/src/lib.rs": "flusso-kernel-derive",
            "libs/2-adapters/source-postgres/fuzz/fuzz_targets/pgoutput_decode.rs": "flusso-source-postgres",
            "apps/design/dist/index.html": "flusso-design",
            "apps/design/frontend/src/App.tsx": "flusso-design",
            "sdk/query-derive/tests/ui/x.stderr": "flusso-query-derive",
            "dev/query-e2e/tests/fixtures/geo/flusso.toml": "flusso-query-e2e",
        }
        for path, crate in cases.items():
            with self.subTest(path):
                self.assertIn(crate, self.place(path).crates)

    def test_a_file_a_crate_reads_from_outside_affects_it(self) -> None:
        self.assertEqual(self.place("dev/flusso.toml").crates, {"flusso-dev-search-api"})
        self.assertIn(("flusso-design", "all()"), self.place("dev/users.schema.yml").tests)
        self.assertEqual(self.place("dev/postgres/init/01_schema.sql").crates, {"flusso-bench"})
        self.assertEqual({p for p, _ in self.place("plugin/skills/flusso-query/maps.md").tests},
                         {"flusso-cli", "flusso-config", "flusso-query-manual"})

    def test_the_dashboard_frontend_is_no_part_of_its_crate(self) -> None:
        # Inside `apps/dashboard`, but the crate serves the built page from disk and never reads it.
        place = self.place("apps/dashboard/frontend/src/App.tsx")
        self.assertFalse(place.everything or place.crates or place.tests, place)
        self.assertIn("flusso-dashboard", self.place("apps/dashboard/src/proxy.rs").crates)

    def test_a_dashboard_frontend_change_runs_only_the_dashboard_job(self) -> None:
        self.assertEqual(ran(classify(m("apps/dashboard/frontend/src/model/health.ts"))), {"dashboard"})

    def test_a_website_change_runs_only_the_website_job(self) -> None:
        for path in ("website/src/links.ts", "website/package-lock.json", "website/public/site-assets/icon.svg"):
            with self.subTest(path):
                self.assertEqual(ran(classify(m(path))), {"website"})

    def test_files_no_crate_reads(self) -> None:
        for path in ("LICENSE", ".gitignore", "dev/load.sql", "Dockerfile", "justfile",
                     ".github/scripts/test_change_class.py", "scripts/tombstone-crates.sh"):
            with self.subTest(path):
                place = self.place(path)
                self.assertFalse(place.everything or place.crates or place.tests, place)

    def test_a_config_a_schema_or_a_page_is_read_by_the_editor_schema_suites_and_no_crate(self) -> None:
        # The suites take every TOML, YAML and Markdown file git lists as a candidate (issue #566).
        cases = {
            "docs/src/SUMMARY.md": {CONFIG_SUITE, INDEX_SUITE},
            "README.md": {CONFIG_SUITE, INDEX_SUITE},
            "libs/README.md": {CONFIG_SUITE, INDEX_SUITE},
            ".github/ISSUE_TEMPLATE/bug_report.md": {CONFIG_SUITE, INDEX_SUITE},
            "release-groups.toml": {CONFIG_SUITE},
            "dev/bench/scenarios/reference/flusso.toml": {CONFIG_SUITE},
            "deploy/helm/flusso/values.yaml": {INDEX_SUITE},
            "docker-compose.yml": {INDEX_SUITE},
        }
        for path, suites in cases.items():
            with self.subTest(path):
                place = self.place(path)
                self.assertFalse(place.everything, place)
                self.assertEqual(place.tests & {CONFIG_SUITE, INDEX_SUITE}, suites)
        self.assertEqual(self.place("docs/src/SUMMARY.md").crates, frozenset())
        # A fixture inside a crate runs that crate's tests and the suite that reads it.
        fixture = self.place("sdk/query-derive/tests/fixtures/users.schema.yml")
        self.assertEqual(fixture.crates, {"flusso-query-derive"})
        self.assertIn(INDEX_SUITE, fixture.tests)

    def test_an_unknown_file_is_unplaced_and_runs_everything(self) -> None:
        place = self.place("new-tool.cfg")
        self.assertTrue(place.unplaced and place.everything)
        plan = classify(m("new-tool.cfg"))
        self.assertTrue(plan.everything)
        self.assertIn("unplaced", rule.summary(plan, "test") + plan.reason)

    def test_every_tracked_file_is_placed(self) -> None:
        placer = rule.Placer(REPO, None)
        unplaced = [path for path in tracked() if placer.place(path, False).unplaced]
        self.assertEqual(unplaced, [], "place each in change_class.py: a crate, RUST_READS or NOTHING_RUST")


class PathRules(unittest.TestCase):
    """One case per `PATH_JOBS` pattern: a placed path it matches runs its job."""

    CASES = {
        ("designer", "apps/design/frontend/**"): "apps/design/frontend/src/App.tsx",
        ("designer", "apps/design/dist/**"): "apps/design/dist/index.html",
        ("designer", "packages/**"): "packages/ui/src/cn.ts",
        ("designer", "package.json"): "package.json",
        ("designer", "package-lock.json"): "package-lock.json",
        ("designer", "eslint.config.js"): "eslint.config.js",
        ("designer", ".prettierrc.json"): ".prettierrc.json",
        ("designer", ".prettierignore"): ".prettierignore",
        ("dashboard", "apps/dashboard/frontend/**"): "apps/dashboard/frontend/src/App.tsx",
        ("dashboard", "packages/**"): "packages/ui/src/cn.ts",
        ("dashboard", "package.json"): "package.json",
        ("dashboard", "package-lock.json"): "package-lock.json",
        ("dashboard", "eslint.config.js"): "eslint.config.js",
        ("dashboard", ".prettierrc.json"): ".prettierrc.json",
        ("dashboard", ".prettierignore"): ".prettierignore",
        ("website", "website/**"): "website/astro.config.ts",
        ("manual", "docs/**"): "docs/src/SUMMARY.md",
        ("manual", "**.md"): "plugin/README.md",
        ("manual", "**.rs"): "libs/0-kernel/src/lib.rs",
        ("manual", "**.toml"): "release-groups.toml",
        ("manual", "**.yml"): "dev/grafana/provisioning/datasources/prometheus.yml",
        ("manual", "**.yaml"): "deploy/helm/flusso/values.yaml",
        ("scripts", ".github/**"): ".github/dependabot.yml",
        ("scripts", "**.rs"): "libs/0-kernel/src/lib.rs",
        ("scripts", "**Cargo.toml"): "libs/0-kernel/Cargo.toml",
        ("scripts", "**Cargo.lock"): "Cargo.lock",
        ("scripts", "release-groups.toml"): "release-groups.toml",
        ("scripts", ".config/**"): ".config/nextest.toml",
        ("scripts", "rust-toolchain.toml"): "rust-toolchain.toml",
        ("scripts", "deploy/**"): "deploy/helm/flusso/values.yaml",
        ("scripts", "dev/prometheus/**"): "dev/prometheus/prometheus.yml",
        ("alerts", "deploy/helm/flusso/**"): "deploy/helm/flusso/values.yaml",
        ("alerts", "deploy/helm/flusso-dashboard/**"): "deploy/helm/flusso-dashboard/values.yaml",
        ("alerts", "dev/prometheus/**"): "dev/prometheus/rules/flusso.rules.yml",
    }

    def test_every_pattern_has_a_case(self) -> None:
        self.assertEqual(set(self.CASES), {(job, p) for job, patterns in rule.PATH_JOBS.items() for p in patterns})

    def test_each_pattern_runs_its_job(self) -> None:
        placer = rule.Placer(REPO, None)
        for (job, pattern), path in self.CASES.items():
            with self.subTest(job=job, pattern=pattern):
                self.assertTrue(rule.matches(path, pattern), path)
                self.assertIn(path, tracked(path))
                self.assertFalse(placer.place(path, True).unplaced, path)
                self.assertTrue(classify(m(path)).run(job), path)


class Graph(unittest.TestCase):
    def test_a_build_dependency_is_an_edge_of_both_closures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            files = {
                "Cargo.toml": '[workspace]\nmembers = ["libs/*"]\n',
                "libs/a/Cargo.toml": '[package]\nname = "a"\n[build-dependencies]\nb = { path = "../b" }\n',
                "libs/b/Cargo.toml": '[package]\nname = "b"\n',
                "libs/c/Cargo.toml": '[package]\nname = "c"\n[dev-dependencies]\nb = { path = "../b" }\n',
            }
            for path, text in files.items():
                (root / path).parent.mkdir(parents=True, exist_ok=True)
                (root / path).write_text(text)
            graph = rule.Workspace(root)
            self.assertEqual(graph.affected({"b"}), {"a", "b", "c"})
            self.assertEqual(graph.affected({"b"}, dev=False), {"a", "b"})

    def test_a_kernel_change_affects_every_crate_that_builds_on_it(self) -> None:
        affected = classify(m("libs/0-kernel/src/lib.rs")).affected
        self.assertEqual(set(workspace().members) - affected, {"flusso-bench", "flusso-dashboard", "flusso-schema-check", "flusso-stop-signals", "flusso-test-postgres"})

    def test_a_query_change_affects_the_query_train_and_what_reads_through_it(self) -> None:
        affected = classify(m("sdk/query/src/lib.rs")).affected
        self.assertEqual(
            affected,
            {
                "flusso-query",
                "flusso-query-derive",
                "flusso-query-e2e",
                "flusso-query-manual",
                "flusso-cli",
                "flusso-daemon",
                "flusso-dev-search-api",
            },
        )

    def test_a_sink_stdout_change_runs_no_opensearch_part_its_crates_have_no_test_in(self) -> None:
        plan = classify(m("libs/2-adapters/sink-stdout/src/lib.rs"))
        self.assertEqual(plan.affected, {"flusso-sink-stdout", "flusso-adapters", "flusso-cli", "flusso-design"})
        kept = {p["id"] for p in parts.matrix(parts.PARTS, parts.NEXTEST_TOML.read_text(), sorted(plan.affected),
                                               plan.test_filter)}
        self.assertNotIn("opensearch-2", kept)
        self.assertIn("rest", kept)

    def test_the_query_scope_keeps_every_test_the_old_read_side_scope_ran_in_a_reachable_crate(self) -> None:
        # The old READ_SIDE_SCOPE ran everything but the source-postgres, engine and sink-opensearch
        # integration binaries; those crates are not reachable from a query change.
        affected = classify(m("sdk/query/src/lib.rs"), m("dev/query-e2e/tests/map_keys.rs")).affected
        self.assertFalse(affected & {"flusso-source-postgres", "flusso-engine", "flusso-sink-opensearch"})
        for crate in ("flusso-query", "flusso-query-derive", "flusso-query-e2e"):
            self.assertIn(crate, affected)


class Jobs(unittest.TestCase):
    """One case per job: a change it checks runs it; a change it doesn't skips it."""

    CASES = {
        "test": ("libs/2-adapters/sink-stdout/src/lib.rs", "dev/load.sql"),
        "other-platforms": ("libs/2-adapters/sink-stdout/src/lib.rs", "sdk/query-derive/src/lib.rs"),
        "fuzz": ("libs/0-kernel/src/lib.rs", "sdk/query/src/lib.rs"),
        "bench": ("libs/2-script/src/lib.rs", "sdk/query/src/lib.rs"),
        "designer": ("apps/design/frontend/src/App.tsx", "apps/design/Cargo.toml"),
        "dashboard": ("apps/dashboard/frontend/src/App.tsx", "apps/design/frontend/src/App.tsx"),
        "website": ("website/src/links.ts", "package.json"),
        "manual": ("docs/src/SUMMARY.md", "apps/design/frontend/src/App.tsx"),
        "scripts": (".github/scripts/test_change_class.py", "docs/src/SUMMARY.md"),
        "alerts": ("dev/prometheus/rules/flusso.rules.yml", "libs/0-kernel/src/lib.rs"),
        "scenarios": ("libs/2-adapters/sink-stdout/src/lib.rs", "sdk/query-derive/src/lib.rs"),
    }

    def test_every_job_has_a_case(self) -> None:
        self.assertEqual(set(self.CASES), set(rule.JOBS))

    def test_each_job_runs_on_what_it_checks_and_skips_the_rest(self) -> None:
        for job, (touched, untouched) in self.CASES.items():
            with self.subTest(job):
                runs = classify(m(touched))
                self.assertTrue(runs.run(job), (touched, runs.why(job)))
                skipped = classify(m(untouched))
                self.assertFalse(skipped.run(job), (untouched, skipped.why(job)))
                self.assertEqual(skipped.why(job), "nothing it checks changed")

    def test_a_script_of_a_job_runs_that_job(self) -> None:
        self.assertEqual(ran(classify(m(".github/scripts/check-alerts.sh"))), {"alerts", "scripts"})
        self.assertIn("bench", ran(classify(m(".github/scripts/bench-compare.py"))))
        self.assertIn("scenarios", ran(classify(m(".github/scripts/bench-regression.py"))))
        self.assertIn("manual", ran(classify(m(".github/scripts/check-manual-links.sh"))))

    def test_a_manual_page_runs_the_manual_and_the_editor_schema_suites_and_nothing_else(self) -> None:
        plan = classify(m("docs/src/operate/troubleshooting.md"))
        self.assertEqual(ran(plan), {"manual", "test"})
        self.assertEqual(plan.affected, set())
        self.assertEqual(plan.test_filter, SCHEMA_SUITES)

    def test_a_page_a_test_reads_runs_that_test(self) -> None:
        plan = classify(m("docs/src/operate/upgrade-to-0-18.md"))
        self.assertEqual(plan.affected, set())
        self.assertIn("package(flusso-script) & binary(dates)", plan.test_filter)
        self.assertEqual(ran(plan), {"test", "manual"})

    def test_a_query_manual_page_runs_its_compiled_examples(self) -> None:
        for page in ("docs/src/query/paging.md", "docs/src/query/document-structs.md"):
            with self.subTest(page):
                plan = classify(m(page))
                self.assertEqual(plan.affected, set())
                self.assertIn("(package(flusso-query-manual) & all())", plan.test_filter)
                self.assertEqual(ran(plan), {"test", "manual"})
        self.assertIn("binary(boundary)", classify(m("docs/src/query/document-structs.md")).test_filter)
        self.assertNotIn("binary(boundary)", classify(m("docs/src/query/paging.md")).test_filter)

    def test_an_agent_doc_runs_its_path_check_and_no_crate(self) -> None:
        plan = classify(m(".claude/skills/coordinator/SKILL.md"))
        self.assertEqual(plan.affected, set())
        self.assertEqual(plan.test_filter, f"(package(flusso-cli) & binary(agent_docs_paths)) | {SCHEMA_SUITES}")

    def test_any_rust_change_runs_the_engines_walk_of_every_source(self) -> None:
        plan = classify(m("sdk/query/src/lib.rs"))
        self.assertIn("test(the_live_stream_is_opened_only_through_rereads_open)", plan.test_filter)
        self.assertNotIn("flusso-engine", plan.affected)

    def test_a_crates_own_tests_are_not_repeated_as_a_selection(self) -> None:
        plan = classify(m("libs/2-engine/src/ingest.rs"))
        self.assertIn("flusso-engine", plan.affected)
        self.assertNotIn("flusso-engine", plan.test_filter)

    def test_a_mixed_change_runs_what_each_file_needs(self) -> None:
        plan = classify(m("docs/src/SUMMARY.md"), m("libs/2-engine/src/ingest.rs"), m("apps/design/frontend/x.ts"))
        self.assertTrue({"test", "manual", "designer"} <= ran(plan))
        self.assertFalse(plan.run("alerts"))

    def test_the_root_lock_runs_the_test_that_reads_it(self) -> None:
        # libs/1-config/tests/line_endings.rs reads ../../flusso.lock: a CR added there must run it.
        for change in (m("flusso.lock"), Change("D", "flusso.lock")):
            with self.subTest(change):
                plan = classify(change)
                self.assertTrue(plan.run("test"))
                self.assertIn("package(flusso-config) & binary(line_endings)", plan.test_filter)

    def test_a_dev_schema_runs_the_scenarios_that_load_it(self) -> None:
        # dev/bench/scenarios/reference/flusso.toml names ../../../users.schema.yml.
        plan = classify(m("dev/users.schema.yml"), event="push")
        self.assertIn("flusso-bench", plan.affected)
        self.assertTrue(plan.run("scenarios"))

    def test_a_crates_changelog_affects_no_crate(self) -> None:
        self.assertEqual(ran(classify(m("libs/0-kernel/CHANGELOG.md"))), {"manual"})

    def test_code_wins_over_a_versions_only_bump(self) -> None:
        plan = classify(m("release-groups.toml"), m("libs/2-engine/src/ingest.rs"))
        self.assertTrue(plan.run("test"))

    def test_a_deletion_runs_the_agent_docs_check_the_manual_and_the_scripts(self) -> None:
        plan = classify(Change("D", "docs/src/operate/old.md"))
        self.assertIn("binary(agent_docs_paths)", plan.test_filter)
        self.assertEqual(ran(plan), {"test", "manual", "scripts"})

    def test_a_rename_counts_both_paths(self) -> None:
        plan = classify(Change("R", "docs/src/x.rs", "libs/2-script/src/x.rs"))
        self.assertIn("flusso-script", plan.affected)
        plan = classify(Change("R", "libs/2-script/tests/recipes/x.md", "docs/src/x.md"))
        self.assertIn("flusso-script", plan.affected)

    def test_a_copy_removes_nothing(self) -> None:
        plan = classify(Change("C", "docs/src/b.md", "docs/src/a.md"))
        self.assertEqual(plan.test_filter, SCHEMA_SUITES)
        self.assertTrue(plan.run("scripts"))  # a new file: the placement guard reads the file list

    def test_what_runs_everything(self) -> None:
        for plan in (
            classify(m("docs/src/SUMMARY.md"), event="workflow_dispatch"),
            classify(m("docs/src/SUMMARY.md"), event="schedule"),
            classify(m("docs/src/SUMMARY.md"), base="feature"),
            classify(m("docs/src/SUMMARY.md"), base=None),
            classify(),
            rule.classify("pull_request", None, REPO, "main", "main"),
            classify(m(".github/workflows/bench.yml")),
        ):
            with self.subTest(plan.reason):
                self.assertTrue(plan.everything)
                self.assertEqual(ran(plan), set(rule.JOBS))

    def test_a_push_to_the_default_branch_is_judged_like_a_pull_request(self) -> None:
        self.assertEqual(ran(classify(m("docs/src/SUMMARY.md"), event="push")), {"manual", "test"})
        self.assertEqual(ran(classify(m("dev/load.sql"), event="push")), set())


class VersionsOnly(unittest.TestCase):
    """This PR's own bump (fixtures/change-class/version-bump, trimmed from its diff)."""

    def bump(self, path: str) -> tuple[bytes, bytes]:
        return ((FIXTURES / "version-bump/base" / path).read_bytes(), (FIXTURES / "version-bump/head" / path).read_bytes())

    def test_this_prs_bump_moves_only_member_versions(self) -> None:
        members = set(workspace().members)
        for path in ("Cargo.toml", "sdk/query/Cargo.toml", "Cargo.lock"):
            with self.subTest(path):
                base, head = self.bump(path)
                self.assertNotEqual(base, head)
                self.assertTrue(rule.versions_only(path, base, head, members))

    def test_anything_beyond_member_versions_is_code(self) -> None:
        members = set(workspace().members)
        base, head = self.bump("sdk/query/Cargo.toml")
        feature = head.replace(b'optional = true }', b'optional = true, features = ["x"] }', 1)
        self.assertFalse(rule.versions_only("sdk/query/Cargo.toml", base, feature, members))
        external = head.replace(b'diesel = { version = "2.3"', b'diesel = { version = "2.4"', 1)
        self.assertNotEqual(external, head)
        self.assertFalse(rule.versions_only("sdk/query/Cargo.toml", base, external, members))
        lints = head + b"\n[lints.rust]\nunsafe_code = 'allow'\n"
        self.assertFalse(rule.versions_only("sdk/query/Cargo.toml", base, lints, members))
        base, head = self.bump("Cargo.lock")
        serde = re.sub(rb'(name = "serde"\nversion = ")[^"]+', rb"\g<1>9.9.9", head, count=1)
        self.assertNotEqual(serde, head)
        self.assertFalse(rule.versions_only("Cargo.lock", base, serde, members))
        self.assertFalse(rule.versions_only("Cargo.lock", None, head, members))
        self.assertFalse(rule.versions_only("Cargo.lock", b"not = [toml", head, members))

    def workspace_tree(self, tmp: pathlib.Path, version: str, req: str) -> None:
        files = {
            "Cargo.toml": f'[workspace]\nmembers = ["libs/a", "libs/b"]\n[workspace.dependencies]\n'
            f'a = {{ path = "libs/a", version = "{req}", package = "flusso-a" }}\n',
            "libs/a/Cargo.toml": f'[package]\nname = "flusso-a"\nversion = "{version}"\n',
            "libs/b/Cargo.toml": f'[package]\nname = "flusso-b"\nversion = "{version}"\n[dependencies]\na.workspace = true\n',
            "libs/a/src/lib.rs": "",
            "libs/b/src/lib.rs": "",
        }
        for path, text in files.items():
            (tmp / path).parent.mkdir(parents=True, exist_ok=True)
            (tmp / path).write_text(text)

    def test_a_versions_only_bump_runs_the_lock_check_and_no_crate(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            self.workspace_tree(root, "0.18.0", "0.18")
            base = {p: (root / p).read_bytes() for p in ("Cargo.toml", "libs/a/Cargo.toml", "libs/b/Cargo.toml")}
            self.workspace_tree(root, "0.19.0", "0.19")
            changes = [m(p) for p in base]
            plan = rule.classify("pull_request", changes, root, "main", "main", base.get)
            self.assertFalse(plan.everything, plan.reason)
            self.assertEqual(plan.affected, set())
            self.assertTrue(plan.lock_check)
            self.assertFalse(plan.run("test"))
            self.assertIn("lock_check=true\n", rule.outputs(plan, "test"))
            (root / "libs/b/Cargo.toml").write_text((root / "libs/b/Cargo.toml").read_text() + "serde = '1'\n")
            plan = rule.classify("pull_request", changes, root, "main", "main", base.get)
            self.assertEqual(plan.affected, {"flusso-b"})
            (root / "Cargo.toml").write_text((root / "Cargo.toml").read_text() + "[profile.dev]\nopt-level = 1\n")
            self.assertTrue(rule.classify("pull_request", changes, root, "main", "main", base.get).everything)


class NameStatus(unittest.TestCase):
    def test_every_entry_kind(self) -> None:
        raw = b"M\0a.md\0A\0b.md\0D\0c.md\0R100\0old.md\0new.md\0C075\0src.md\0copy.md\0T\0t.md\0"
        self.assertEqual(
            rule.parse_name_status(raw),
            [Change("M", "a.md"), Change("A", "b.md"), Change("D", "c.md"), Change("R", "new.md", "old.md"),
             Change("C", "copy.md", "src.md"), Change("T", "t.md")],
        )

    def test_malformed(self) -> None:
        for raw in (b"Z\0a\0", b"R100\0old\0", b"M\0"):
            with self.subTest(raw):
                with self.assertRaises(ValueError):
                    rule.parse_name_status(raw)


class Cli(unittest.TestCase):
    def run_cli(self, *args: str, changes: bytes | None = None) -> tuple[str, str]:
        with tempfile.TemporaryDirectory() as tmp:
            out, summary = pathlib.Path(tmp, "out"), pathlib.Path(tmp, "summary")
            extra = []
            if changes is not None:
                pathlib.Path(tmp, "changes").write_bytes(changes)
                extra = ["--changes", str(pathlib.Path(tmp, "changes"))]
            branches = [] if "--base-ref" in args else ["--base-ref", "main", "--default-branch", "main"]
            rule.main([*args, *branches, *extra, "--root", str(REPO), "--output", str(out), "--summary", str(summary)])
            return out.read_text(), summary.read_text()

    def test_a_skipped_job_says_what_and_why(self) -> None:
        for job, skipped in rule.SKIPPED.items():
            with self.subTest(job):
                out, summary = self.run_cli("--event", "pull_request", "--job", job, changes=b"M\0docs/src/SUMMARY.md\0")
                expected = "true" if job in ("manual", "test") else "false"
                self.assertTrue(out.endswith(f"run={expected}\n"), out)
                if expected == "false":
                    self.assertIn(f"**Skipped** (nothing it checks changed): {skipped}", summary)

    def test_the_test_jobs_outputs_and_summary(self) -> None:
        out, summary = self.run_cli("--event", "pull_request", "--job", "test", changes=b"M\0libs/2-adapters/sink-stdout/src/lib.rs\0")
        self.assertEqual(
            out,
            "packages=flusso-adapters flusso-cli flusso-design flusso-sink-stdout\n"
            "tests=(package(flusso-engine) & kind(lib) & test(the_live_stream_is_opened_only_through_rereads_open))\n"
            "archive=-p flusso-adapters -p flusso-cli -p flusso-design -p flusso-engine -p flusso-sink-stdout\n"
            "crates=true\nlock_check=false\nrun=true\n",
        )
        self.assertIn("| `libs/2-adapters/sink-stdout/src/lib.rs` | in `flusso-sink-stdout`", summary)
        self.assertIn("| fuzz | skipped |", summary)
        self.assertIn("| other-platforms | runs | affects `flusso-cli`, `flusso-design` |", summary)

    def test_a_change_only_a_test_reads_builds_that_package_and_no_lint(self) -> None:
        out, _ = self.run_cli("--event", "pull_request", "--job", "test", changes=b"M\0plugin/x.md\0")
        self.assertIn("packages=none\n", out)
        self.assertIn("archive=-p flusso-cli -p flusso-config\n", out)
        self.assertIn("crates=false\n", out)
        self.assertTrue(out.endswith("run=true\n"))

    def test_a_docs_change_runs_the_editor_schema_suites_and_no_lint(self) -> None:
        out, summary = self.run_cli("--event", "pull_request", "--job", "test", changes=b"M\0docs/src/SUMMARY.md\0")
        self.assertEqual(
            out,
            f"packages=none\ntests={SCHEMA_SUITES}\narchive=-p flusso-cli -p flusso-config\n"
            "crates=false\nlock_check=false\nrun=true\n",
        )
        self.assertIn("| `docs/src/SUMMARY.md` | read by `flusso-cli`, `flusso-config`", summary)

    def test_everything_writes_no_scope(self) -> None:
        out, summary = self.run_cli("--event", "pull_request", "--job", "test", changes=b"M\0rust-toolchain.toml\0")
        self.assertEqual(out, "lock_check=true\nrun=true\n")
        self.assertIn("Everything runs", summary)

    def test_an_unreadable_change_set_runs_everything(self) -> None:
        for args, changes in ((("--event", "pull_request", "--job", "test"), b"garbage"),
                              (("--event", "pull_request", "--job", "test", "--unknown"), None)):
            with self.subTest(args):
                out, _ = self.run_cli(*args, changes=changes)
                self.assertTrue(out.endswith("run=true\n"))


SCRIPT = HERE / "change-class.sh"
CLASSIFIER = (HERE / "change_class.py").read_text()
SHELL = SCRIPT.read_text()
ACTION = REPO / ".github/actions/change-class/action.yml"


def bootstrap() -> str:
    """The action's own `run:` block: the one piece of the chain that is the change's, not the base's."""
    lines = ACTION.read_text().split("\n")
    start = next(i for i, line in enumerate(lines) if line.strip() == "run: |") + 1
    block = []
    for line in lines[start:]:
        if line.strip() and not line.startswith(" " * 8):
            break
        block.append(line[8:])
    return "\n".join(block)


def verdict(out: str) -> str | None:
    """`run` as a job reads it: the last value written wins; none means run."""
    values = [line.split("=", 1)[1] for line in out.splitlines() if line.startswith("run=")]
    return values[-1] if values else None


class Action(unittest.TestCase):
    """The action end to end, as a job runs it: its bootstrap, then the base's change-class.sh and
    change_class.py, over real commits in a throwaway repo."""

    def setUp(self) -> None:
        self.tmp = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.tmp.name, "repo")
        self.root.mkdir()
        self.git("init", "-q", "-b", "main")
        self.git("config", "user.email", "t@example.com")
        self.git("config", "user.name", "t")
        self.git("config", "commit.gpgsign", "false")
        self.write("Cargo.toml", '[workspace]\nmembers = ["libs/a"]\n')
        self.write("libs/a/Cargo.toml", '[package]\nname = "flusso-a"\nversion = "0.1.0"\n')
        self.write("libs/a/src/lib.rs", "pub fn a() {}\n")
        self.write("docs/src/page.md", "page\n")
        self.head_sha: str | None = None

    def tearDown(self) -> None:
        self.tmp.cleanup()

    def git(self, *args: str) -> str:
        return subprocess.run(
            ["git", "-C", str(self.root), *args], check=True, capture_output=True, text=True
        ).stdout.strip()

    def write(self, path: str, text: str) -> None:
        (self.root / path).parent.mkdir(parents=True, exist_ok=True)
        (self.root / path).write_text(text)

    def commit(self, files: dict[str, str], message: str = "change") -> str:
        for name, text in files.items():
            self.write(name, text)
        self.git("add", "-A")
        self.git("commit", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def base(self, classifier: str | None = CLASSIFIER, shell: str | None = SHELL) -> str:
        if classifier is not None:
            self.write(".github/scripts/change_class.py", classifier)
        if shell is not None:
            self.write(".github/scripts/change-class.sh", shell)
        return self.commit({}, "base")

    def merge(self, *pushes: dict[str, str]) -> None:
        """A PR branch of one commit per dict, checked out as GitHub's merge commit (parent 1 the base)."""
        self.git("switch", "-qc", "pr")
        for files in pushes:
            self.commit(files)
        self.head_sha = self.git("rev-parse", "HEAD")
        self.git("switch", "-q", "main")
        self.git("merge", "-q", "--no-ff", "-m", "merge", "pr")

    def run_action(self, event: str = "pull_request", base_ref: str = "main", default: str = "main",
                   head_sha: str | None = None, before: str = "", ref: str = "refs/heads/main") -> tuple[str, str]:
        out = pathlib.Path(self.tmp.name, "out")
        summary = pathlib.Path(self.tmp.name, "summary")
        out.write_text("")
        summary.write_text("")
        temp = pathlib.Path(self.tmp.name, "runner-temp")
        temp.mkdir(exist_ok=True)
        env = dict(
            os.environ,
            EVENT=event,
            JOB="test",
            BASE_REF=base_ref,
            DEFAULT_BRANCH=default,
            HEAD_SHA=head_sha if head_sha is not None else (self.head_sha or ""),
            REF=ref,
            BEFORE=before,
            GITHUB_OUTPUT=str(out),
            GITHUB_STEP_SUMMARY=str(summary),
            RUNNER_TEMP=str(temp),
        )
        done = subprocess.run(["bash", "-c", bootstrap()], cwd=self.root, env=env, capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stderr)
        return out.read_text(), summary.read_text()

    def test_a_pr_nothing_reads_skips_the_suite(self) -> None:
        self.base()
        self.merge({"justfile": "changed\n"})
        out, summary = self.run_action()
        self.assertEqual(verdict(out), "false")
        self.assertIn("**Skipped**", summary)

    def test_a_docs_pr_runs_the_editor_schema_suites_and_nothing_else(self) -> None:
        self.base()
        self.merge({"docs/src/page.md": "changed\n"})
        out, _ = self.run_action()
        self.assertEqual(verdict(out), "true")
        self.assertIn("packages=none\n", out)
        self.assertIn(f"tests={SCHEMA_SUITES}\n", out)
        self.assertIn("crates=false\n", out)

    def test_a_code_pr_runs_the_suite(self) -> None:
        self.base()
        self.merge({"libs/a/src/lib.rs": "pub fn b() {}\n"})
        out, _ = self.run_action()
        self.assertEqual(verdict(out), "true")
        self.assertIn("packages=flusso-a\n", out)

    def test_a_pr_of_three_commits_counts_its_first(self) -> None:
        # The whole PR, not its last push: a code change in the first commit still runs the suite.
        self.base()
        self.merge({"libs/a/src/lib.rs": "pub fn b() {}\n"}, {"docs/src/page.md": "x\n"}, {"docs/src/page.md": "y\n"})
        out, _ = self.run_action()
        self.assertEqual(verdict(out), "true")

    def test_a_push_of_three_commits_counts_its_first(self) -> None:
        before = self.base()
        self.commit({"libs/a/src/lib.rs": "pub fn b() {}\n"})
        self.commit({"docs/src/page.md": "x\n"})
        self.commit({"docs/src/page.md": "y\n"})
        self.assertEqual(self.git("diff", "--name-only", "HEAD^1", "HEAD"), "docs/src/page.md")
        out, _ = self.run_action(event="push", before=before)
        self.assertEqual(verdict(out), "true")
        self.assertIn("packages=flusso-a\n", out)

    def test_a_push_nothing_reads_skips_the_suite(self) -> None:
        before = self.base()
        self.commit({"justfile": "x\n"})
        out, _ = self.run_action(event="push", before=before)
        self.assertEqual(verdict(out), "false")

    def test_a_force_push_runs_everything(self) -> None:
        self.base()
        orphan = self.commit({"docs/src/page.md": "x\n"})
        self.git("reset", "-q", "--hard", "HEAD^1")
        self.commit({"docs/src/page.md": "y\n"})
        out, summary = self.run_action(event="push", before=orphan)
        self.assertEqual(verdict(out), "true")
        self.assertIn("not an ancestor", summary)

    def test_a_push_whose_previous_tip_is_missing_says_so(self) -> None:
        self.base()
        self.commit({"docs/src/page.md": "x\n"})
        out, summary = self.run_action(event="push", before="1" * 40)
        self.assertEqual(verdict(out), "true")
        self.assertIn("not in the history fetched", summary)

    def test_a_push_with_no_previous_tip_runs_everything(self) -> None:
        self.base()
        self.commit({"docs/src/page.md": "x\n"})
        for before in ("0" * 40, ""):
            with self.subTest(before=before):
                out, _ = self.run_action(event="push", before=before)
                self.assertEqual(verdict(out), "true")

    def test_a_push_to_another_branch_runs_everything(self) -> None:
        before = self.base()
        self.commit({"docs/src/page.md": "x\n"})
        out, _ = self.run_action(event="push", before=before, ref="refs/heads/feature")
        self.assertEqual(verdict(out), "true")

    def test_every_other_event_runs_everything(self) -> None:
        self.base()
        self.merge({"docs/src/page.md": "changed\n"})
        for event in ("workflow_dispatch", "schedule", ""):
            with self.subTest(event):
                out, _ = self.run_action(event=event)
                self.assertEqual(verdict(out), "true")

    def test_another_base_branch_runs_everything(self) -> None:
        self.base()
        self.merge({"docs/src/page.md": "changed\n"})
        out, summary = self.run_action(base_ref="feature")
        self.assertEqual(verdict(out), "true")
        self.assertIn("`feature`", summary)

    def test_a_checkout_that_is_no_merge_commit_runs_everything(self) -> None:
        self.base()
        self.commit({"docs/src/page.md": "changed\n"})
        out, summary = self.run_action()
        self.assertEqual(verdict(out), "true")
        self.assertIn("not a pull request's merge commit", summary)

    def test_a_merge_whose_second_parent_is_not_the_head_runs_everything(self) -> None:
        self.base()
        self.merge({"docs/src/page.md": "changed\n"})
        out, summary = self.run_action(head_sha="0" * 40)
        self.assertEqual(verdict(out), "true")
        self.assertIn("not the pull request's head", summary)

    def test_a_base_without_the_scripts_runs_everything(self) -> None:
        for classifier, shell in ((None, SHELL), (CLASSIFIER, None), (None, None)):
            with self.subTest(classifier=classifier is None, shell=shell is None):
                self.setUp()
                self.base(classifier=classifier, shell=shell)
                self.merge({"docs/src/page.md": "changed\n"})
                out, _ = self.run_action()
                self.assertEqual(verdict(out), "true")

    def test_the_bases_copy_decides_not_the_changes(self) -> None:
        # The base's rule skips everything; the change's own copy is never run, and a change that
        # leaves the rule's chain alone is judged by the base's.
        permissive = CLASSIFIER.replace("    def place(self, path: str, modified: bool) -> Place:\n",
                                        "    def place(self, path: str, modified: bool) -> Place:\n        return Place('x')\n")
        self.assertNotEqual(permissive, CLASSIFIER)
        self.base(classifier=permissive)
        self.merge({"libs/a/src/lib.rs": "pub fn c() {}\n"})
        out, _ = self.run_action()
        self.assertEqual(verdict(out), "false")

    def test_a_change_to_the_rules_chain_runs_everything_without_asking(self) -> None:
        forged = "#!/usr/bin/env bash\nprintf 'run=false\\n' >>\"$GITHUB_OUTPUT\"\n"
        loose = "import sys\nopen(sys.argv[sys.argv.index('--output') + 1], 'a').write('run=false\\n')\n"
        for files in ({".github/scripts/change-class.sh": forged}, {".github/scripts/change_class.py": loose},
                      {".github/actions/change-class/action.yml": "runs: {}\n"}):
            with self.subTest(files=list(files)):
                self.setUp()
                self.base()
                self.merge({**files, "docs/src/page.md": "changed\n"})
                out, summary = self.run_action()
                self.assertEqual(out, "run=true\n")
                self.assertIn("the rule's own chain", summary)

    def test_a_base_classifier_that_fails_or_writes_no_verdict_runs_everything(self) -> None:
        for classifier in ("raise SystemExit(3)\n", "pass\n",
                           "import sys\nopen(sys.argv[sys.argv.index('--output') + 1], 'a').write('run=false\\nx=1\\n')\n",
                           "import sys\nopen(sys.argv[sys.argv.index('--output') + 1], 'a').write('run=False\\n')\n"):
            with self.subTest(classifier):
                self.setUp()
                self.base(classifier=classifier)
                self.merge({"docs/src/page.md": "changed\n"})
                out, _ = self.run_action()
                self.assertEqual(verdict(out), "true")

    def test_a_base_shell_that_fails_cannot_swallow_the_full_run_verdict(self) -> None:
        self.base(shell="printf 'run=false\\nk<<run=true\\n' >>\"$GITHUB_OUTPUT\"; exit 4\n")
        self.merge({"docs/src/page.md": "changed\n"})
        out, _ = self.run_action()
        self.assertNotIn("k<<", out)
        self.assertEqual(verdict(out), "true")

    def test_every_prefix_of_a_skip_reads_as_a_run(self) -> None:
        # A write to $GITHUB_OUTPUT cut short anywhere never leaves `run=false` without the rest.
        self.base()
        self.merge({"justfile": "changed\n"})
        out, _ = self.run_action()
        self.assertTrue(out.endswith("run=false\n"), out)
        rest = out[: -len("run=false\n")]
        self.assertIn("packages=", rest)
        for cut in range(len(out)):
            with self.subTest(cut=cut):
                if verdict(out[:cut]) == "false":
                    self.assertTrue(out[:cut].startswith(rest))


NOT_READS = {
    ("apps/cli/tests/agent_docs_paths.rs", "libs/"): "a prefix it recognises in agent docs; it checks named files exist",
    ("apps/cli/tests/agent_docs_paths.rs", "apps/"): "a prefix it recognises in agent docs",
    ("apps/cli/tests/agent_docs_paths.rs", "docs/"): "a prefix it recognises in agent docs",
    ("apps/cli/tests/agent_docs_paths.rs", "dev/"): "a prefix it recognises in agent docs",
    ("apps/cli/tests/agent_docs_paths.rs", "deploy/"): "a prefix it recognises in agent docs",
    ("apps/cli/tests/agent_docs_paths.rs", ".github/"): "a prefix it recognises in agent docs",
    ("apps/cli/tests/agent_docs_paths.rs", ".config/"): "a prefix it recognises in agent docs",
    ("apps/cli/tests/agent_docs_paths.rs", ".claude/"): "a prefix it recognises in agent docs",
    ("apps/cli/tests/check_report.rs", "deploy"): "a directory the test makes in its own temp dir",
    ("libs/0-kernel/src/common/index_prefix/tests.rs", "dev/"): "an index prefix the test rejects",
    ("libs/2-engine/tests/bytea_output.rs", "docs"): "a test table and index name",
    ("libs/2-adapters/sink-opensearch/src/detachment.rs", "docs"): "a key of an OpenSearch response",
    ("libs/2-adapters/sink-opensearch/src/detachment/tests.rs", "docs"): "a key of an OpenSearch response",
    ("libs/2-adapters/sink-opensearch/src/detachment/tests/record.rs", "docs"): "a key of an OpenSearch response",
    ("libs/2-adapters/sink-opensearch/src/detachment/tests/batch.rs", "docs"): "a key of an OpenSearch response",
    ("libs/2-adapters/sink-opensearch/tests/document_ids.rs", "docs"): "a key of an OpenSearch response",
    ("libs/2-adapters/source-postgres/src/cdc/capture.rs", "plugin"): "a column of pg_replication_slots",
    ("sdk/query-derive/tests/boundary.rs", "dev"): "a cargo profile name",
    ("sdk/query/src/path.rs", "packages"): "a nested field's name in a document path",
    ("sdk/query/src/tests.rs", "packages"): "a nested field's name in a document path",
}
# Bare names a source uses as a file name of its own (a default, or one a test writes in a temp
# dir), never a path: only the exact literal is exempt, so `../../flusso.lock` is still checked.
BARE_NAMES_NOT_READ = {"flusso.lock"}

ESCAPES = {"n": "\n", "t": "\t", "r": "\r", "0": "\0", "\\": "\\", '"': '"', "'": "'"}
CHAR = re.compile(r"'(?:\\(?:u\{[0-9a-fA-F]+\}|x[0-9a-fA-F]{2}|.)|[^\\'\n])'")
RAW_START = re.compile(r'[bc]?r(#*)"')
QUOTE_START = re.compile(r'[bc]?"')


def rust_literals(code: str) -> list[str]:
    r"""The string literals of a Rust source as the compiler reads them: plain, byte and C strings
    with their escapes and `\`-newline continuations, raw strings of any `#` depth; comments
    (nested block comments too), char literals and lifetimes are stepped over."""
    found = []
    i, n = 0, len(code)
    while i < n:
        if code.startswith("//", i):
            end = code.find("\n", i)
            i = n if end < 0 else end
            continue
        if code.startswith("/*", i):
            depth, i = 1, i + 2
            while i < n and depth:
                if code.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif code.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
            continue
        starts_token = i == 0 or not (code[i - 1].isalnum() or code[i - 1] == "_")
        raw = RAW_START.match(code, i) if starts_token else None
        if raw:
            close = '"' + raw.group(1)
            start = raw.end()
            end = code.find(close, start)
            if end < 0:
                break
            found.append(code[start:end])
            i = end + len(close)
            continue
        quoted = QUOTE_START.match(code, i) if starts_token or code[i] == '"' else None
        if quoted:
            i = quoted.end()
            text = []
            while i < n and code[i] != '"':
                if code[i] == "\\" and i + 1 < n:
                    escaped = code[i + 1]
                    if escaped == "\n":
                        i += 2
                        while i < n and code[i] in " \t\r\n":
                            i += 1
                        continue
                    text.append(ESCAPES.get(escaped, escaped))
                    i += 2
                    continue
                text.append(code[i])
                i += 1
            found.append("".join(text))
            i += 1
            continue
        if code[i] == "'":
            char = CHAR.match(code, i)
            i = char.end() if char else i + 1
            continue
        i += 1
    return found




@functools.cache
def tree_literals() -> tuple[tuple[str, list[str]], ...]:
    """The string literals of every tracked Rust source, read once per test run."""
    return tuple((path, rust_literals((REPO / path).read_text(errors="replace"))) for path in tracked("*.rs"))


@functools.cache
def tracked_paths() -> frozenset[str]:
    """Every tracked file and every directory holding one: what a literal may name. Untracked files
    (a local `target/`, `node_modules/`) are not the repository's."""
    files = tracked()
    dirs = {str(parent) for f in files for parent in pathlib.PurePosixPath(f).parents if str(parent) != "."}
    return frozenset(files) | frozenset(dirs)


TOP = tuple(sorted({p.split("/", 1)[0] for p in tracked()}))


def resolve(source: str, literal: str, own: str) -> str | None:
    """The repository path a literal names, as a source reads it (from its directory, its crate's,
    or the root), or None. A literal with `{}` placeholders keeps its constant part from the first
    top-level name on."""
    if "\n" in literal or len(literal) > 300 or not literal.strip("/."):
        return None
    if "{" in literal:
        top = re.search(rf"(^|/)({'|'.join(map(re.escape, TOP))})(/|$)", literal)
        if top is None:
            return None
        literal = literal[top.start(2):].split("{", 1)[0].rstrip("/")
        bases = [pathlib.PurePosixPath(".")]
    else:
        bases = [pathlib.PurePosixPath(source).parent, pathlib.PurePosixPath(own), pathlib.PurePosixPath(".")]
    for base in bases:
        candidate = os.path.normpath(str(base / literal.lstrip("/")))
        if candidate in tracked_paths():
            return candidate
    return None


def covered(crate: str, path: str) -> bool:
    """Whether a change to `path` reaches `crate`'s tests by the rule."""
    if path in rule.MANIFESTS or rule.any_match(path, rule.EVERYTHING):
        return True
    owner = workspace().crate_of(path) or next((c for c, d in workspace().members.items() if d == path), None)
    if owner is not None and crate in workspace().affected({owner}):
        return True
    reads = [p for read in rule.RUST_READS if read.package == crate for p in read.reads]
    if path not in tracked():
        # A directory read (a walk) is covered only by a pattern taking all of it.
        return any(pattern.startswith(path + "/**") for pattern in reads)
    return rule.any_match(path, tuple(reads))


def reads_not_covered(extra: dict[str, str] | None = None) -> list[str]:
    """Each literal a Rust source holds that names a file or directory outside its crate which the
    rule doesn't reach the crate from."""
    literals = dict(tree_literals())
    literals.update({path: rust_literals(code) for path, code in (extra or {}).items()})
    found = []
    for source, in_source in literals.items():
        crate = workspace().crate_of(source)
        if crate is None:
            continue
        own = workspace().members[crate]
        for literal in in_source:
            if (source, literal) in NOT_READS or literal in BARE_NAMES_NOT_READ:
                continue
            path = resolve(source, literal, own)
            if path is None or path == own or path.startswith(own + "/") or covered(crate, path):
                continue
            found.append(f"{source}: {literal!r} reads {path}, which no RUST_READS entry of `{crate}` covers")
    return found


CONFIG_PATH = re.compile(r"""["']((?:\.\./)+[^"'\s]+)["']""")


def config_reads_not_covered() -> list[str]:
    """Each `../` path a tracked config file in a crate quotes (a `flusso.toml`'s `schema`, a
    fixture) that leaves the crate where the rule doesn't reach it. Cargo manifests are the
    dependency graph's; comments (an editor's `$schema` modeline) name nothing a build reads."""
    found = []
    for config in tracked("*.toml", "*.yml", "*.yaml", "*.json"):
        crate = workspace().crate_of(config)
        if crate is None or pathlib.PurePosixPath(config).name in rule.MANIFESTS:
            continue
        own = workspace().members[crate]
        for line in (REPO / config).read_text(errors="replace").splitlines():
            if line.lstrip().startswith(("#", "//")):
                continue
            for literal in CONFIG_PATH.findall(line):
                path = os.path.normpath(str(pathlib.PurePosixPath(config).parent / literal))
                if path.startswith(own + "/") or covered(crate, path):
                    continue
                found.append(f"{config}: {literal!r} reads {path}, which no RUST_READS entry of `{crate}` covers")
    return found


class Repo(unittest.TestCase):
    """The rule against this checkout."""

    def test_every_file_outside_a_crate_a_config_file_names_is_covered(self) -> None:
        self.assertEqual(config_reads_not_covered(), [], "add a RustRead to change_class.py for each")

    def test_the_guard_reads_only_tracked_files(self) -> None:
        # An untracked `target/` or `node_modules/` beside a source names nothing the repo holds.
        self.assertNotIn("target", tracked_paths())
        self.assertIsNone(resolve("apps/cli/src/main.rs", "target", "apps/cli"))
        self.assertEqual(resolve("libs/1-config/tests/line_endings.rs", "../../flusso.lock", "libs/1-config"), "flusso.lock")

    def test_only_the_bare_lock_name_is_exempt(self) -> None:
        fake = "libs/2-adapters/sink-stdout/src/fake.rs"
        found = reads_not_covered({fake: 'fn f() { std::fs::read("../../../../flusso.lock"); let x = "flusso.lock"; }'})
        self.assertEqual([f for f in found if f.startswith(fake)],
                         [f"{fake}: '../../../../flusso.lock' reads flusso.lock, which no RUST_READS entry of `flusso-sink-stdout` covers"])

    def test_every_file_outside_a_crate_rust_reads_is_covered(self) -> None:
        self.assertEqual(
            reads_not_covered(), [], "add a RustRead to change_class.py for each, or list it in NOT_READS"
        )

    def test_every_not_read_is_still_needed(self) -> None:
        # An exemption the guard no longer flags only hides the next read under its name.
        for source, literal in NOT_READS:
            with self.subTest(source=source, literal=literal):
                crate = workspace().crate_of(source)
                own = workspace().members[crate]
                path = resolve(source, literal, own)
                self.assertIsNotNone(path)
                self.assertFalse(path == own or path.startswith(own + "/") or covered(crate, path), path)

    def test_every_not_read_is_still_in_its_source(self) -> None:
        for (source, literal), why in NOT_READS.items():
            with self.subTest(source=source, literal=literal):
                self.assertTrue(why)
                self.assertIn(literal, rust_literals((REPO / source).read_text()))

    def test_the_guard_sees_every_reader_shape(self) -> None:
        page = "../../../docs/src/SUMMARY.md"
        shapes = {
            "top-level file": 'include_str!("../../../CONTEXT.md")',
            "directory walk": 'root.join("deploy")',
            "chained join": 'root.join("plugin").join("skills")',
            "a sibling crate it doesn't depend on": 'include_str!("../../../apps/design/src/lib.rs")',
            "a dev file": 'include_str!("../../../dev/load.sql")',
            "format": 'format!("docs/src/reference/{name}.md")',
            "format with a leading placeholder": 'format!("{}/../../docs/src/{}.md", root, name)',
            "after an escaped quote": f'let a = "x\\"y"; let p = "{page}";',
            "a raw string": f'let p = r#"{page}"#;',
            "a byte string": f'let p = b"{page}";',
            "a string continued over lines": 'let p = "../../../docs/\\\n        src/SUMMARY.md";',
        }
        for shape, code in shapes.items():
            with self.subTest(shape):
                fake = "libs/2-adapters/sink-stdout/src/fake.rs"
                found = reads_not_covered({fake: f"fn f() {{ {code}; }}"})
                self.assertTrue([f for f in found if f.startswith(fake)], f"{shape}: {code}")

    def test_a_dependencys_file_is_reached_through_the_graph(self) -> None:
        fake = "apps/cli/src/fake.rs"
        self.assertEqual(reads_not_covered({fake: 'fn f() { include_str!("../../../libs/0-kernel/src/lib.rs"); }'}), [])

    def test_the_reads_known_today_are_seen(self) -> None:
        seen = dict(tree_literals())
        known = {
            "libs/2-script/tests/dates.rs": "../../../docs/src/operate/upgrade-to-0-18.md",
            "sdk/query-derive/tests/boundary.rs": "../../docs/src/query/document-structs.md",
            "apps/cli/tests/agent_docs_paths.rs": ".claude/skills",
            "apps/cli/src/commands/schema_cmd.rs": "docs/src/reference/generated",
            "libs/2-engine/src/rereads.rs": "sdk",
            "apps/design/tests/api.rs": "../../../dev/users.schema.yml",
            "dev/bench/src/scenario.rs": "../../postgres/init/01_schema.sql",
        }
        for source, literal in known.items():
            with self.subTest(source):
                self.assertIn(literal, seen[source])

    def test_no_rust_source_reads_a_changelog(self) -> None:
        # A crate's CHANGELOG.md affects no crate (change_class.py), which holds while none is read.
        # The editor-schema corpus names the file to leave it out of the Markdown it reads.
        left_out = {"dev/schema-check/src/corpus.rs": "CHANGELOG.md"}
        for source, literals in tree_literals():
            with self.subTest(source):
                named = [lit for lit in literals if "CHANGELOG" in lit]
                self.assertEqual(named, [left_out[source]] if source in left_out else [])

    def test_comments_are_not_reads(self) -> None:
        for code in ('// "docs/src/SUMMARY.md"', '/// see "docs/x.md"', '/* "plugin/x.md" */'):
            with self.subTest(code):
                self.assertEqual(rust_literals(code + "\nfn f() {}"), [])

    def test_every_rust_read_names_what_exists(self) -> None:
        sources = {}
        for read in rule.RUST_READS:
            with self.subTest(read.what):
                self.assertIn(read.package, workspace().members)
                files = tracked(*(pattern.replace("**", "*") for pattern in read.reads))
                for pattern in read.reads:
                    self.assertTrue(any(rule.any_match(f, (pattern,)) for f in files), f"{pattern} matches no file")
                if read.filter is None:
                    continue
                directory = REPO / workspace().members[read.package]
                for binary in re.findall(r"binary\(([\w-]+)\)", read.filter):
                    self.assertTrue((directory / "tests" / f"{binary}.rs").is_file(), binary)
                if read.package not in sources:
                    sources[read.package] = "\n".join(
                        p.read_text() for p in directory.rglob("*.rs") if "target" not in p.parts
                    )
                for name in re.findall(r"test\(=?([\w:]+)\)", read.filter):
                    self.assertRegex(sources[read.package], rf"fn {name.split('::')[-1]}\(", name)

    def test_the_scripts_ci_runs_map_to_their_jobs(self) -> None:
        scripts = rule.ci_scripts(REPO)
        self.assertEqual(scripts["test-parts.py"], {"*"})
        self.assertEqual(scripts["change_class.py"], {"*"})
        self.assertEqual(scripts["check-alerts.sh"], {"alerts"})
        self.assertEqual(scripts["check-manual-links.sh"], {"manual"})
        self.assertIn("bench", scripts["bench-compare.py"])
        self.assertNotIn("test_change_class.py", scripts)

    def test_every_job_that_names_a_script_is_mapped(self) -> None:
        # A job of ci.yml or bench.yml left out of WORKFLOW_JOBS runs everything for its scripts:
        # only the Rust jobs may be.
        rust = {"plan", "build", "lint", "doctests", "tests", "verdict"}
        for workflow in ("ci.yml", "bench.yml"):
            jobs = rule.workflow_jobs((REPO / ".github/workflows" / workflow).read_text())
            for job in jobs:
                with self.subTest(workflow=workflow, job=job):
                    self.assertTrue((workflow, job) in rule.WORKFLOW_JOBS or (workflow == "ci.yml" and job in rust)
                                    or job == "scenarios-plan", job)

    def test_every_gated_job_has_a_summary(self) -> None:
        workflows = "\n".join((REPO / ".github/workflows" / f).read_text() for f in ("ci.yml", "bench.yml"))
        self.assertEqual(set(re.findall(r"job: ([\w-]+)", workflows)), set(rule.SKIPPED))

    def test_the_four_required_checks_always_start(self) -> None:
        # Each decides in its first step and goes green when skipped: no job-level `if:`.
        ci = (REPO / ".github/workflows/ci.yml").read_text()
        jobs = rule.workflow_jobs(ci)
        for job in ("verdict", "fuzz", "designer-frontend", "docs"):
            with self.subTest(job):
                header = jobs[job].split("steps:", 1)[0]
                self.assertEqual(re.findall(r"(?m)^    if: (.*)$", header), ["always()"] if job == "verdict" else [])
        for job in ("fuzz", "designer-frontend", "docs"):
            with self.subTest(job):
                self.assertIn("uses: ./.github/actions/change-class", jobs[job])

    def test_the_action_passes_the_whole_change(self) -> None:
        action = ACTION.read_text()
        for line in ("BASE_REF: ${{ github.event.pull_request.base.ref }}",
                     "DEFAULT_BRANCH: ${{ github.event.repository.default_branch }}",
                     "HEAD_SHA: ${{ github.event.pull_request.head.sha }}",
                     "BEFORE: ${{ github.event.before }}", "REF: ${{ github.ref }}"):
            self.assertIn(line, action)
        self.assertIn('git show "$base:.github/scripts/change-class.sh"', bootstrap())

    def test_every_workflow_that_classifies_uses_the_action(self) -> None:
        for workflow in (REPO / ".github/workflows").iterdir():
            with self.subTest(workflow.name):
                code = rule.code_text(workflow.name, workflow.read_text())
                self.assertNotIn(".github/scripts/change_class.py", code)
                self.assertNotIn(".github/scripts/change-class.sh", code)


if __name__ == "__main__":
    unittest.main()
