#!/usr/bin/env python3
"""Which CI jobs a change must run: each job runs only when the part of the repo it checks changed.

    change_class.py --event <github.event_name> --job <job> [--changes <file> | --unknown]
                    --base-ref <PR base branch> --default-branch <repository default branch>
                    [--root <repo>] [--base-rev <rev>] [--output <$GITHUB_OUTPUT>]
                    [--summary <$GITHUB_STEP_SUMMARY>]

The one home of the rule (issues #402, #518). Every gated job runs `.github/actions/change-class`
as its first step, which runs the **base's** `.github/scripts/change-class.sh`, which runs the
base's copy of this file over the whole change, never its last commit alone: a pull request's
merge commit against its first parent (`HEAD^1..HEAD`), or a push to the default branch against
the push's previous tip (`github.event.before..HEAD`, which can span several commits). A change
never judges itself by its own rules. A job is skipped only on an explicit `run=false`: a base without
these files, a copy that fails, any other event or an unreadable diff runs everything.

**Placing a changed file** (`place`), first match wins:

1. `EVERYTHING`: what steers every build or run (the toolchain pin, `.cargo/`, `.config/`,
   `.gitattributes`, the workflows and actions, the `.github/scripts` files a Rust job calls,
   found from the workflows by `ci_scripts`), the root `Cargo.toml` and `Cargo.lock` beyond the
   workspace members' versions;
2. a `Cargo.toml` or `Cargo.lock` in which only members' versions moved (`versions_only`): no
   crate; the lock check runs;
3. a workspace crate: the longest member directory holding the file (its README included: it is
   compiled in as doctests), except a `CHANGELOG.md`, which the bump pull request writes and nothing reads,
   and a file `NOTHING_RUST` lists (the dashboard's frontend, inside its crate's directory, which the crate
   serves from disk once built and never compiles or tests);
4. `RUST_READS`: a file outside the crates a crate's tests or build read, which affects that crate
   (`test_change_class.py` finds such reads in Rust string literals and in config files naming
   `../` paths; anything else, as the query derive's walk up to `flusso.toml`, is listed by hand);
5. `NOTHING_RUST`: files no crate reads, by decision; the job rules below may still take them;
6. anything else is **unplaced** and affects everything (`test_change_class.py` fails on a tracked
   file this leaves unplaced).

A file `RUST_READS` lists with a `filter` (only tests read it) runs those tests, not its crate's
dependents. Every TOML, YAML and Markdown file is such a file: the editor-schema suites take each as
a candidate config or index schema (issue #566), so a change to the manual, a fixture or an example
runs those two suites and no crate's tests. A removal or rename away also runs `agent_docs_paths`, which checks every path the
agent docs name exists.

**Affected crates** (`Workspace.affected`): the crates placed, and every member depending on one
of them, transitively, through normal, dev and build dependencies (`path`, or `workspace = true`
resolved through `[workspace.dependencies]`).

**Jobs** (`JOBS`): `test` (build, lint, doctests and the test parts; `packages` names the affected
crates, which `test-parts.py` scopes the parts to) runs on any affected crate or selected test;
`other-platforms` on `flusso-cli` or `flusso-design`; `fuzz` on `flusso-source-postgres` (its `fuzz/` tree is in that
crate's directory), both through non-dev dependencies only; `bench` on a crate with an in-process bench or a bench script; `scenarios` on
`flusso-cli` or `flusso-bench`, or a script of that job; `designer`, `dashboard`, `website`, `manual`,
`scripts` and `alerts` on their path rules (`PATH_JOBS`) or a script of their job. `lock_check` (`cargo metadata
--locked`) is set whenever a `Cargo.toml` or `Cargo.lock` changed. The `Release` workflow's
`plan` job keeps its own `paths:` filter (gating dist's generated job by step would leave the
outputs its downstream conditions read empty).

Outputs (`$GITHUB_OUTPUT`), for `test`: `packages` (the affected crates, `none` for none), `tests`
(the filterset of tests outside them that read a changed file), `archive` (`-p` for each package
either names), `crates` (whether any crate is affected: lint and doctests), `lock_check`; for every
job `run`, written last, so a write cut short never leaves `false` without the rest. None is written
when everything runs: a missing output means everything. The job summary lists every changed
file's place, the affected crates, and each job run or skipped with its reason.
"""
import argparse
import copy
import pathlib
import re
import subprocess
import sys
import tomllib
from dataclasses import dataclass, field
from typing import Callable

# Globs: `*` stays in one path segment, `**` crosses.
EVERYTHING = (
    "rust-toolchain.toml",
    ".cargo/**",
    ".config/**",
    ".gitattributes",
    ".github/workflows/**",
    ".github/actions/**",
)

MANIFESTS = ("Cargo.toml", "Cargo.lock")
SCRIPTS = ".github/scripts/"


@dataclass(frozen=True)
class RustRead:
    """Files a crate's tests or build read from outside its own directory.

    `filter` set: only tests read them, and a change runs those tests (`package(..) & filter`).
    `filter` None: the build reads them, and a change affects the crate and its dependents."""

    what: str
    package: str
    reads: tuple[str, ...]
    filter: str | None


AGENT_DOCS = RustRead(
    "every repo path the agent docs name exists",
    "flusso-cli",
    ("plugin/**", ".claude/commands/**", ".claude/skills/**"),
    "binary(agent_docs_paths)",
)

RUST_READS = (
    AGENT_DOCS,
    RustRead(
        "the generated Reference tables are current",
        "flusso-cli",
        ("docs/src/reference/generated/**",),
        "kind(bin) & test(committed_adapter_docs_are_current)",
    ),
    RustRead(
        "the upgrade page's script replacements run",
        "flusso-script",
        ("docs/src/operate/upgrade-to-0-18.md",),
        "binary(dates) & test(every_replacement_on_the_upgrade_page_runs)",
    ),
    RustRead(
        "the derive's trusted rules are in the manual",
        "flusso-query-derive",
        ("docs/src/query/document-structs.md",),
        "binary(boundary) & test(=every_trusted_rule_is_in_the_manual)",
    ),
    RustRead(
        "every Rust block of the query manual includes an example the crate compiles, and the plugin's map"
        " example is the compiled one",
        "flusso-query-manual",
        ("docs/src/query/**", "plugin/skills/flusso-query/maps.md"),
        "all()",
    ),
    RustRead(
        "the live stream is opened only through `rereads::open` (a walk of every Rust source)",
        "flusso-engine",
        ("libs/**.rs", "apps/**.rs", "sdk/**.rs", "dev/**.rs"),
        "kind(lib) & test(the_live_stream_is_opened_only_through_rereads_open)",
    ),
    RustRead(
        "the designer's tests round-trip the dev schemas and the script recipes",
        "flusso-design",
        ("dev/flusso.toml", "dev/*.schema.yml", "libs/2-script/tests/recipes/recipes.schema.yml"),
        "all()",
    ),
    RustRead(
        "the search API's derive resolves the dev config at compile time",
        "flusso-dev-search-api",
        ("dev/flusso.toml", "dev/*.schema.yml"),
        None,
    ),
    RustRead(
        "the bench scenarios build the dev store's schema in, and the `reference` scenario's flusso.toml"
        " loads the dev schemas (listed by hand: a config file, not a Rust literal)",
        "flusso-bench",
        ("dev/postgres/init/01_schema.sql", "dev/*.schema.yml"),
        None,
    ),
    RustRead(
        "the `flusso.toml` editor schema takes every config the repository holds: TOML files, and the"
        " `toml` blocks of its Markdown",
        "flusso-cli",
        ("**.toml", "**.md"),
        "kind(bin) & test(~schema_cmd::suite::)",
    ),
    RustRead(
        "the index editor schema takes every index schema the repository holds: YAML files, and the"
        " `yaml` blocks of its Markdown",
        "flusso-config",
        ("**.yml", "**.yaml", "**.md"),
        "binary(index_schema)",
    ),
    RustRead(
        "the repository's own lock holds no carriage return",
        "flusso-config",
        ("flusso.lock",),
        "binary(line_endings) & test(=an_lf_lock_keeps_every_index_name)",
    ),
)

# Files no crate's build or tests read, by decision. The job rules may still take them.
NOTHING_RUST = (
    "docs/**",  # the manual job checks it; what a test reads is in RUST_READS
    "*.md",  # root markdown
    ".claude/**",  # beyond RUST_READS: settings
    ".claude-plugin/**",
    "plugin/**",  # all in RUST_READS today
    ".github/scripts/**",  # beyond the scripts CI runs: their tests, fixtures, by-hand tools
    ".github/ISSUE_TEMPLATE/**",
    ".github/PULL_REQUEST_TEMPLATE.md",
    ".github/CODEOWNERS",
    ".github/dependabot.yml",
    ".githooks/**",
    ".gitignore",
    ".dockerignore",
    ".taplo.toml",
    "LICENSE",
    "deny.toml",  # audit.yml has its own paths
    "dist-workspace.toml",  # release.yml's plan has its own paths
    "release-groups.toml",  # read by the version rules, which run in every build job
    "Dockerfile",  # no pull-request job builds it
    "docker-compose.yml",
    "docker-compose.demo.yml",
    "justfile",  # no CI job calls it
    "scripts/**",  # by-hand release tools
    "deploy/**",  # the alerts job's
    "libs/README.md",  # the crate map, a landing page no crate includes
    "dev/README.md",
    "dev/grafana/**",
    "dev/prometheus/**",  # the alerts job's
    "dev/dashboard/**",  # the compose stack's dashboard config
    "dev/changes.sql",  # `just` recipes and the compose stack's init, no crate reads them
    "dev/load.sql",
    "dev/postgres/init/**",  # beyond RUST_READS
    # The npm workspace beside the designer and dashboard frontends: those two jobs' (PATH_JOBS); the
    # designer's crate embeds only the built dist.
    "packages/**",
    "package.json",
    "package-lock.json",
    "eslint.config.js",
    ".prettierrc.json",
    ".prettierignore",
    # The dashboard's page: its crate serves the built `dist` from disk and reads no source; the
    # dashboard job's (PATH_JOBS).
    "apps/dashboard/frontend/**",
    # The website: an npm package of its own, outside the root workspace, published by pages.yml; the
    # website job's (PATH_JOBS).
    "website/**",
)

# Jobs a path starts on its own, beyond the crates it affects.
PATH_JOBS = {
    # The SPA job builds from the npm workspace (the frontend, the shared UI package, the root npm
    # files) and compares the committed dist.
    "designer": (
        "apps/design/frontend/**",
        "apps/design/dist/**",
        "packages/**",
        "package.json",
        "package-lock.json",
        "eslint.config.js",
        ".prettierrc.json",
        ".prettierignore",
    ),
    # The dashboard SPA job lints, tests and builds the dashboard frontend over the shared UI package
    # and the root npm files. Its built page is never committed, so no `dist` rule.
    "dashboard": (
        "apps/dashboard/frontend/**",
        "packages/**",
        "package.json",
        "package-lock.json",
        "eslint.config.js",
        ".prettierrc.json",
        ".prettierignore",
    ),
    # The website builds from its own directory alone, lockfile included.
    "website": ("website/**",),
    # What the manual job's link check greps for deep links into the manual.
    "manual": ("docs/**", "**.md", "**.rs", "**.toml", "**.yml", "**.yaml"),
    "scripts": (
        ".github/**",
        "**.rs",  # the Postgres-image guard and the Rust-reads guard scan every source
        "**Cargo.toml",
        "**Cargo.lock",
        "release-groups.toml",
        ".config/**",
        "rust-toolchain.toml",
        "deploy/**",
        "dev/prometheus/**",
    ),
    # What the alerts job's check mounts: the two charts and the dev Prometheus config.
    "alerts": ("deploy/helm/flusso/**", "deploy/helm/flusso-dashboard/**", "dev/prometheus/**"),
}

# Jobs that run on an affected crate. A job that builds no tests follows normal and build
# dependencies only (`Plan.built`): a crate reached through a dev-dependency alone changes nothing
# it compiles.
CRATE_JOBS = {
    "other-platforms": ("flusso-cli", "flusso-design"),  # `cargo check -p` both binaries
    "fuzz": ("flusso-source-postgres",),  # the fuzz crate builds on it
    "bench": ("flusso-engine", "flusso-source-postgres", "flusso-sink-opensearch", "flusso-script"),
    "scenarios": ("flusso-cli", "flusso-bench"),  # the release binary and the harness
}
BUILDS_NO_TESTS = ("other-platforms", "fuzz", "scenarios")

# The workflow jobs that name `.github/scripts` files, and what a change to one runs. A Rust job
# (or one not listed) runs everything.
WORKFLOW_JOBS = {
    ("ci.yml", "fuzz"): "fuzz",
    ("ci.yml", "other-platforms"): "other-platforms",
    ("ci.yml", "designer-frontend"): "designer",
    ("ci.yml", "dashboard-frontend"): "dashboard",
    ("ci.yml", "website"): "website",
    ("ci.yml", "docs"): "manual",
    ("ci.yml", "scripts"): "scripts",
    ("ci.yml", "alerts"): "alerts",
    ("bench.yml", "in-process"): "bench",
    ("bench.yml", "scenarios"): "scenarios",
}
# Workflows left alone by the rule: their scripts run only the `scripts` job.
UNGATED_WORKFLOWS = (
    "pages.yml",
    "postgres-matrix.yml",
    "publish.yml",
    "release-pr.yml",
    "prerelease.yml",
    "docker.yml",
    "docker-image.yml",
    "release.yml",
    "audit.yml",
    "review-ab.yml",
    "review-latency.yml",
)

# What each gated job leaves out when it is skipped, for its summary.
SKIPPED = {
    "test": "fmt, clippy, `cargo check --all-targets`, the hash-seed guard,"
    " the nextest run (unit, integration, Postgres/OpenSearch e2e), workspace doctests and doc links",
    "fuzz": "the 60 s pgoutput fuzz run",
    "designer": "npm ci, format, lint, i18n, frontend tests, the SPA build and its drift check",
    "dashboard": "npm ci, the dashboard frontend's format, lint, i18n, tests, type check and build",
    "website": "npm ci, the website's format, type check (its translations' keys included) and build",
    "bench": "the in-process A/B against the base",
    "other-platforms": "the `flusso` and `flusso-design` check on this platform",
    "manual": "the book build, its link check and the repo's deep links into it",
    "scripts": "the CI scripts' unit tests",
    "alerts": "promtool over the alert rules, helm lint of both charts and the flusso chart's rendered rules",
    "scenarios": "the scenarios, the component benches and their history point",
}
JOBS = tuple(SKIPPED)

BLANK = "<member version>"
DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")


@dataclass(frozen=True)
class Change:
    status: str  # git's letter: A, M, D, R, C, T, …
    path: str
    old: str | None = None  # the source of a rename or copy


@dataclass(frozen=True)
class Place:
    """Where a changed path lands, and why."""

    why: str
    everything: bool = False
    crates: frozenset[str] = frozenset()  # affected, with their dependents
    tests: frozenset[tuple[str, str]] = frozenset()  # (package, filter): tests that read it
    lock_check: bool = False
    unplaced: bool = False


@dataclass
class Plan:
    everything: bool
    reason: str
    places: list[tuple[str, Place]] = field(default_factory=list)
    affected: set[str] = field(default_factory=set)
    built: set[str] = field(default_factory=set)  # affected through normal and build dependencies only
    tests: set[tuple[str, str]] = field(default_factory=set)
    runs: dict[str, tuple[bool, str]] = field(default_factory=dict)
    lock_check: bool = False

    def run(self, job: str) -> bool:
        return self.everything or self.runs.get(job, (True, ""))[0]

    def why(self, job: str) -> str:
        return self.reason if self.everything else self.runs.get(job, (True, "no plan"))[1]

    @property
    def test_filter(self) -> str:
        """The nextest filterset of the tests run beyond the affected crates' own."""
        return " | ".join(f"(package({p}) & {f})" for p, f in sorted(self.tests))


def everything(reason: str) -> Plan:
    return Plan(everything=True, reason=reason)


def matches(path: str, pattern: str) -> bool:
    """`*` within one segment, `**` across segments (`docs/**` takes everything under docs/)."""
    regex = ""
    i = 0
    while i < len(pattern):
        if pattern.startswith("**", i):
            regex += ".*"
            i += 2
        elif pattern[i] == "*":
            regex += "[^/]*"
            i += 1
        else:
            regex += re.escape(pattern[i])
            i += 1
    return re.fullmatch(regex, path) is not None


def any_match(path: str, patterns: tuple[str, ...]) -> bool:
    return any(matches(path, pattern) for pattern in patterns)


def is_manifest(path: str) -> bool:
    return pathlib.PurePosixPath(path).name in MANIFESTS


# ── the workspace ────────────────────────────────────────────────────────────────────────────────


class Workspace:
    """The members (name → directory) and who depends on whom, read from the manifests."""

    def __init__(self, root: pathlib.Path) -> None:
        manifest = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
        workspace = manifest.get("workspace", {})
        excluded = {(root / path).resolve() for path in workspace.get("exclude", [])}
        self.members: dict[str, str] = {}
        manifests: dict[str, dict] = {}
        for pattern in workspace.get("members", []):
            for directory in sorted(root.glob(pattern)):
                path = directory / "Cargo.toml"
                if directory.resolve() in excluded or not path.is_file():
                    continue
                doc = tomllib.loads(path.read_text(encoding="utf-8"))
                name = doc.get("package", {}).get("name")
                if isinstance(name, str):
                    self.members[name] = directory.relative_to(root).as_posix()
                    manifests[name] = doc
        by_dir = {directory: name for name, directory in self.members.items()}
        shared = workspace.get("dependencies", {})
        self.dependents: dict[str, set[str]] = {name: set() for name in self.members}
        self.build_dependents: dict[str, set[str]] = {name: set() for name in self.members}
        for name, doc in manifests.items():
            for key, value, dev in dependencies(doc):
                base = pathlib.PurePosixPath(self.members[name])
                if isinstance(value, dict) and value.get("workspace") is True:
                    value, base = shared.get(key, {}), pathlib.PurePosixPath(".")
                if not isinstance(value, dict) or "path" not in value:
                    continue
                target = normalize(base / value["path"])
                if target in by_dir:
                    self.dependents[by_dir[target]].add(name)
                    if not dev:
                        self.build_dependents[by_dir[target]].add(name)

    def crate_of(self, path: str) -> str | None:
        best = None
        for name, directory in self.members.items():
            if path.startswith(directory + "/") and (best is None or len(directory) > len(self.members[best])):
                best = name
        return best

    def affected(self, seeds: set[str], dev: bool = True) -> set[str]:
        """`seeds` and every member depending on one, transitively (dev-dependencies too, unless
        `dev` is false)."""
        edges = self.dependents if dev else self.build_dependents
        found = set(seeds)
        queue = list(seeds)
        while queue:
            for dependent in edges.get(queue.pop(), ()):
                if dependent not in found:
                    found.add(dependent)
                    queue.append(dependent)
        return found


def normalize(path: pathlib.PurePosixPath) -> str:
    parts: list[str] = []
    for part in path.parts:
        if part == "..":
            if parts:
                parts.pop()
        elif part != ".":
            parts.append(part)
    return "/".join(parts)


def dependencies(doc: dict) -> list[tuple[str, object, bool]]:
    """Every dependency entry of a manifest, normal, dev and build, per target too: (key, value,
    whether it is a dev-dependency)."""
    tables = [(doc.get(name), name == "dev-dependencies") for name in DEPENDENCY_TABLES]
    targets = doc.get("target")
    if isinstance(targets, dict):
        for target in targets.values():
            if isinstance(target, dict):
                tables += [(target.get(name), name == "dev-dependencies") for name in DEPENDENCY_TABLES]
    return [(key, value, dev) for table, dev in tables if isinstance(table, dict) for key, value in table.items()]


# ── versions-only manifests ──────────────────────────────────────────────────────────────────────


def blank_dependency(key: str, value: object, members: set[str]) -> object:
    name = value.get("package", key) if isinstance(value, dict) else key
    if name not in members:
        return value
    if isinstance(value, str):
        return BLANK
    if isinstance(value, dict) and "version" in value:
        return {**value, "version": BLANK}
    return value


def blank_manifest(doc: dict, members: set[str]) -> dict:
    """A `Cargo.toml` with its own version blanked if it is a member, and every version
    requirement that names a member."""
    doc = copy.deepcopy(doc)
    package = doc.get("package")
    if isinstance(package, dict) and package.get("name") in members and isinstance(package.get("version"), str):
        package["version"] = BLANK
    tables = [doc.get(name) for name in DEPENDENCY_TABLES]
    workspace = doc.get("workspace")
    if isinstance(workspace, dict):
        tables.append(workspace.get("dependencies"))
    targets = doc.get("target")
    if isinstance(targets, dict):
        for target in targets.values():
            if isinstance(target, dict):
                tables += [target.get(name) for name in DEPENDENCY_TABLES]
    for table in tables:
        if isinstance(table, dict):
            for key, value in table.items():
                table[key] = blank_dependency(key, value, members)
    return doc


def blank_lock(doc: dict, members: set[str]) -> dict:
    """A `Cargo.lock` with the versions of the members' own entries blanked, and the version in
    every dependency string naming a member."""
    doc = copy.deepcopy(doc)
    for package in doc.get("package", []):
        if not isinstance(package, dict):
            continue
        if package.get("name") in members and "source" not in package:
            package["version"] = BLANK
        dependencies = package.get("dependencies")
        if isinstance(dependencies, list):
            package["dependencies"] = [
                dep.split(" ", 1)[0] if isinstance(dep, str) and dep.split(" ", 1)[0] in members else dep
                for dep in dependencies
            ]
    return doc


def versions_only(path: str, base: bytes | None, head: bytes | None, members: set[str]) -> bool:
    """Whether a manifest or lock differs between `base` and `head` in members' versions alone."""
    if base is None or head is None or not members:
        return False
    try:
        before = tomllib.loads(base.decode("utf-8"))
        after = tomllib.loads(head.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError):
        return False
    blank = blank_lock if path.endswith("Cargo.lock") else blank_manifest
    return blank(before, members) == blank(after, members)


# ── the scripts CI runs ──────────────────────────────────────────────────────────────────────────


def workflow_jobs(text: str) -> dict[str, str]:
    """A workflow's jobs, each key with the text of its block (two-space job keys under `jobs:`)."""
    jobs: dict[str, list[str]] = {}
    current = None
    inside = False
    for line in text.splitlines():
        if re.match(r"^jobs:\s*$", line):
            inside = True
            continue
        if inside and re.match(r"^\S", line):
            inside = False
            current = None
        if not inside:
            continue
        key = re.match(r"^  ([A-Za-z0-9_-]+):\s*$", line)
        if key:
            current = key.group(1)
            jobs[current] = []
        elif current is not None:
            jobs[current].append(line)
    return {key: "\n".join(lines) for key, lines in jobs.items()}


def code_text(name: str, text: str) -> str:
    """A script or workflow without its whole-line comments and Python docstrings: a name
    mentioned in prose is not a call."""
    if name.endswith(".py"):
        text = re.sub(r'(?s)"""(.*?)"""', "", text)
    return "\n".join(line for line in text.splitlines() if not line.lstrip().startswith("#"))


def ci_scripts(root: pathlib.Path) -> dict[str, set[str]]:
    """Each `.github/scripts` entry (first segment under it) CI runs, mapped to the jobs a change to
    it runs (`"*"` for everything). A workflow job or an action runs a script it names by path
    (`.github/scripts/<name>`); a script runs another it names by file name (or a directory with a
    trailing `/`), or a Python module it imports. Comments and docstrings name nothing."""
    scripts_dir = root / SCRIPTS
    if not scripts_dir.is_dir():
        return {}
    entries = {entry.name: entry for entry in scripts_dir.iterdir() if entry.name != "__pycache__"}

    def by_path(text: str) -> set[str]:
        return {name for name in entries if re.search(rf"\.github/scripts/{re.escape(name)}\b", text)}

    def by_script(text: str) -> set[str]:
        found = set()
        for name, entry in entries.items():
            spelled = re.escape(name) + ("/" if entry.is_dir() else r"\b")
            stem = name[:-3] if name.endswith(".py") else None
            imported = stem and re.search(rf"(?m)^\s*(?:import|from)\s+{re.escape(stem)}\b", text)
            if re.search(rf"(?<![\w.-]){spelled}", text) or imported:
                found.add(name)
        return found

    def text_of(path: pathlib.Path) -> str:
        if path.is_dir():
            return "\n".join(text_of(p) for p in sorted(path.rglob("*")) if p.is_file())
        return code_text(path.name, path.read_text(encoding="utf-8", errors="replace"))

    named: dict[str, set[str]] = {}

    def add(found: set[str], job: str) -> None:
        for name in found:
            named.setdefault(name, set()).add(job)

    actions = root / ".github/actions"
    if actions.is_dir():
        add(by_path(text_of(actions)), "*")
    workflows = root / ".github/workflows"
    if workflows.is_dir():
        for workflow in sorted(workflows.iterdir()):
            if not workflow.is_file():
                continue
            for job, block in workflow_jobs(text_of(workflow)).items():
                key = (workflow.name, job)
                if key in WORKFLOW_JOBS:
                    add(by_path(block), WORKFLOW_JOBS[key])
                elif workflow.name in UNGATED_WORKFLOWS:
                    add(by_path(block), "scripts")
                else:
                    add(by_path(block), "*")
    queue = list(named)
    while queue:
        name = queue.pop()
        if entries[name].is_dir():
            continue
        for called in by_script(text_of(entries[name])) - {name}:
            before = set(named.get(called, set()))
            named.setdefault(called, set()).update(named[name])
            if named[called] != before:
                queue.append(called)
    return named


# ── placing a change ─────────────────────────────────────────────────────────────────────────────


class Placer:
    def __init__(self, root: pathlib.Path, base_text: Callable[[str], bytes | None] | None) -> None:
        self.root = root
        self.base_text = base_text
        self.scripts = ci_scripts(root)
        self.workspace = Workspace(root)

    def script_jobs(self, path: str) -> set[str]:
        if not path.startswith(SCRIPTS):
            return set()
        return self.scripts.get(path[len(SCRIPTS):].split("/", 1)[0], set())

    def place(self, path: str, modified: bool) -> Place:
        reads = [read for read in RUST_READS if any_match(path, read.reads)]
        built = frozenset(read.package for read in reads if read.filter is None)
        tested = frozenset((read.package, read.filter) for read in reads if read.filter is not None)
        readers = ", ".join(f"`{read.package}`" for read in reads)
        if any_match(path, EVERYTHING):
            return Place("steers every build or run", everything=True)
        if "*" in self.script_jobs(path):
            return Place("a script a Rust job runs", everything=True)
        crate = None if any_match(path, NOTHING_RUST) else self.workspace.crate_of(path)
        if is_manifest(path) and (path in MANIFESTS or crate is not None):
            members = set(self.workspace.members)
            head = (self.root / path).read_bytes() if (self.root / path).is_file() else None
            base = self.base_text(path) if self.base_text else None
            if modified and versions_only(path, base, head, members):
                return Place("only workspace members' versions moved", lock_check=True)
            if path in MANIFESTS:
                return Place("the workspace's manifest or lock", everything=True, lock_check=True)
        if pathlib.PurePosixPath(path).name == "CHANGELOG.md":
            return Place("a changelog the bump pull request writes; no build or test reads one")
        if crate is not None:
            why = f"in `{crate}`" + (f", read by {readers}" if readers else "")
            return Place(why, crates=frozenset({crate}) | built, tests=tested, lock_check=is_manifest(path))
        if reads:
            return Place(f"read by {readers}", crates=built, tests=tested)
        if self.script_jobs(path):
            return Place("a script CI runs")
        if any_match(path, NOTHING_RUST):
            return Place("no crate reads it")
        return Place("unplaced", everything=True, unplaced=True)


def classify(
    event: str,
    changes: list[Change] | None,
    root: pathlib.Path,
    base_ref: str | None,
    default_branch: str | None,
    base_text: Callable[[str], bytes | None] | None = None,
) -> Plan:
    if event not in ("pull_request", "push"):
        return everything(f"a `{event}` run checks everything")
    if not base_ref or not default_branch:
        return everything("the base branch or the default branch is unknown")
    if base_ref != default_branch:
        return everything(f"the base is `{base_ref}`, not the default branch `{default_branch}`")
    if changes is None:
        return everything("the change set could not be read")
    if not changes:
        return everything("the diff is empty")
    try:
        placer = Placer(root, base_text)
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError, KeyError) as error:
        return everything(f"the workspace could not be read ({error})")

    plan = Plan(everything=False, reason="")
    seeds: set[str] = set()
    paths: list[str] = []
    for change in changes:
        sides = [(change.path, change.status == "M")]
        if change.old is not None:
            sides.append((change.old, False))
        for path, modified in sides:
            place = placer.place(path, modified)
            plan.places.append((path, place))
            paths.append(path)
            seeds |= place.crates
            plan.tests |= place.tests
            plan.lock_check = plan.lock_check or place.lock_check
            if place.everything and not plan.everything:
                plan.everything = True
                plan.reason = f"`{path}`: {place.why}"
    if plan.everything:
        plan.affected = plan.built = set(placer.workspace.members)
        plan.tests = set()
        return plan
    removed = any(change.status in ("D", "R") for change in changes)
    if removed:
        plan.tests.add((AGENT_DOCS.package, AGENT_DOCS.filter or "all()"))
    plan.affected = placer.workspace.affected(seeds)
    plan.built = placer.workspace.affected(seeds, dev=False)
    plan.tests = {(p, f) for p, f in plan.tests if p not in plan.affected}
    added = any(change.status != "M" for change in changes)

    for job in JOBS:
        verdict = None
        if job == "test" and (plan.affected or plan.tests):
            ran = [f"{len(plan.affected)} crate(s) affected"] if plan.affected else []
            ran += [f"{len(plan.tests)} test selection(s) read what changed"] if plan.tests else []
            verdict = (True, ", ".join(ran))
        elif job in CRATE_JOBS:
            reached = plan.built if job in BUILDS_NO_TESTS else plan.affected
            hit = sorted(reached.intersection(CRATE_JOBS[job]))
            if hit:
                verdict = (True, "affects " + ", ".join(f"`{c}`" for c in hit))
        if verdict is None and job in PATH_JOBS:
            hit = next((p for p in paths if any_match(p, PATH_JOBS[job])), None)
            if hit is not None:
                verdict = (True, f"`{hit}` changed")
            elif (job == "manual" and removed) or (job == "scripts" and added):
                verdict = (True, "a file was added, removed or renamed")
        if verdict is None:
            hit = next((p for p in paths if job in placer.script_jobs(p)), None)
            if hit is not None:
                verdict = (True, f"`{hit}`, a script of this job, changed")
        plan.runs[job] = verdict or (False, "nothing it checks changed")
    return plan


# ── output ───────────────────────────────────────────────────────────────────────────────────────


def git_base_text(root: pathlib.Path, rev: str) -> Callable[[str], bytes | None]:
    def read(path: str) -> bytes | None:
        shown = subprocess.run(["git", "-C", str(root), "show", f"{rev}:{path}"], capture_output=True)
        return shown.stdout if shown.returncode == 0 else None

    return read


def parse_name_status(raw: bytes) -> list[Change]:
    """`git diff --name-status -z [-M]`: `S\\0path\\0`, or `R<score>\\0old\\0new\\0` for a rename or copy."""
    fields = raw.decode("utf-8").split("\0")
    if fields and fields[-1] == "":
        fields.pop()
    changes = []
    i = 0
    while i < len(fields):
        status = fields[i]
        if not re.fullmatch(r"[ACDMRTUXB][0-9]*", status):
            raise ValueError(f"not a status: {status!r}")
        letter = status[0]
        if letter in "RC":
            if i + 2 >= len(fields):
                raise ValueError(f"truncated {letter} entry")
            changes.append(Change(letter, fields[i + 2], fields[i + 1]))
            i += 3
        else:
            if i + 1 >= len(fields):
                raise ValueError(f"truncated {letter} entry")
            changes.append(Change(letter, fields[i + 1]))
            i += 2
    return changes


def outputs(plan: Plan, job: str) -> str:
    lines = []
    if job == "test" and not plan.everything:
        built = sorted(plan.affected | {package for package, _ in plan.tests})
        lines.append(f"packages={' '.join(sorted(plan.affected)) or 'none'}")
        lines.append(f"tests={plan.test_filter}")
        lines.append(f"archive={' '.join(f'-p {p}' for p in built)}")
        lines.append(f"crates={str(bool(plan.affected)).lower()}")
    if job == "test":
        lines.append(f"lock_check={str(plan.everything or plan.lock_check).lower()}")
    # `run` last: a write cut short never leaves `false` behind without the rest.
    lines.append(f"run={str(plan.run(job)).lower()}")
    return "".join(line + "\n" for line in lines)


def summary(plan: Plan, job: str) -> str:
    if plan.everything:
        text = f"**Everything runs**: {plan.reason}.\n"
    elif plan.run(job):
        text = f"**Runs**: {plan.why(job)}.\n"
    else:
        text = f"**Skipped** ({plan.why(job)}): {SKIPPED[job]}.\n"
    if job != "test" or not plan.places:
        return text
    text += "\n| Changed file | Placed |\n| --- | --- |\n"
    for path, place in plan.places:
        text += f"| `{path}` | {place.why}{' **(unplaced)**' if place.unplaced else ''} |\n"
    crates = ", ".join(f"`{c}`" for c in sorted(plan.affected)) or "none"
    text += f"\nAffected crates: {crates}.\n"
    if plan.tests:
        text += f"\nTests that read what changed: `{plan.test_filter}`.\n"
    lock = "runs" if plan.everything or plan.lock_check else "skipped (no manifest changed)"
    text += f"\nLock check (`cargo metadata --locked`): {lock}.\n"
    text += "\n| Job | | Why |\n| --- | --- | --- |\n"
    text += "".join(f"| {j} | {'runs' if plan.run(j) else 'skipped'} | {plan.why(j)} |\n" for j in JOBS)
    return text


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("--event", required=True)
    parser.add_argument("--job", required=True, choices=sorted(SKIPPED))
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--changes", type=pathlib.Path, help="git diff --name-status -z -M output")
    source.add_argument("--unknown", action="store_true", help="the diff could not be taken")
    parser.add_argument("--base-ref", help="the base branch (a pull request's, or the pushed branch)")
    parser.add_argument("--default-branch", help="the repository's default branch")
    parser.add_argument("--root", type=pathlib.Path, default=pathlib.Path("."))
    parser.add_argument("--base-rev", default="HEAD^1", help="the revision a manifest is compared with")
    parser.add_argument("--output", type=pathlib.Path)
    parser.add_argument("--summary", type=pathlib.Path)
    args = parser.parse_args(argv)

    changes = None
    if args.changes is not None and not args.unknown:
        try:
            changes = parse_name_status(args.changes.read_bytes())
        except (OSError, ValueError, UnicodeDecodeError) as error:
            print(f"::warning::cannot read the change set ({error}); running everything", file=sys.stderr)
    plan = classify(
        args.event, changes, args.root, args.base_ref, args.default_branch, git_base_text(args.root, args.base_rev)
    )

    text = outputs(plan, args.job)
    if args.output:
        with args.output.open("a", encoding="utf-8") as out:
            out.write(text)
    else:
        sys.stdout.write(text)
    if args.summary:
        with args.summary.open("a", encoding="utf-8") as out:
            out.write(summary(plan, args.job))
    print(f"{args.job}: {'runs' if plan.run(args.job) else 'skipped'}: {plan.why(args.job)}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
