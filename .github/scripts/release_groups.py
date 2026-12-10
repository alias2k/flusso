#!/usr/bin/env python3
"""The release groups, and the rules every release workflow shares (issue #529).

    release_groups.py check-line --ref <dispatch ref> [--ref-type branch|tag]
    release_groups.py pending --metadata <file> [--group <group>] [--root <repo>] [--output <file>]
    release_groups.py wait-checks --repo <owner/name> --branch <branch> --sha <sha> --minutes <n>
    release_groups.py check-tag --tag <tag> --sha <sha> --rules <file> --check-runs <file>
                                --metadata <file> [--releasing <group>]... [--root <repo>]
                                [--line-ref <ref>] [--report] [--output <file>]
    release_groups.py summary --tag <tag>... --sha <sha> [--root <repo>]
    release_groups.py group-tag --tag <tag> --sha <sha> --tagger-name <name> --tagger-email <email>
                                --note <text> [--root <repo>]
    release_groups.py made-by-button --tag <tag> [--root <repo>]
    release_groups.py report --tag <tag>... --repo <owner/name> [--root <repo>]
    release_groups.py bump-pull --prs <file> --repo <owner/name> --line <release/X.Y> --app <slug>
    release_groups.py check-bump --line <release/X.Y> --head <sha> --tip <sha> [--root <repo>]
    release_groups.py publish-plan --group <group>... --metadata <file> [--root <repo>] [--output <file>]
    release_groups.py aftermath --tag <tag>... --sha <sha> --tip <sha> [--root <repo>]
    release_groups.py cut-plan --ref <ref> --default-branch <name> --release-lines <listing> [--root <repo>]
    release_groups.py next-minor --version <X.Y.0> [--root <repo>]
    release_groups.py no-bump-owed --line <release/X.Y> --tip <sha> [--last-run <url>] [--root <repo>]
    release_groups.py own-pull --prs <file> --repo <owner/name> --head <branch> --base <branch> --app <slug>
    release_groups.py check-move --head <sha> --tip <sha> --version <X.Y.0> [--root <repo>]
    release_groups.py checks-passed --rules <file> --check-runs <file> --sha <sha>
    release_groups.py tag-and-release --group <group> --version <version> --sha <sha>
                                      --tagger-name <name> --tagger-email <email> [--root <repo>]
    release_groups.py latest --prefix <tag prefix> --version <version>      (tag names on stdin)
    release_groups.py manual-tags                                           (tag names on stdin)
    release_groups.py schema-tags                                           (tag names on stdin)
    release_groups.py prerelease --ref <git ref> --sha <sha> [--root <repo>] [--force] [--output <file>]
    release_groups.py set-version <crate> <version> [--root <repo>]

How a release happens is owned by `docs/src/contribute/releasing.md`. This module owns the rules:

- **The groups** are read from `release-groups.toml`; a group's crates share one version.
- **A release is a group tag**, `<group>-v<X.Y.Z>`, on a commit of `release/X.Y` whose group
  manifests hold that version and whose required checks passed (`check-tag`). A pre-release tag
  (`-rc.N`) is no release. A version is made of one commit: a crate already on crates.io, or
  already tagged, from another commit refuses the tag (a fix needing new code is the next patch).
- **The button** ("Release a line", `release-line.yml`) merges the line's bump pull request only
  when it is the release App's own, from this repository (`bump_pull`), one commit on the line's
  tip holding exactly what the bump script writes there (`check_bump`); then releases every group
  the line has pending (`pending`: a crate of its manifest version not on crates.io, or a crate
  tag missing) through the same `check-tag` and publish plan a hand-pushed tag runs; the group
  tags it pushes carry `BUTTON_TRAILER`, so `publish.yml` leaves them to it (`made_by_button`).
  Nothing here publishes: the workflow runs `cargo publish` itself (`publish_plan` names the crates).
- **Cutting a line** ("Cut a release line", `cut-line.yml`): `cut_plan` reads the minor from
  `main`'s manifests, `next_minor` moves `main` to the next one.
- **Publish order** is the dependency graph of `cargo metadata` (every kind of dependency that
  carries a version requirement, since `cargo publish` keeps those), ties broken by the order in
  `release-groups.toml` (`publish_order`). A crate version already in the registry is skipped, so
  a failed run can be re-run.
- **"Latest" follows the highest version**, never the newest tag: the GitHub "latest release" and
  the Docker `latest` tag (`is_latest`), the manual at the site root (`manual_candidates`: the
  highest `major.minor`, newest tag inside it), the editor schemas' `latest` and `v<minor>`
  aliases (`schema_order`).
- **Nightly and candidates** (`prerelease`): `main` builds `<cli version>-nightly`, a
  `release/X.Y` builds the next cli patch of its line as `-rc`. Neither touches crates.io. A
  nightly counts as built only when its published pre-release, at this commit, has assets.

Needs Python 3.11 or later (`tomllib`); an older one stops at once with a message saying so.
`test_workflow_python.py` fails when a workflow job runs a script that needs it on a runner
without it.

The other release scripts import this module: `check-release-trains.py` (the version rules on
every CI run) and `release-bump.py` (the bump pull request).
"""
import argparse
import dataclasses
import datetime
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time

MINIMUM_PYTHON = (3, 11)
if sys.version_info < MINIMUM_PYTHON:
    sys.exit(
        f"{pathlib.Path(sys.argv[0]).name} needs Python {MINIMUM_PYTHON[0]}.{MINIMUM_PYTHON[1]} or later "
        f"(tomllib); this is {sys.version.split()[0]}. In a workflow, run actions/setup-python first."
    )

import io  # noqa: E402
import tarfile  # noqa: E402
import tomllib  # noqa: E402
import urllib.error  # noqa: E402
import urllib.request  # noqa: E402

ROOT = pathlib.Path(__file__).resolve().parents[2]
GROUPS_FILE = "release-groups.toml"
DEFAULT_BRANCH = "main"
# The dashboard image is built from the cli's release tags and tagged with its version, so the
# dashboard chart's `appVersion` (the image tag it runs by default) moves with `flusso-cli`.
DASHBOARD_CHART = "deploy/helm/flusso-dashboard/Chart.yaml"
DASHBOARD_RIDES_ON = "flusso-cli"
APP_VERSION = re.compile(r'(?m)^(appVersion:[ \t]*)"?([^"\s]*)"?[ \t]*$')
LINE_BRANCH = re.compile(r"^release/(?P<major>0|[1-9]\d*)\.(?P<minor>0|[1-9]\d*)$")
# The crate whose GitHub release carries the binaries; only its release may be "latest".
BINARY_CRATE = "flusso-cli"
# The crates whose tags redeploy the manual (pages.yml), one per group.
MANUAL_TAG_PREFIXES = ("flusso-config-v", "flusso-cli-v", "flusso-query-v")
SCHEMA_TAG_PREFIXES = ("flusso-schema-index-yaml-v", "flusso-config-v")
# A check run that ended in one of these satisfies a required check, as it does for a merge.
PASSING_CONCLUSIONS = {"success", "neutral", "skipped"}
# The sparse crates.io index and its download host; `RELEASE_INDEX_URL` and `RELEASE_DOWNLOAD_URL`
# point the tests at local copies.
CRATES_INDEX = "https://index.crates.io"
CRATES_DOWNLOAD = "https://static.crates.io/crates"
# The trailer of a group tag the button pushed: `publish.yml` publishes nothing for such a tag.
BUTTON_TRAILER = "Released-by: release-line.yml"
NIGHTLY = "nightly"
CANDIDATE = "rc"

_VERSION = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z.-]+))?$")


class Refused(Exception):
    """A rule this release breaks; the message says which and what to do."""


class CommandFailed(Exception):
    """A command the release ran failed; the message carries its own output."""


@dataclasses.dataclass(frozen=True)
class Version:
    """A `major.minor.patch[-pre]` version, ordered as semver orders it (a pre-release first)."""

    major: int
    minor: int
    patch: int
    pre: str = ""

    @staticmethod
    def parse(text: str) -> "Version | None":
        found = _VERSION.match(text.strip())
        if not found:
            return None
        major, minor, patch, pre = found.groups()
        return Version(int(major), int(minor), int(patch), pre or "")

    @property
    def line(self) -> tuple[int, int]:
        return (self.major, self.minor)

    @property
    def stable(self) -> bool:
        return not self.pre

    def next_patch(self) -> "Version":
        return Version(self.major, self.minor, self.patch + 1)

    def key(self) -> tuple:
        return (self.major, self.minor, self.patch, self.pre == "", self.pre)

    def __lt__(self, other: "Version") -> bool:
        return self.key() < other.key()

    def __le__(self, other: "Version") -> bool:
        return self.key() <= other.key()

    def __gt__(self, other: "Version") -> bool:
        return self.key() > other.key()

    def __ge__(self, other: "Version") -> bool:
        return self.key() >= other.key()

    def __str__(self) -> str:
        return f"{self.major}.{self.minor}.{self.patch}" + (f"-{self.pre}" if self.pre else "")


def line_text(line: tuple[int, int]) -> str:
    return f"{line[0]}.{line[1]}"


# ─── the workspace ────────────────────────────────────────────────────────────


@dataclasses.dataclass(frozen=True)
class Crate:
    name: str
    version: str
    publishes: bool
    directory: pathlib.Path


def read_toml(path: pathlib.Path) -> dict:
    with path.open("rb") as file:
        return tomllib.load(file)


def member_dirs(root: pathlib.Path, workspace: dict) -> list[pathlib.Path]:
    excluded = {(root / path).resolve() for path in workspace.get("exclude", [])}
    found: dict[pathlib.Path, None] = {}
    for pattern in workspace.get("members", []):
        for path in sorted(root.glob(pattern)):
            path = path.resolve()
            if path not in excluded and (path / "Cargo.toml").is_file():
                found[path] = None
    return list(found)


def crates(root: pathlib.Path) -> dict[str, Crate]:
    """Every workspace crate by name. A version inherited from the workspace reads `[workspace.package]`."""
    manifest = read_toml(root / "Cargo.toml")
    workspace = manifest.get("workspace", {})
    shared_version = workspace.get("package", {}).get("version")
    found = {}
    for directory in member_dirs(root, workspace):
        package = read_toml(directory / "Cargo.toml").get("package", {})
        version = package.get("version")
        if isinstance(version, dict) and version.get("workspace"):
            version = shared_version
        publish = package.get("publish", True)
        found[package["name"]] = Crate(
            package["name"], version, publish is not False and publish != [], directory
        )
    return found


def groups(root: pathlib.Path) -> dict[str, list[str]]:
    """Every group of `release-groups.toml`, mapped to its crates in file order."""
    listed = read_toml(root / GROUPS_FILE).get("groups", {})
    return {name: list(group.get("crates", [])) for name, group in listed.items()}


def group_of(trains: dict[str, list[str]], crate: str) -> str | None:
    return next((group for group, names in trains.items() if crate in names), None)


# ─── tags ─────────────────────────────────────────────────────────────────────


def tag_names(text: str) -> list[str]:
    """Tag names from `git tag`, `git for-each-ref` or `git ls-remote` output, in input order."""
    names = []
    for line in text.splitlines():
        if not line.strip():
            continue
        name = line.split()[-1].removeprefix("refs/tags/").removesuffix("^{}")
        if name not in names:
            names.append(name)
    return names


def tag_commits(ls_remote: str) -> dict[str, set[str]]:
    """Each tag of `git ls-remote --tags` output, with the objects it names (the commit included)."""
    found: dict[str, set[str]] = {}
    for line in ls_remote.splitlines():
        parts = line.split()
        if len(parts) == 2:
            name = parts[1].removeprefix("refs/tags/").removesuffix("^{}")
            found.setdefault(name, set()).add(parts[0])
    return found


def crate_tag(crate: str, version: Version | str) -> str:
    return f"{crate}-v{version}"


def tagged_versions(tags: list[str], prefix: str) -> list[tuple[str, Version]]:
    """The tags starting with `prefix` that end in a version, with that version, in input order."""
    found = []
    for tag in tags:
        if tag.startswith(prefix):
            version = Version.parse(tag.removeprefix(prefix))
            if version is not None:
                found.append((tag, version))
    return found


def parse_group_tag(tag: str, trains: dict[str, list[str]]) -> tuple[str, Version]:
    """The group and version a group tag names. Refuses another tag, and a pre-release one."""
    group, sep, text = tag.partition("-v")
    if not sep or group not in trains:
        known = ", ".join(f"`{name}-vX.Y.Z`" for name in trains)
        raise Refused(f"`{tag}` is not a group tag; a release is one of {known}")
    version = Version.parse(text)
    if version is None:
        raise Refused(f"`{tag}` names no version `X.Y.Z`")
    if not version.stable:
        raise Refused(f"`{tag}` is a pre-release; only a plain `X.Y.Z` tag releases")
    return group, version


def is_latest(version: Version, tags: list[str], prefix: str) -> bool:
    """Whether `version` is at least the highest stable version tagged under `prefix`.

    >>> is_latest(Version.parse("0.18.2"), ["flusso-cli-v0.18.1", "flusso-cli-v0.19.0"], "flusso-cli-v")
    False
    >>> is_latest(Version.parse("0.19.1"), ["flusso-cli-v0.19.0", "flusso-cli-v0.20.0-nightly"], "flusso-cli-v")
    True
    """
    if not version.stable:
        return False
    stable = [found for _, found in tagged_versions(tags, prefix) if found.stable]
    return all(version >= other for other in stable)


def manual_candidates(tags_newest_first: list[str]) -> list[str]:
    """The release tags the site root may be built from, best first.

    The highest `major.minor` released by any group wins, so a patch of an older line never
    moves the root; inside one line the newest tag wins, since `docs/` is not part of any crate
    and the newest tag carries the newest manual.

    >>> manual_candidates(["flusso-cli-v0.18.2", "flusso-query-v0.19.1", "flusso-config-v0.19.0"])
    ['flusso-query-v0.19.1', 'flusso-config-v0.19.0', 'flusso-cli-v0.18.2']
    """
    found = [
        (tag, version)
        for prefix in MANUAL_TAG_PREFIXES
        for tag, version in tagged_versions(tags_newest_first, prefix)
        if version.stable
    ]
    position = {tag: index for index, tag in enumerate(tags_newest_first)}
    found.sort(key=lambda item: (tuple(-part for part in item[1].line), position[item[0]]))
    return [tag for tag, _ in found]


def schema_order(tags: list[str]) -> list[str]:
    """The schema release tags in ascending version order, so the last of a minor is its highest patch.

    >>> schema_order(["flusso-config-v0.19.0", "flusso-schema-index-yaml-v0.15.1", "flusso-config-v0.18.2"])
    ['flusso-schema-index-yaml-v0.15.1', 'flusso-config-v0.18.2', 'flusso-config-v0.19.0']
    """
    found = [
        (tag, version)
        for prefix in SCHEMA_TAG_PREFIXES
        for tag, version in tagged_versions(tags, prefix)
        if version.stable
    ]
    found.sort(key=lambda item: item[1].key())
    return [tag for tag, _ in found]


# ─── git ──────────────────────────────────────────────────────────────────────


def git(root: pathlib.Path, *args: str, check: bool = True, env: dict | None = None) -> subprocess.CompletedProcess:
    """Run git in `root`, `env` laid over the environment; with `check`, a failure raises
    `CommandFailed` carrying git's own message."""
    done = subprocess.run(
        ["git", "-C", str(root), *args], capture_output=True, text=True, env={**os.environ, **(env or {})}
    )
    if check and done.returncode != 0:
        output = (done.stderr or done.stdout).strip()
        raise CommandFailed(f"`git {' '.join(args)}` failed ({done.returncode}): {output}")
    return done


def is_ancestor(root: pathlib.Path, commit: str, ref: str) -> bool:
    return git(root, "merge-base", "--is-ancestor", commit, ref, check=False).returncode == 0


# ─── the version rules ────────────────────────────────────────────────────────


def release_lines(text: str) -> list[tuple[int, int]]:
    """The `release/X.Y` lines named in `text`: branch names, or `git ls-remote --heads` output."""
    found = []
    for word in text.split():
        line = LINE_BRANCH.match(word.removeprefix("refs/heads/"))
        if line and (int(line["major"]), int(line["minor"])) not in found:
            found.append((int(line["major"]), int(line["minor"])))
    return sorted(found)


def problems(
    root: pathlib.Path,
    branch: str | None = None,
    default_branch: str = DEFAULT_BRANCH,
    lines: list[tuple[int, int]] | None = None,
) -> list[str]:
    """Every way the manifests break the version rules, one line each; empty when they hold.

    Always: a group's crates share a version, the groups share `major.minor`, and every
    publishable crate is in a group. On `release/X.Y` every publishable crate is `X.Y.*`. On the
    default branch, with release lines `lines`, every publishable crate is on the newest line's
    major at the next minor.
    """
    workspace = crates(root)
    trains = groups(root)
    found = []

    grouped = {name for names in trains.values() for name in names}
    for name, crate in sorted(workspace.items()):
        if crate.publishes and name not in grouped:
            found.append(
                f"{name} {crate.version} publishes but is in no group of {GROUPS_FILE}; add it to its group"
            )

    group_versions: dict[str, str] = {}
    for group, names in trains.items():
        versions = {}
        for name in names:
            if name not in workspace:
                found.append(f"{name} is in group {group!r} but is no workspace crate")
            else:
                versions[name] = workspace[name].version
        if len(set(versions.values())) > 1:
            listed = ", ".join(f"{name} {version}" for name, version in versions.items())
            found.append(f"group {group!r} disagrees within itself: {listed}")
        elif versions:
            group_versions[group] = next(iter(versions.values()))

    if len({".".join(version.split(".")[:2]) for version in group_versions.values()}) > 1:
        listed = ", ".join(f"{group} {version}" for group, version in group_versions.items())
        found.append(
            f"the groups differ in major.minor: {listed}; bump every group's manifests to the "
            "highest minor's .0 (patches may differ)"
        )

    publishable = {name: Version.parse(crate.version or "") for name, crate in workspace.items() if crate.publishes}
    on_line = LINE_BRANCH.match(branch or "")
    if on_line:
        wanted = (int(on_line["major"]), int(on_line["minor"]))
        off = [f"{name} {workspace[name].version}" for name, version in sorted(publishable.items())
               if version is None or version.line != wanted]
        if off:
            found.append(
                f"on `{branch}` every publishable crate is {line_text(wanted)}.*, but: {', '.join(off)}; "
                "only the patch moves on a release line"
            )
    elif branch == default_branch and lines:
        newest = max(lines)
        off = [f"{name} {workspace[name].version}" for name, version in sorted(publishable.items())
               if version is None or version.line != (newest[0], newest[1] + 1)]
        if off:
            found.append(
                f"`release/{line_text(newest)}` is the newest line, so `{default_branch}` holds "
                f"{newest[0]}.{newest[1] + 1}.*, but: {', '.join(off)}; bump `{default_branch}` to "
                f"{newest[0]}.{newest[1] + 1}.0 (a major release changes this rule first)"
            )
    chart = root / DASHBOARD_CHART
    if chart.is_file() and DASHBOARD_RIDES_ON in workspace:
        cli = workspace[DASHBOARD_RIDES_ON].version
        held = APP_VERSION.search(chart.read_text())
        if held is None or held.group(2) != cli:
            found.append(
                f"{DASHBOARD_CHART}'s appVersion is {held.group(2) if held else 'missing'}, but "
                f"{DASHBOARD_RIDES_ON} is {cli}: the dashboard image is tagged with the cli's version, "
                f"so set appVersion to \"{cli}\""
            )
    return found


# ─── refusals ─────────────────────────────────────────────────────────────────


def required_checks(rules: list[dict]) -> list[tuple[str, int | None]]:
    """The required status checks of a branch's rules (`GET /repos/{repo}/rules/branches/{branch}`)."""
    found = []
    for rule in rules:
        if rule.get("type") != "required_status_checks":
            continue
        for check in (rule.get("parameters") or {}).get("required_status_checks", []):
            entry = (check["context"], check.get("integration_id"))
            if entry not in found:
                found.append(entry)
    return found


def read_check_runs(text: str) -> list[dict]:
    """Check runs from the API: one response object, a list of pages, or one run per line."""
    text = text.strip()
    if not text:
        return []
    try:
        parsed = json.loads(text)
    except json.JSONDecodeError:
        return [json.loads(line) for line in text.splitlines() if line.strip()]
    pages = parsed if isinstance(parsed, list) else [parsed]
    runs = []
    for page in pages:
        if isinstance(page, dict) and "check_runs" in page:
            runs.extend(page["check_runs"])
        elif isinstance(page, dict):
            runs.append(page)
    return runs


def check_state(required: list[tuple[str, int | None]], runs: list[dict]) -> list[tuple[bool, str]]:
    """Each required check without a passing run on the commit: (still to come, what it shows).

    Still to come is a check that hasn't run or hasn't completed; the rest ended without passing.
    The newest run of a name decides, so a re-run that passed clears an earlier failure.
    """
    found = []
    for context, app in required:
        matching = [
            run for run in runs
            if run.get("name") == context and (app is None or (run.get("app") or {}).get("id") == app)
        ]
        if not matching:
            found.append((True, f"`{context}` has not run on this commit"))
            continue
        newest = max(matching, key=lambda run: run.get("id", 0))
        if newest.get("status") != "completed":
            found.append((True, f"`{context}` is {newest.get('status')}"))
        elif newest.get("conclusion") not in PASSING_CONCLUSIONS:
            found.append((False, f"`{context}` ended {newest.get('conclusion')}"))
    return found


def failed_checks(required: list[tuple[str, int | None]], runs: list[dict]) -> list[str]:
    """Each required check without a passing run on the commit, with what it shows instead."""
    return [text for _, text in check_state(required, runs)]


def require_checks(rules: list[dict], runs: list[dict], sha: str, branch: str) -> None:
    """`Refused` unless every required check of `branch` passed on `sha`; nothing waits."""
    required = required_checks(rules)
    if not required:
        raise Refused(f"`{branch}` has no required status checks; nothing would say {sha[:12]} is green")
    state = check_state(required, runs)
    if state:
        raise Refused(f"the required checks of `{branch}` have not all passed on {sha[:12]}: "
                      f"{'; '.join(text for _, text in state)}. Run it again once they pass")


def wait_checks(read_rules, read_runs, sha: str, minutes: float, sleep=time.sleep, clock=time.monotonic,
                interval: float = 30) -> None:
    """Wait until every required check passed on `sha`; `Refused` once one failed or time is up.

    `read_rules` and `read_runs` ask GitHub again on each look, so a check started late counts.
    """
    required = required_checks(read_rules())
    if not required:
        raise Refused("the line has no required status checks; extend the line's ruleset (RELEASING.md) "
                      "so a release waits for CI")
    deadline = clock() + minutes * 60
    while True:
        state = check_state(required, read_runs())
        failed = [text for waiting, text in state if not waiting]
        if failed:
            raise Refused(f"the required checks failed on {sha[:12]}: {'; '.join(failed)}. Fix the line "
                          "(a new commit), then press the button again")
        if not state:
            print(f"every required check passed on {sha[:12]}")
            return
        if clock() >= deadline:
            raise Refused(f"the required checks on {sha[:12]} did not finish within {minutes:g} minutes: "
                          f"{'; '.join(text for _, text in state)}. Press the button again once they pass")
        print(f"waiting for {sha[:12]}: {'; '.join(text for _, text in state)}", flush=True)
        sleep(interval)


def unpublished_dependencies(
    metadata: dict, workspace: dict[str, Crate], trains: dict[str, list[str]], group: str, available
) -> list[str]:
    """The crates of other groups this group depends on whose version here is not in the registry.

    The published crate resolves such a dependency from the registry, so publishing against a
    version that is only in this tree would ship code nobody tested together. A yanked version
    counts as missing: no new build resolves to it.
    """
    members = set(trains[group])
    found = []
    for package in metadata.get("packages", []):
        if package["name"] not in members:
            continue
        for dependency in package.get("dependencies", []):
            name = dependency["name"]
            if dependency.get("kind") == "dev" or name in members or name not in workspace:
                continue
            crate = workspace[name]
            if not crate.publishes:
                continue
            entry = f"{name} {crate.version} (`{group_of(trains, name)}-v{crate.version}`)"
            if entry not in found and not available(name, crate.version):
                found.append(entry)
    return sorted(found)


def made_elsewhere(root: pathlib.Path, names: list[str], version: Version, sha: str, published, commit_of) -> list[str]:
    """Each crate of the group whose `version` already exists from another commit than `sha`.

    A version is made of one commit. A crate tag elsewhere, or a crate on crates.io whose
    `.cargo_vcs_info.json` names another commit (or none), means part of this version came from
    elsewhere; re-running the same tag passes, since a partial publish from `sha` names `sha`.
    """
    found = []
    for name in names:
        tag = crate_tag(name, version)
        at = git(root, "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}", check=False).stdout.strip()
        if at and at != sha:
            found.append(f"`{tag}` is at {at[:12]}")
        if published(name, str(version)):
            made_from = commit_of(name, str(version))
            if made_from != sha:
                found.append(f"{name} {version} is on crates.io from {made_from[:12] if made_from else 'an unknown commit'}")
    return found


def dependency_groups(metadata: dict, workspace: dict[str, Crate], trains: dict[str, list[str]], group: str) -> list[str]:
    """The other groups `group`'s crates depend on through normal and build dependencies, in file order."""
    members = set(trains[group])
    needed = set()
    for package in metadata.get("packages", []):
        if package["name"] not in members:
            continue
        for dependency in package.get("dependencies", []):
            name = dependency["name"]
            if dependency.get("kind") == "dev" or name in members or name not in workspace:
                continue
            other = group_of(trains, name)
            if other is not None:
                needed.add(other)
    return [name for name in trains if name in needed]


def unreleased_dependencies(root: pathlib.Path, trains: dict[str, list[str]], groups_needed: list[str], sha: str) -> list[str]:
    """Each group `groups_needed` names that holds, at `sha`, a change no release of it holds.

    The binaries build in-tree, with that change, while the published crate resolves the group
    from crates.io without it, so the tag waits for that group's release. "Change" is the bump's
    rule (`release_history.History.touches`).
    """
    import release_history

    history = release_history.History(root, head=sha)
    found = []
    for other in groups_needed:
        for name in trains[other]:
            previous = release_history.previous_release(root, name, head=sha)
            since = crate_tag(name, previous) if previous else None
            touching = history.touching(name, since)
            if touching:
                newest = touching[0]
                subject = newest.message.strip().splitlines()[0] if newest.message.strip() else ""
                found.append(
                    f"{other} ({name} has {len(touching)} change(s) since {since or 'its first commit'}, "
                    f"newest {newest.sha[:12]} \"{subject}\")"
                )
                break
    return found


def check_tag(
    root: pathlib.Path,
    tag: str,
    sha: str,
    rules: list[dict],
    runs: list[dict],
    metadata: dict,
    line_ref: str | None = None,
    published=None,
    available=None,
    commit_of=None,
    releasing: frozenset[str] = frozenset(),
) -> tuple[str, Version]:
    """The group and version `tag` releases, once every refusal rule passed; else `Refused`.

    `releasing` names the other groups released by the same run (the button), in dependency order
    before this one: what they hold at `sha` will be on crates.io before this group publishes, so
    they count as released. `published`, `available` and `commit_of` ask the registry
    (`is_published`, `is_available`, `published_commit`); the tests pass their own.
    """
    published = published or is_published
    available = available or is_available
    commit_of = commit_of or published_commit
    trains = groups(root)
    group, version = parse_group_tag(tag, trains)
    branch = f"release/{line_text(version.line)}"
    ref = line_ref or f"origin/{branch}"
    if git(root, "rev-parse", "--verify", "--quiet", f"{ref}^{{commit}}", check=False).returncode != 0:
        raise Refused(f"there is no `{branch}` branch; a {line_text(version.line)}.x release is tagged on it")
    if not is_ancestor(root, sha, ref):
        raise Refused(f"`{tag}` points at {sha[:12]}, which is not on `{branch}`; tag a commit of that branch")

    workspace = crates(root)
    off = [f"{name} {workspace[name].version}" for name in trains[group] if workspace[name].version != str(version)]
    if off:
        raise Refused(
            f"`{tag}` releases {version}, but at {sha[:12]} the {group} group holds {', '.join(off)}; "
            "merge the bump pull request first (the button does), then release its merge"
        )

    elsewhere = made_elsewhere(root, trains[group], version, sha, published, commit_of)
    at = git(root, "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}", check=False).stdout.strip()
    if at and at != sha:
        elsewhere.insert(0, f"`{tag}` is at {at[:12]}")
    if elsewhere:
        raise Refused(
            f"{version} of the {group} group already exists from another commit than {sha[:12]}: "
            f"{'; '.join(elsewhere)}. A version is made of one commit and a tag is never moved. To finish "
            f"that release as it is, re-run the failed jobs of the run that started it (it continues at "
            f"its own commit). If finishing it needs new code, that code is the next patch: once it is on "
            f"the line the bump pull request proposes the next version ({version} is taken), and a press "
            f"of the button releases it"
        )

    broken = problems(root, branch=branch)
    if broken:
        raise Refused("the version rules fail at this commit: " + "; ".join(broken))

    required = required_checks(rules)
    if not required:
        raise Refused(
            f"`{branch}` has no required status checks; give `release/**` its ruleset (RELEASING.md) so a "
            "release waits for CI"
        )
    failed = failed_checks(required, runs)
    if failed:
        raise Refused(f"the required checks have not passed on {sha[:12]}: " + "; ".join(failed))

    missing = [
        entry for entry in unpublished_dependencies(metadata, workspace, trains, group, available)
        if group_of(trains, entry.split()[0]) not in releasing
    ]
    if missing:
        raise Refused(
            f"the {group} group depends on versions that are not on crates.io (or yanked): "
            f"{', '.join(missing)}; release them in the same press (the button with every group) or first"
        )
    needed = [other for other in dependency_groups(metadata, workspace, trains, group) if other not in releasing]
    unreleased = unreleased_dependencies(root, trains, needed, sha)
    if unreleased:
        raise Refused(
            f"the {group} group depends on groups holding changes no release holds at {sha[:12]}: "
            f"{'; '.join(unreleased)}. Release them in the same press (the button with every group) or "
            f"first, then {group}"
        )
    return group, version


def check_line(ref: str, ref_type: str = "branch") -> tuple[int, int]:
    """The line the button releases: the `release/X.Y` branch the run was started on."""
    match = LINE_BRANCH.match(ref) if ref_type == "branch" else None
    if not match:
        kind = "the tag" if ref_type == "tag" else "the branch"
        raise Refused(
            f"the button releases the branch it is run on, and this run is on {kind} `{ref}`, which is no "
            "release line. Run it again with a `release/X.Y` branch picked under \"Use workflow from\" "
            "(or `gh workflow run release-line.yml --ref release/X.Y`)"
        )
    return int(match["major"]), int(match["minor"])


def group_order(metadata: dict, workspace: dict[str, Crate], trains: dict[str, list[str]]) -> list[str]:
    """Every group, each after the groups it depends on; ties keep `release-groups.toml`'s order."""
    needs = {group: set(dependency_groups(metadata, workspace, trains, group)) for group in trains}
    order: list[str] = []
    while len(order) < len(trains):
        ready = [group for group in trains if group not in order and needs[group] <= set(order)]
        if not ready:
            raise Refused(f"the groups {', '.join(g for g in trains if g not in order)} depend on each other")
        order.append(ready[0])
    return order


def has_tag(root: pathlib.Path, tag: str) -> bool:
    return git(root, "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}", check=False).returncode == 0


def pending(root: pathlib.Path, metadata: dict, only: str | None = None, published=None) -> list[tuple[str, Version]]:
    """The groups the tree's manifests hold a release of that isn't finished, in dependency order.

    Finished: every crate on crates.io at the manifest version, with its crate tag. A group tag
    alone is no release (releases before the button made none), and a GitHub release is not
    looked at: the cli's stays a draft until its binaries are in, which a read-only token can't
    see, and a missing one is made by re-running the run's `tag` job.
    """
    published = published or is_published
    trains = groups(root)
    workspace = crates(root)
    if only is not None and only not in trains:
        raise Refused(f"there is no `{only}` group; the groups are {', '.join(trains)}")
    found = []
    for group in group_order(metadata, workspace, trains):
        if only is not None and group != only:
            continue
        version = workspace[trains[group][0]].version
        unfinished = [
            name for name in trains[group]
            if not published(name, version) or not has_tag(root, crate_tag(name, version))
        ]
        if unfinished:
            found.append((group, Version.parse(version)))
    return found


def taken_at(root: pathlib.Path, group: str, version: Version, names: list[str], published=None,
             commit_of=None) -> str | None:
    """Where `version` of `group` was made, once any piece of it exists: the commit of its group
    tag or of a crate tag (anywhere, reachable or not), else the commit a crate on crates.io at
    that version was packaged from (`""` when it names none). `None` while the version is free."""
    published = published or is_published
    commit_of = commit_of or published_commit
    for tag in [f"{group}-v{version}"] + [crate_tag(name, version) for name in names]:
        at = git(root, "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}", check=False).stdout.strip()
        if at:
            return at
    for name in names:
        if published(name, str(version)):
            return commit_of(name, str(version)) or ""
    return None


def bump_pull(prs: list[dict], repository: str, line: str, app: str) -> dict | None:
    """The bump pull request the button may merge: `own_pull` on `release-bump/X.Y` into `line`."""
    return own_pull(prs, repository, f"release-bump/{line.removeprefix('release/')}", line, app)


def own_pull(prs: list[dict], repository: str, head: str, base: str, app: str) -> dict | None:
    """The release App's own pull request from `head` into `base`, from `gh pr list --json` output:
    from this repository's own branch, opened by the App.

    A pull request on that branch name from a fork, from another repository, or opened by anyone
    else is never it: each is named in a warning and left alone. Two of the App's own is a refusal.
    """
    if not app:
        raise Refused("the repository variable RELEASE_APP_SLUG (the release App's slug) is not set (RELEASING.md)")
    line = base
    owner, _, name = repository.partition("/")
    logins = {f"app/{app}".lower(), f"{app}[bot]".lower()}
    ours = []
    for pr in prs:
        if pr.get("headRefName") != head or pr.get("baseRefName", line) != line:
            continue
        author = ((pr.get("author") or {}).get("login") or "").lower()
        if pr.get("isCrossRepository") is not False:
            why = "from a fork (or not said to be from this repository)"
        elif ((pr.get("headRepositoryOwner") or {}).get("login") or "").lower() != owner.lower() \
                or ((pr.get("headRepository") or {}).get("name") or "").lower() != name.lower():
            why = "from another repository"
        elif author not in logins:
            why = f"opened by {author or 'an unknown author'}, not the release App"
        else:
            ours.append(pr)
            continue
        print(f"::warning::pull request #{pr.get('number')} ({pr.get('url')}) is on `{head}` but is "
              f"{why}; the button never merges it")
    if len(ours) > 1:
        raise Refused(f"{len(ours)} open pull requests of the release App from `{head}` into `{line}` "
                      f"({', '.join('#' + str(pr.get('number')) for pr in ours)}); close all but one, then press again")
    return ours[0] if ours else None


def _release_bump():
    import importlib.util
    spec = importlib.util.spec_from_file_location("release_bump", pathlib.Path(__file__).resolve().parent / "release-bump.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


BUMP_DATE = re.compile(r"(?m)^Bump-Date: (\d{4}-\d{2}-\d{2})\s*$")


def check_bump(root: pathlib.Path, line: str, head: str, tip: str, published=None, commit_of=None) -> None:
    """`Refused` unless the bump pull request's `head` is one commit on the line's `tip` whose tree
    is exactly what `release-bump.py` writes on `tip` (with the date the commit's `Bump-Date:`
    trailer names): no other change can ride in it, and a bump made before the line moved is stale."""
    parents = git(root, "rev-list", "--parents", "-n", "1", head).stdout.split()[1:]
    if parents != [tip]:
        raise Refused(
            f"the bump pull request's head {head[:12]} is not one commit on the line's tip {tip[:12]} "
            f"(its parents: {', '.join(p[:12] for p in parents) or 'none'}). release-pr.yml rebuilds it on every push "
            f"to the line: wait for that run, or start it (`gh workflow run release-pr.yml --ref {line}`), then press again"
        )
    message = git(root, "log", "-1", "--format=%B", head).stdout
    date = BUMP_DATE.search(message)
    if not date:
        raise Refused(f"the bump commit {head[:12]} carries no `Bump-Date:` trailer; it was not written by release-pr.yml")
    written, title = _bump_on(root, line, tip, date.group(1), published, commit_of)
    wanted = f"{title}\n\nBump-Date: {date.group(1)}"
    if message.strip() != wanted:
        raise Refused(f"the bump commit {head[:12]}'s message is not the one release-pr.yml writes "
                      f"({wanted!r}): {message.strip()!r}. Start release-pr.yml to rebuild it "
                      f"(`gh workflow run release-pr.yml --ref {line}`)")
    expected = git(root, "rev-parse", f"{head}^{{tree}}").stdout.strip()
    if written != expected:
        changed = git(root, "diff", "--stat", written, expected, check=False).stdout.strip()
        raise Refused(
            f"the bump pull request's head {head[:12]} holds something else than the bump script writes on "
            f"{tip[:12]} (tree {expected[:12]}, expected {written[:12]}):\n{changed}\nOnly the release App's own "
            f"bump is merged; start release-pr.yml to rebuild it (`gh workflow run release-pr.yml --ref {line}`)"
        )
    print(f"the bump {head[:12]} is exactly what release-bump.py writes on {tip[:12]}")


def _bump_on(root: pathlib.Path, line: str, tip: str, date: str, published=None, commit_of=None) -> tuple[str, str]:
    """The tree `release-bump.py` writes on `tip` with `date`, and its commit title ("" for nothing)."""
    bump = _release_bump()
    with tempfile.TemporaryDirectory() as base:
        tree_dir = pathlib.Path(base) / "tip"
        git(root, "worktree", "add", "--quiet", "--detach", str(tree_dir), tip)
        try:
            bumps = bump.plan(tree_dir, line, published=published, commit_of=commit_of)
            bump.apply(tree_dir, bumps, date, bump.repo_url())
            git(tree_dir, "add", "-A")
            written = git(tree_dir, "write-tree").stdout.strip()
        finally:
            git(root, "worktree", "remove", "--force", str(tree_dir), check=False)
    return written, bump.title(bumps) if bumps else ""


def no_bump_owed(root: pathlib.Path, line: str, tip: str, last_run: str = "", published=None, commit_of=None) -> None:
    """`Refused` when no bump pull request is open but the bump script would write something on the
    line's `tip`: the line has changes nobody proposed to release, so release-pr.yml didn't run or
    failed, and "nothing to release" would be wrong."""
    date = datetime.datetime.now(datetime.timezone.utc).date().isoformat()
    written, title = _bump_on(root, line, tip, date, published, commit_of)
    if written != git(root, "rev-parse", f"{tip}^{{tree}}").stdout.strip():
        raise Refused(
            f"no bump pull request is open into `{line}`, but the bump script would write one on {tip[:12]} "
            f"({title or 'changelogs'}): release-pr.yml did not run or failed on the line's last push"
            + (f" ({last_run})" if last_run else "")
            + f". Re-run it, or start it (`gh workflow run release-pr.yml --ref {line}`), then press again"
        )
    print(f"no bump pull request, and none owed: the bump script writes nothing on {tip[:12]}")


def cut_plan(root: pathlib.Path, ref: str, default_branch: str, lines_listing: str) -> tuple[str, Version, bool]:
    """The line `main` is ready to become, the version `main` moves to after (`release/X.Y` from the
    manifests' `X.Y`, and `X.(Y+1).0`), and whether the line is still to be created: a line that
    exists while `main` still holds its minor is a cut that stopped before `main` moved, which a
    press finishes. Refused off the default branch or on manifests that disagree."""
    if ref != default_branch:
        raise Refused(f"a line is cut from `{default_branch}`; this run is on `{ref}`. Run it again with "
                      f"`{default_branch}` picked under \"Use workflow from\"")
    broken = problems(root)
    if broken:
        raise Refused("the version rules fail on this commit: " + "; ".join(broken))
    workspace = crates(root)
    minors = {Version.parse(workspace[name].version).line for names in groups(root).values() for name in names}
    if len(minors) != 1:
        raise Refused(f"the groups are on several minors: {sorted(minors)}")
    major, minor = minors.pop()
    line = f"release/{major}.{minor}"
    existing = release_lines(lines_listing)
    create = (major, minor) not in existing
    below = [each for each in existing if each < (major, minor)]
    if create and below:
        newest = f"release/{line_text(max(below))}"
        ref = f"refs/remotes/origin/{newest}"
        if not git(root, "rev-parse", "--verify", "--quiet", ref, check=False).stdout.strip():
            raise Refused(f"`{newest}` is not fetched here (`{ref}`); the plan needs it to see what main gained since")
        fork = git(root, "merge-base", "HEAD", ref).stdout.strip()
        subjects = git(root, "log", "--no-merges", "--format=%s", f"{fork}..HEAD").stdout.splitlines()
        if not [subject for subject in subjects if not MOVE_SUBJECT.match(subject)]:
            raise Refused(f"`{newest}` was cut and main has gained nothing since but its move to {major}.{minor}: "
                          f"there is nothing to cut `{line}` from. A second press right after a cut ends here")
    return line, Version(major, minor + 1, 0), create


MOVE_TITLE = "chore: main is {minor}"
MOVE_SUBJECT = re.compile(r"^chore: main is [0-9]+\.[0-9]+$")


def check_move(root: pathlib.Path, head: str, tip: str, version: Version) -> None:
    """`Refused` unless the move pull request's `head` is one commit on `main`'s `tip` whose tree is
    exactly `next_minor(version)` applied to `tip`: nothing else rides in it, and a move made
    before `main` moved again is stale."""
    parents = git(root, "rev-list", "--parents", "-n", "1", head).stdout.split()[1:]
    if parents != [tip]:
        raise Refused(
            f"the move pull request's head {head[:12]} is not one commit on main's tip {tip[:12]} "
            f"(its parents: {', '.join(p[:12] for p in parents) or 'none'}): main moved while the checks ran. "
            f"Press the button again: it writes the move on the new tip and merges that"
        )
    message = git(root, "log", "-1", "--format=%B", head).stdout.strip()
    wanted = MOVE_TITLE.format(minor=f"{version.major}.{version.minor}")
    if message != wanted:
        raise Refused(f"the move commit {head[:12]}'s message is not the one the button writes ({wanted!r}): "
                      f"{message!r}. Press the button again")
    with tempfile.TemporaryDirectory() as base:
        tree_dir = pathlib.Path(base) / "tip"
        git(root, "worktree", "add", "--quiet", "--detach", str(tree_dir), tip)
        try:
            next_minor(tree_dir, version)
            git(tree_dir, "add", "-A")
            written = git(tree_dir, "write-tree").stdout.strip()
        finally:
            git(root, "worktree", "remove", "--force", str(tree_dir), check=False)
    expected = git(root, "rev-parse", f"{head}^{{tree}}").stdout.strip()
    if written != expected:
        changed = git(root, "diff", "--stat", written, expected, check=False).stdout.strip()
        raise Refused(f"the move pull request's head {head[:12]} holds something else than moving {tip[:12]} to "
                      f"{version}:\n{changed}\nOnly the release App's own move is merged; press the button again")
    print(f"the move {head[:12]} is exactly {tip[:12]} moved to {version}")


def next_minor(root: pathlib.Path, version: Version) -> list[pathlib.Path]:
    """Move every publishable crate to `version` (`X.Y.0`): manifests, `Cargo.lock`, the exact pins,
    and the internal minor-precision requirements in the root `Cargo.toml`."""
    if version.patch != 0 or version.pre:
        raise Refused(f"{version} is not a minor's first version")
    changed: list[pathlib.Path] = []
    for names in groups(root).values():
        for name in names:
            for path in set_version(root, name, str(version)):
                if path not in changed:
                    changed.append(path)
    manifest = root / "Cargo.toml"
    text = manifest.read_text()
    new_req = f"{version.major}.{version.minor}"
    updated = re.sub(
        r'(?m)^([A-Za-z0-9_-]+\s*=\s*\{[^}\n]*\bpackage\s*=\s*"flusso-[^"]*"[^}\n]*?\bversion\s*=\s*")[0-9]+\.[0-9]+(")',
        rf"\g<1>{new_req}\g<2>", text)
    updated = re.sub(
        r'(?m)^([A-Za-z0-9_-]+\s*=\s*\{[^}\n]*?\bversion\s*=\s*")[0-9]+\.[0-9]+("[^}\n]*\bpackage\s*=\s*"flusso-)',
        rf"\g<1>{new_req}\g<2>", updated)
    if updated != text:
        manifest.write_text(updated)
        if manifest not in changed:
            changed.append(manifest)
    return changed


def push_group_tag(root: pathlib.Path, tag: str, sha: str, tagger: tuple[str, str], note: str,
                   remote: str = "origin") -> None:
    """Push the button's annotated group tag at `sha`, once: kept when it is there already."""
    listed = git(root, "ls-remote", "--tags", remote, f"refs/tags/{tag}", f"refs/tags/{tag}^{{}}").stdout
    if tag in tag_names(listed):
        if sha not in tag_commits(listed).get(tag, set()):
            raise Refused(f"`{tag}` exists on {remote} at another commit; it is never moved")
        print(f"{tag} exists at {sha[:12]}; kept")
        return
    identity = {"GIT_COMMITTER_NAME": tagger[0], "GIT_COMMITTER_EMAIL": tagger[1]}
    git(root, "tag", "-f", "-a", tag, "-m", f"{tag}\n\n{note}\n\n{BUTTON_TRAILER}", sha, env=identity)
    git(root, "push", remote, f"refs/tags/{tag}")
    print(f"pushed {tag}")


def made_by_button(root: pathlib.Path, tag: str) -> bool:
    """Whether the annotated `tag` carries the button's trailer (a lightweight tag never does)."""
    if git(root, "cat-file", "-t", f"refs/tags/{tag}", check=False).stdout.strip() != "tag":
        return False
    text = git(root, "for-each-ref", "--format=%(contents)", f"refs/tags/{tag}").stdout
    return any(line.strip() == BUTTON_TRAILER for line in text.splitlines())


def summary(root: pathlib.Path, tags: list[str], sha: str, published=None) -> str:
    """What a run releases at `sha`, as Markdown: one row per crate, and what is done already."""
    published = published or is_published
    trains = groups(root)
    lines = [f"Commit `{sha[:12]}`.", "", "| Group | Crate | Version | crates.io |", "| --- | --- | --- | --- |"]
    for tag in tags:
        group, version = parse_group_tag(tag, trains)
        for name in trains[group]:
            state = "published already" if published(name, str(version)) else "**to publish**"
            lines.append(f"| {group} | {name} | {version} | {state} |")
    return "\n".join(lines) + "\n"


def aftermath(root: pathlib.Path, tags: list[str], sha: str, tip: str, remote_tags: str, published=None,
              commit_of=None) -> str:
    """What a failed run left, as Markdown, and how to finish: each crate on crates.io or not (and
    from which commit), each crate and group tag, and the recovery for this case."""
    published = published or is_published
    commit_of = commit_of or published_commit
    trains = groups(root)
    at = tag_commits(remote_tags)
    lines = ["| Crate | Version | crates.io | Crate tag |", "| --- | --- | --- | --- |"]
    anything = False
    elsewhere = []
    group_rows = []
    for tag in tags:
        group, version = parse_group_tag(tag, trains)
        if tag in at:
            anything = True
        group_rows.append(f"- group tag `{tag}`: {'pushed' if tag in at else 'not pushed'}")
        for name in trains[group]:
            if published(name, str(version)):
                anything = True
                made = commit_of(name, str(version))
                if made and made != sha:
                    elsewhere.append(f"{name} {version}")
                on_registry = f"published (from {made[:12] if made else 'an unknown commit'})"
            else:
                on_registry = "not published"
            crate = crate_tag(name, version)
            if crate in at:
                anything = True
            lines.append(f"| {name} | {version} | {on_registry} | {'pushed' if crate in at else 'not pushed'} |")
    lines += [""] + group_rows + [""]
    if elsewhere:
        lines.append(f"**{', '.join(elsewhere)} came from another commit than this run's `{sha[:12]}`**, so this "
                     "version can't be finished here: a version is made of one commit. The next patch finishes it: "
                     "once a change is on the line, the bump pull request proposes it (this version is taken).")
    elif not anything:
        lines.append("**Nothing was released.** Fix what the failed job says, then re-run this run's failed jobs "
                     "(Actions → this run → Re-run failed jobs) or press the button again.")
    else:
        moved = "" if sha == tip else (f" The line moved since (now `{tip[:12]}`), so a press would refuse the "
                                       "half-made version; re-running is the way.")
        lines.append(f"**Re-run this run's failed jobs** (Actions → this run → Re-run failed jobs): they continue at "
                     f"`{sha[:12]}`, the publish asking crates.io again and skipping each crate already published from "
                     f"it, then the tags and releases, those already made kept. It asks for the approval again.{moved} "
                     "If finishing needs new code, that is the next patch: once the code is on the line, the bump pull "
                     "request proposes the next version (this one is taken), and a press releases it.")
    return "\n".join(lines) + "\n"


def triggers_runs(tag: str) -> bool:
    """Whether pushing this crate tag starts workflows (release.yml, docker.yml, pages.yml)."""
    return tag.startswith(f"{BINARY_CRATE}-v") or tag.startswith(MANUAL_TAG_PREFIXES)


def runs_of(repo: str, tag: str) -> list[dict]:
    listed = subprocess.run(
        ["gh", "run", "list", "--repo", repo, "--branch", tag, "--event", "push", "--limit", "20",
         "--json", "workflowName,url,status,conclusion"],
        capture_output=True, text=True, check=True,
    ).stdout
    return json.loads(listed or "[]")


def report(root: pathlib.Path, tags: list[str], repo: str, runs=None, wait: float = 180,
           sleep=time.sleep, clock=time.monotonic) -> str:
    """What a run released, as Markdown: each crate with its links, the runs its tags started
    (looked for up to `wait` seconds) and what is still to check."""
    runs = runs or (lambda tag: runs_of(repo, tag))
    trains = groups(root)
    url = f"https://github.com/{repo}"
    lines = ["| Crate | Version | crates.io | GitHub release |", "| --- | --- | --- | --- |"]
    started: dict[str, list[dict]] = {}
    for tag in tags:
        group, version = parse_group_tag(tag, trains)
        for name in trains[group]:
            crate = crate_tag(name, version)
            lines.append(f"| {name} | {version} | [crates.io](https://crates.io/crates/{name}/{version}) | "
                         f"[{crate}]({url}/releases/tag/{crate}) |")
            if triggers_runs(crate):
                started[crate] = []
    deadline = clock() + wait
    while True:
        for crate in started:
            if not started[crate]:
                started[crate] = runs(crate)
        if all(started.values()) or clock() >= deadline:
            break
        sleep(15)
    lines += ["", "Started by the tags:", ""]
    for crate, found in started.items():
        if not found:
            lines.append(f"- `{crate}`: no run found yet; look under Actions for the tag")
        for run in found:
            lines.append(f"- `{crate}`: [{run.get('workflowName')}]({run.get('url')}) ({run.get('status')})")
    cli = [crate for crate in started if crate.startswith(f"{BINARY_CRATE}-v")]
    lines += ["", "Still to check:", ""]
    if cli:
        lines.append(f"- the `Release` run of `{cli[0]}` ends green: its last job, *binaries uploaded*, fails unless "
                     "an archive of every planned target reached the release, which stays a draft until then")
        lines.append(f"- the `docker` run of `{cli[0]}` pushed the image")
    lines.append("- the manual and the schemas: the `pages` run on `main` that the tags dispatch")
    return "\n".join(lines) + "\n"


# ─── publishing ───────────────────────────────────────────────────────────────


def publish_order(metadata: dict, names: list[str]) -> list[str]:
    """`names` ordered so every crate comes after the group members it depends on.

    A dependency counts when it carries a version requirement (`req` other than `*`): `cargo
    publish` drops a path-only dev-dependency and keeps every other one. Ties keep the order of
    `names`. A cycle is an error naming its crates.
    """
    members = set(names)
    after: dict[str, set[str]] = {name: set() for name in names}
    for package in metadata.get("packages", []):
        if package["name"] not in members:
            continue
        for dependency in package.get("dependencies", []):
            if dependency["name"] in members and dependency["name"] != package["name"] and dependency.get("req", "*") != "*":
                after[package["name"]].add(dependency["name"])
    order: list[str] = []
    while len(order) < len(names):
        ready = [name for name in names if name not in order and after[name] <= set(order)]
        if not ready:
            stuck = [name for name in names if name not in order]
            raise Refused(f"the dependencies of {', '.join(stuck)} form a cycle; no publish order exists")
        order.append(ready[0])
    return order


def index_path(name: str) -> str:
    """Where the sparse index keeps a crate (the Cargo book's index layout)."""
    name = name.lower()
    if len(name) <= 2:
        return f"{len(name)}/{name}"
    if len(name) == 3:
        return f"3/{name[0]}/{name}"
    return f"{name[:2]}/{name[2:4]}/{name}"


def fetch(url: str) -> bytes | None:
    """The body at `url`, or `None` when there is nothing there (a 404, a missing local file)."""
    try:
        with urllib.request.urlopen(url, timeout=30) as response:
            return response.read()
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return None
        raise
    except urllib.error.URLError as error:
        if isinstance(error.reason, FileNotFoundError):
            return None
        raise


def index_versions(name: str) -> dict[str, bool]:
    """Every version the registry's index lists for `name`, mapped to whether it is yanked."""
    body = fetch(f"{os.environ.get('RELEASE_INDEX_URL', CRATES_INDEX)}/{index_path(name)}")
    if body is None:
        return {}
    entries = (json.loads(line) for line in body.decode().splitlines() if line.strip())
    return {entry["vers"]: bool(entry.get("yanked")) for entry in entries}


def is_published(name: str, version: str) -> bool:
    """Whether `name` `version` was ever published: yanked or not, it can't be published again."""
    return version in index_versions(name)


def is_available(name: str, version: str) -> bool:
    """Whether `name` `version` is published and not yanked."""
    return index_versions(name).get(version) is False


def published_commit(name: str, version: str) -> str | None:
    """The commit the registry's `name` `version` was packaged from (`.cargo_vcs_info.json`), if it says."""
    base = os.environ.get("RELEASE_DOWNLOAD_URL", CRATES_DOWNLOAD)
    body = fetch(f"{base}/{name}/{name}-{version}.crate")
    if body is None:
        return None
    with tarfile.open(fileobj=io.BytesIO(body), mode="r:gz") as archive:
        try:
            member = archive.extractfile(f"{name}-{version}/.cargo_vcs_info.json")
        except KeyError:
            return None
        if member is None:
            return None
        return json.loads(member.read()).get("git", {}).get("sha1")


def unpublished(root: pathlib.Path, group: str | list[str], metadata: dict, published=None) -> list[str]:
    """The crates of `group` (one or several) not on crates.io at their manifest version, a
    dependency before its dependents: what a release still has to publish, in the order
    `cargo publish -p … -p …` takes them."""
    published = published or is_published
    workspace = crates(root)
    trains = groups(root)
    names = [name for each in ([group] if isinstance(group, str) else group) for name in trains[each]]
    left = []
    for name in publish_order(metadata, names):
        version = workspace[name].version
        if published(name, version):
            print(f"{name} {version} is on crates.io already; skipped")
        else:
            left.append(name)
    return left


def changelog_section(root: pathlib.Path, crate: Crate, version: str) -> str:
    """The `## [version]` section of the crate's CHANGELOG.md, without its heading line."""
    path = crate.directory / "CHANGELOG.md"
    if not path.is_file():
        return f"No changelog for {crate.name}."
    lines = path.read_text().splitlines()
    start = next((i for i, line in enumerate(lines) if line.startswith(f"## [{version}]")), None)
    if start is None:
        return f"No changelog entry for {crate.name} {version}."
    end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith("## [")), len(lines))
    return "\n".join(lines[start + 1:end]).strip() + "\n"


def tag_and_release(
    root: pathlib.Path, group: str, version: str, sha: str, tagger: tuple[str, str], remote: str = "origin"
) -> None:
    """Push each crate's annotated `<crate>-v<version>` tag, then create its GitHub release.

    `tagger` is the (name, email) the tags are made by. One push per tag: GitHub starts no
    workflow for a push of more than three tags. A tag already on the remote at `sha` is kept, at
    another commit it stops the run; a release that exists is kept. The binary crate's release is
    created as a draft, which release.yml publishes (maybe as "latest") once its binaries are
    attached; no other release is ever "latest".
    """
    # The tagger of an annotated tag is git's committer identity, whose environment variables win
    # over any configuration, so they are what is set.
    identity = {"GIT_COMMITTER_NAME": tagger[0], "GIT_COMMITTER_EMAIL": tagger[1]}
    workspace = crates(root)
    listed = git(root, "ls-remote", "--tags", remote).stdout
    remote_tags = tag_names(listed)
    for name in groups(root)[group]:
        tag = crate_tag(name, version)
        if tag in remote_tags:
            if sha not in tag_commits(listed).get(tag, set()):
                raise Refused(f"`{tag}` exists on {remote} at another commit; it is never moved")
            print(f"{tag} exists at {sha[:12]}; kept")
        else:
            git(root, "tag", "-f", "-a", tag, "-m", tag, sha, env=identity)
            git(root, "push", remote, f"refs/tags/{tag}")
            print(f"pushed {tag}")
        if subprocess.run(["gh", "release", "view", tag], capture_output=True, cwd=root).returncode == 0:
            print(f"release {tag} exists; kept")
            continue
        notes = root / f".release-notes-{name}.md"
        notes.write_text(changelog_section(root, workspace[name], version))
        # The binary crate's release stays a draft until release.yml attaches the binaries and
        # publishes it (deciding "latest" then), so no reader ever finds it empty.
        state = ["--draft"] if name == BINARY_CRATE else ["--latest=false"]
        subprocess.run(
            ["gh", "release", "create", tag, "--verify-tag", "--title", tag, "--notes-file", str(notes), *state],
            cwd=root, check=True,
        )
        notes.unlink()


def missing_binaries(plan: dict, assets: list[str]) -> list[str]:
    """Each target dist planned to build that no archive among `assets` is named for."""
    include = (((plan.get("ci") or {}).get("github") or {}).get("artifacts_matrix") or {}).get("include") or []
    targets = sorted({target for leg in include for target in leg.get("targets", [])})
    archives = [name for name in assets if name.endswith((".tar.xz", ".tar.gz", ".zip"))]
    return [target for target in targets if not any(target in name for name in archives)]


# ─── versions in manifests ────────────────────────────────────────────────────


def set_version(root: pathlib.Path, crate_name: str, new: str) -> list[pathlib.Path]:
    """Write `new` as the crate's version: its manifest, its `Cargo.lock` entry and every exact pin on it,
    and for `flusso-cli` the dashboard chart's `appVersion`.

    Returns the files changed. Minor-precision requirements (`"0.19"`) are left alone, so a patch
    never touches the crates that depend on this one.
    """
    workspace = crates(root)
    crate = workspace[crate_name]
    old = crate.version
    changed = []

    manifest = crate.directory / "Cargo.toml"
    text = manifest.read_text()
    package = re.search(r"(?ms)^\[package\]\s*$.*?(?=^\[|\Z)", text)
    if package is None:
        raise Refused(f"{manifest} has no [package] table")
    body = re.sub(r'(?m)^(version\s*=\s*)"[^"]*"', rf'\g<1>"{new}"', package.group(0), count=1)
    if body != package.group(0):
        manifest.write_text(text[: package.start()] + body + text[package.end():])
        changed.append(manifest)

    lock = root / "Cargo.lock"
    if lock.is_file():
        text = lock.read_text()
        updated = re.sub(
            rf'(?m)^(name = "{re.escape(crate_name)}"\nversion = )"{re.escape(old)}"', rf'\g<1>"{new}"', text
        )
        if updated != text:
            lock.write_text(updated)
            changed.append(lock)

    name = re.escape(crate_name)
    pin = re.compile(
        rf'(?m)^((?:{name}\s*=|[^\n]*\bpackage\s*=\s*"{name}")[^\n]*?\bversion\s*=\s*)"={re.escape(old)}"'
    )
    for path in [root / "Cargo.toml"] + [other.directory / "Cargo.toml" for other in workspace.values()]:
        text = path.read_text()
        updated = pin.sub(rf'\g<1>"={new}"', text)
        if updated != text:
            path.write_text(updated)
            if path not in changed:
                changed.append(path)

    chart = root / DASHBOARD_CHART
    if crate_name == DASHBOARD_RIDES_ON and chart.is_file():
        text = chart.read_text()
        updated = APP_VERSION.sub(rf'\g<1>"{new}"', text, count=1)
        if updated != text:
            chart.write_text(updated)
            changed.append(chart)
    return changed


# ─── nightly and candidates ───────────────────────────────────────────────────


@dataclasses.dataclass(frozen=True)
class Prerelease:
    """A nightly or candidate build: its version and tag, the draft it builds into, and whether it runs."""

    channel: str
    version: Version
    tag: str
    draft: str
    docker_tags: list[str]
    build: bool
    stale: list[str]


def gh_release(tag: str) -> dict | None:
    """The GitHub release `tag` as `gh release view --json` gives it, or `None` when there is none."""
    done = subprocess.run(
        ["gh", "release", "view", tag, "--json", "isDraft,assets,tagName"], capture_output=True, text=True
    )
    return json.loads(done.stdout) if done.returncode == 0 else None


def is_built(root: pathlib.Path, tag: str, sha: str, release: dict | None) -> bool:
    """Whether `tag`'s pre-release is published, made from `sha`, and carries its assets.

    A build that failed leaves no published release (the draft is published only once every
    build passed), so it is built again next time.
    """
    if not release or release.get("isDraft") or not release.get("assets"):
        return False
    at = git(root, "rev-parse", "--verify", "--quiet", f"refs/tags/{tag}^{{commit}}", check=False).stdout.strip()
    return at == sha


def prerelease(
    root: pathlib.Path, ref: str, sha: str, tags: list[str], force: bool = False, release_of=gh_release
) -> Prerelease:
    """What a nightly (`main`) or a candidate (`release/X.Y`) build is called, and whether it runs.

    A nightly is `<cli version>-nightly` and builds unless its pre-release is already built from
    this commit (`is_built`). A candidate is the next cli patch of its line (`X.Y.Z-rc`, where `Z`
    is the manifest's patch, or one past it once that version is tagged) and builds on every push.
    Each builds into the draft `<tag>-next`, published under `<tag>` once complete; `stale` lists
    the earlier pre-releases of the same channel, which the new one replaces then.
    """
    branch = ref.removeprefix("refs/heads/")
    cli = Version.parse(crates(root)[BINARY_CRATE].version)
    prefix = crate_tag(BINARY_CRATE, "")
    if branch == DEFAULT_BRANCH:
        version = Version(cli.major, cli.minor, cli.patch, NIGHTLY)
        tag = crate_tag(BINARY_CRATE, version)
        stale = [name for name, found in tagged_versions(tags, prefix) if found.pre == NIGHTLY and name != tag]
        build = force or not is_built(root, tag, sha, release_of(tag))
        return Prerelease(NIGHTLY, version, tag, f"{tag}-next", [NIGHTLY], build, stale)
    line = LINE_BRANCH.match(branch)
    if line is None:
        raise Refused(f"`{branch}` builds no pre-release; only `{DEFAULT_BRANCH}` and `release/X.Y` do")
    wanted = (int(line["major"]), int(line["minor"]))
    if cli.line != wanted:
        raise Refused(f"`{branch}` holds {BINARY_CRATE} {cli}, not a {line_text(wanted)}.x version")
    base = cli.next_patch() if crate_tag(BINARY_CRATE, cli) in tags else cli
    version = Version(base.major, base.minor, base.patch, CANDIDATE)
    tag = crate_tag(BINARY_CRATE, version)
    stale = [
        name for name, found in tagged_versions(tags, prefix)
        if found.pre == CANDIDATE and found.line == wanted and name != tag
    ]
    return Prerelease(CANDIDATE, version, tag, f"{tag}-next", [f"{line_text(wanted)}-{CANDIDATE}"], True, stale)


# ─── the command line ─────────────────────────────────────────────────────────


def write_outputs(path: str | None, values: dict[str, str]) -> None:
    lines = []
    for key, value in values.items():
        if "\n" in value:
            lines.append(f"{key}<<EOF_{key}\n{value}\nEOF_{key}")
        else:
            lines.append(f"{key}={value}")
    text = "\n".join(lines) + "\n"
    if path:
        with open(path, "a") as file:
            file.write(text)
    else:
        sys.stdout.write(text)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)

    check = commands.add_parser("check-tag")
    check.add_argument("--tag", required=True)
    check.add_argument("--sha", required=True)
    check.add_argument("--rules", required=True, help="JSON of GET /repos/{repo}/rules/branches/{branch}")
    check.add_argument("--check-runs", required=True, help="JSON of the commit's check runs")
    check.add_argument("--metadata", required=True, help="`cargo metadata --no-deps --format-version 1`")
    check.add_argument("--line-ref", help="the release branch ref (default origin/release/X.Y)")
    check.add_argument("--report", action="store_true",
                       help="a rehearsal: print what would refuse the tag as a warning and exit 0")
    check.add_argument("--releasing", action="append", default=[],
                       help="a group released before this one by the same run")

    line = commands.add_parser("check-line")
    line.add_argument("--ref", required=True)
    line.add_argument("--ref-type", default="branch")

    pend = commands.add_parser("pending")
    pend.add_argument("--metadata", required=True)
    pend.add_argument("--group", help="only this group")

    waiter = commands.add_parser("wait-checks")
    waiter.add_argument("--repo", required=True)
    waiter.add_argument("--branch", required=True, help="the branch whose rules name the required checks")
    waiter.add_argument("--sha", required=True)
    waiter.add_argument("--minutes", type=float, required=True)
    waiter.add_argument("--interval", type=float, default=30)

    summ = commands.add_parser("summary")
    summ.add_argument("--tag", action="append", required=True)
    summ.add_argument("--sha", required=True)

    group_tag = commands.add_parser("group-tag")
    group_tag.add_argument("--tag", required=True)
    group_tag.add_argument("--sha", required=True)
    group_tag.add_argument("--note", required=True)
    group_tag.add_argument("--remote", default="origin")
    group_tag.add_argument("--tagger-name", required=True)
    group_tag.add_argument("--tagger-email", required=True)

    reported = commands.add_parser("report")
    reported.add_argument("--tag", action="append", required=True)
    reported.add_argument("--repo", required=True)

    button = commands.add_parser("made-by-button")
    button.add_argument("--tag", required=True)

    publish_cmd = commands.add_parser("publish-plan")
    publish_cmd.add_argument("--group", action="append", required=True)
    publish_cmd.add_argument("--metadata", required=True)

    pulls = commands.add_parser("bump-pull")
    pulls.add_argument("--prs", required=True, help="`gh pr list --json …` output")
    pulls.add_argument("--repo", required=True)
    pulls.add_argument("--line", required=True)
    pulls.add_argument("--app", default="")

    owed = commands.add_parser("no-bump-owed")
    owed.add_argument("--line", required=True)
    owed.add_argument("--tip", required=True)
    owed.add_argument("--last-run", default="", help="the line's last release-pr.yml run, to name it")

    checked = commands.add_parser("check-bump")
    checked.add_argument("--line", required=True)
    checked.add_argument("--head", required=True)
    checked.add_argument("--tip", required=True)

    after = commands.add_parser("aftermath")
    after.add_argument("--tag", action="append", required=True)
    after.add_argument("--sha", required=True)
    after.add_argument("--tip", required=True)

    moved = commands.add_parser("check-move")
    moved.add_argument("--head", required=True)
    moved.add_argument("--tip", required=True)
    moved.add_argument("--version", required=True)

    owned = commands.add_parser("own-pull")
    owned.add_argument("--prs", required=True, help="`gh pr list --json …` output")
    owned.add_argument("--repo", required=True)
    owned.add_argument("--head", required=True)
    owned.add_argument("--base", required=True)
    owned.add_argument("--app", default="")

    cut = commands.add_parser("cut-plan")
    cut.add_argument("--ref", required=True)
    cut.add_argument("--default-branch", required=True)
    cut.add_argument("--release-lines", default="")

    minor = commands.add_parser("next-minor")
    minor.add_argument("--version", required=True)

    passed = commands.add_parser("checks-passed")
    passed.add_argument("--rules", required=True)
    passed.add_argument("--check-runs", required=True)
    passed.add_argument("--sha", required=True)
    passed.add_argument("--branch", required=True)

    release = commands.add_parser("tag-and-release")
    release.add_argument("--group", required=True)
    release.add_argument("--version", required=True)
    release.add_argument("--sha", required=True)
    release.add_argument("--remote", default="origin")
    release.add_argument("--tagger-name", required=True)
    release.add_argument("--tagger-email", required=True)

    latest = commands.add_parser("latest")
    latest.add_argument("--prefix", required=True)
    latest.add_argument("--version", required=True)

    binaries = commands.add_parser("binaries-check")
    binaries.add_argument("--plan", required=True, help="dist's plan manifest (JSON); asset names on stdin")

    commands.add_parser("manual-tags")
    commands.add_parser("schema-tags")

    pre = commands.add_parser("prerelease")
    pre.add_argument("--ref", required=True)
    pre.add_argument("--sha", required=True)
    pre.add_argument("--force", action="store_true")

    setter = commands.add_parser("set-version")
    setter.add_argument("crate")
    setter.add_argument("version")

    for sub in (check, publish_cmd, release, pre, setter, pend, summ, group_tag, button, reported, checked, after,
                cut, minor, moved):
        sub.add_argument("--root", type=pathlib.Path, default=ROOT)
    for sub in (check, pre, pend, publish_cmd, pulls, cut, owned):
        sub.add_argument("--output", help="append the results here ($GITHUB_OUTPUT)")
    args = parser.parse_args(argv)

    try:
        if args.command == "check-tag":
            try:
                group, version = check_tag(
                    args.root.resolve(), args.tag, args.sha,
                    json.loads(pathlib.Path(args.rules).read_text() or "[]"),
                    read_check_runs(pathlib.Path(args.check_runs).read_text()),
                    json.loads(pathlib.Path(args.metadata).read_text()),
                    args.line_ref,
                    releasing=frozenset(args.releasing),
                )
            except Refused as refusal:
                if not args.report:
                    raise
                print(f"::warning::the tag would be refused: {refusal}")
                group, version = parse_group_tag(args.tag, groups(args.root.resolve()))
            write_outputs(args.output, {"group": group, "version": str(version), "line": line_text(version.line)})
        elif args.command == "check-line":
            line = check_line(args.ref, args.ref_type)
            print(f"releasing {args.ref} ({line_text(line)}.x)")
        elif args.command == "pending":
            found = pending(args.root.resolve(), json.loads(pathlib.Path(args.metadata).read_text()), args.group)
            tags = [f"{group}-v{version}" for group, version in found]
            print("pending: " + (", ".join(tags) if tags else "nothing"))
            write_outputs(args.output, {"tags": " ".join(tags)})
        elif args.command == "wait-checks":
            def gh_json(*call: str) -> str:
                return subprocess.run(["gh", "api", *call], check=True, capture_output=True, text=True).stdout

            wait_checks(
                lambda: json.loads(gh_json(f"repos/{args.repo}/rules/branches/{args.branch}") or "[]"),
                lambda: read_check_runs(gh_json("--paginate", f"repos/{args.repo}/commits/{args.sha}/check-runs?per_page=100",
                                                "--jq", ".check_runs[]")),
                args.sha, args.minutes, interval=args.interval,
            )
        elif args.command == "summary":
            print(summary(args.root.resolve(), args.tag, args.sha), end="")
        elif args.command == "group-tag":
            push_group_tag(args.root.resolve(), args.tag, args.sha, (args.tagger_name, args.tagger_email), args.note,
                           args.remote)
        elif args.command == "report":
            print(report(args.root.resolve(), args.tag, args.repo), end="")
        elif args.command == "made-by-button":
            print("true" if made_by_button(args.root.resolve(), args.tag) else "false")
        elif args.command == "publish-plan":
            left = unpublished(args.root.resolve(), args.group, json.loads(pathlib.Path(args.metadata).read_text()))
            print("to publish: " + (" ".join(left) if left else "nothing"))
            workspace = crates(args.root.resolve())
            write_outputs(args.output, {
                "crates": " ".join(left),
                "versions": " ".join(f"{name}@{workspace[name].version}" for name in left),
            })
        elif args.command == "bump-pull":
            found = bump_pull(json.loads(pathlib.Path(args.prs).read_text() or "[]"), args.repo, args.line, args.app)
            print(f"the bump: #{found['number']} at {found['headRefOid'][:12]}" if found else "no bump pull request")
            write_outputs(args.output, {
                "number": str(found["number"]) if found else "",
                "head": found["headRefOid"] if found else "",
                "url": found.get("url", "") if found else "",
            })
        elif args.command == "no-bump-owed":
            no_bump_owed(args.root.resolve(), args.line, args.tip, args.last_run)
        elif args.command == "own-pull":
            found = own_pull(json.loads(pathlib.Path(args.prs).read_text() or "[]"), args.repo, args.head, args.base, args.app)
            print(f"the pull request: #{found['number']} at {found['headRefOid'][:12]}" if found else "no pull request")
            write_outputs(args.output, {
                "number": str(found["number"]) if found else "",
                "head": found["headRefOid"] if found else "",
                "url": found.get("url", "") if found else "",
            })
        elif args.command == "check-move":
            version = Version.parse(args.version)
            if version is None:
                raise Refused(f"`{args.version}` is no version")
            check_move(args.root.resolve(), args.head, args.tip, version)
        elif args.command == "check-bump":
            check_bump(args.root.resolve(), args.line, args.head, args.tip)
        elif args.command == "aftermath":
            root = args.root.resolve()
            print(aftermath(root, args.tag, args.sha, args.tip, git(root, "ls-remote", "--tags", "origin").stdout), end="")
        elif args.command == "cut-plan":
            line, nxt, create = cut_plan(args.root.resolve(), args.ref, args.default_branch, args.release_lines)
            print(f"{'cut' if create else 'finish cutting'} {line}; main moves to {nxt}")
            write_outputs(args.output, {"line": line, "next": str(nxt), "create": "true" if create else "false",
                                        "branch": f"release-cut/{nxt.major}.{nxt.minor}",
                                        "title": MOVE_TITLE.format(minor=f"{nxt.major}.{nxt.minor}")})
        elif args.command == "next-minor":
            version = Version.parse(args.version)
            if version is None:
                raise Refused(f"`{args.version}` is no version")
            for path in next_minor(args.root.resolve(), version):
                print(f"wrote {path}")
        elif args.command == "checks-passed":
            require_checks(json.loads(pathlib.Path(args.rules).read_text() or "[]"),
                           read_check_runs(pathlib.Path(args.check_runs).read_text()), args.sha, args.branch)
            print(f"every required check of {args.branch} passed on {args.sha[:12]}")
        elif args.command == "tag-and-release":
            tag_and_release(
                args.root.resolve(), args.group, args.version, args.sha, (args.tagger_name, args.tagger_email), args.remote
            )
        elif args.command == "latest":
            version = Version.parse(args.version)
            if version is None:
                raise Refused(f"`{args.version}` is no version")
            print("true" if is_latest(version, tag_names(sys.stdin.read()), args.prefix) else "false")
        elif args.command == "binaries-check":
            missing = missing_binaries(json.loads(pathlib.Path(args.plan).read_text()), sys.stdin.read().split())
            if missing:
                raise Refused(f"the release holds no archive for {', '.join(missing)}")
            print("every planned target has its archive")
        elif args.command == "manual-tags":
            print("\n".join(manual_candidates(tag_names(sys.stdin.read()))))
        elif args.command == "schema-tags":
            print("\n".join(schema_order(tag_names(sys.stdin.read()))))
        elif args.command == "prerelease":
            root = args.root.resolve()
            found = prerelease(root, args.ref, args.sha, tag_names(git(root, "tag", "--list").stdout), args.force)
            write_outputs(args.output, {
                "channel": found.channel,
                "version": str(found.version),
                "tag": found.tag,
                "draft": found.draft,
                "docker_tags": "\n".join(found.docker_tags),
                "build": "true" if found.build else "false",
                "stale": " ".join(found.stale),
            })
        elif args.command == "set-version":
            for path in set_version(args.root.resolve(), args.crate, args.version):
                print(f"wrote {path}")
    except (Refused, CommandFailed) as refusal:
        print(f"::error::{refusal}")
        return 1
    except (urllib.error.URLError, OSError, subprocess.CalledProcessError, json.JSONDecodeError) as failure:
        print(f"::error::{args.command} failed: {failure}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
