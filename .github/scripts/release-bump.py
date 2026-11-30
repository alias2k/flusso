#!/usr/bin/env python3
"""Write the next patch of each release group that changed on a `release/X.Y` branch.

    release-bump.py [--root <repo>] [--branch release/X.Y] [--date YYYY-MM-DD] [--repo-url <url>]
                    [--body <file>] [--output <$GITHUB_OUTPUT>]

Run by `.github/workflows/release-pr.yml` on every push to a release branch; the workflow commits
what this writes and opens (or refreshes) the bump pull request. Nothing is published here: a
release is the group tag pushed after that pull request is merged (`release_groups.py`).

For each group of `release-groups.toml`:

- **The previous release** of a crate is its highest `<crate>-v<X.Y.Z>` tag reachable from HEAD.
- **Its changes** are the commits since that tag that change what the crate publishes or what
  the binaries ship (`Touches`), merges and the bump commits themselves (`chore(release): …`) left
  out:
  - a file the crate's package holds: under its directory, not in a nested crate, not its
    `CHANGELOG.md` (written by this script), and kept by the manifest's `include`/`exclude`, as
    `cargo package --list` keeps it (`apps/cli/ADOPTIONS.md` is in the cli package, which is what
    makes it the trigger for shipping a libs fix in the binaries);
  - in the root `Cargo.toml`, a `[workspace.dependencies]` entry the crate inherits outside its
    dev-dependencies (a dev-dependency changes nothing a user builds), or a `[workspace.package]`
    key it inherits; a `[profile.*]` change counts for `flusso-cli`, whose binary it builds;
  - `Cargo.lock`, when an external package in it changed (not only workspace members' versions),
    and `rust-toolchain.toml`: both count for `flusso-cli`, since the binaries are built from them
    and a library's users resolve their own.
- **Its entries** link the pull request that merged each commit (`Merge pull request #N`), as the
  existing changelogs do.
- **The version**: a manifest already past the previous release keeps its version (a line's first
  release, or a bump not yet tagged); a manifest at the previous release moves one patch when any
  crate of the group changed; otherwise the group is left alone. Only the patch ever moves: a
  version off the branch's line is refused, and a breaking or `feat` commit is flagged in the body.
- **The changelog**: a `## [version]` section per crate, written under `## [Unreleased]` and
  grouped by commit type in the Keep a Changelog form the files already use (release-plz's
  default). A section that exists is rewritten in place, keeping its date, so running again after
  the merge changes nothing.

Writes `changed=true|false`, `title` and `groups` to `--output`, and the pull request body to `--body`.
"""
import argparse
import dataclasses
import datetime
import fnmatch
import functools
import os
import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import release_groups as rg  # noqa: E402  (first: it stops an older Python before tomllib)
import tomllib  # noqa: E402

DEFAULT_REPO = "https://github.com/alias2k/flusso"
CONVENTIONAL = re.compile(r"^(?P<type>[A-Za-z]+)(?:\((?P<scope>[^)]*)\))?(?P<bang>!)?: (?P<description>.+)$")
BUMP_COMMIT = re.compile(r"^chore(?:\(release\)|: release v)")
BREAKING_FOOTER = re.compile(r"(?m)^BREAKING[ -]CHANGE: ")
PR_NUMBER = re.compile(r"\(#([0-9]+)\)")
MERGED_PR = re.compile(r"^Merge pull request #([0-9]+) ")
# Root files whose change counts for the binary crate: the binaries are built from them.
BINARY_INPUTS = ("Cargo.lock", "rust-toolchain.toml")
# Commit types to Keep a Changelog headings, as release-plz's default parsers map them; anything
# else is "Other". Headings print in alphabetical order, as git-cliff's `group_by` does.
HEADINGS = {
    "feat": "Added",
    "changed": "Changed",
    "deprecated": "Deprecated",
    "removed": "Removed",
    "fix": "Fixed",
    "security": "Security",
}
OTHER = "Other"
CHANGELOG_HEADER = """# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]
"""


@dataclasses.dataclass(frozen=True)
class Entry:
    heading: str
    scope: str | None
    breaking: bool
    description: str
    sha: str
    feature: bool = False


@dataclasses.dataclass
class CrateBump:
    name: str
    previous: rg.Version | None
    entries: list[Entry]


@dataclasses.dataclass
class GroupBump:
    group: str
    previous: rg.Version | None
    version: rg.Version
    crates: list[CrateBump]

    @property
    def breaking(self) -> list[tuple[str, Entry]]:
        return [(crate.name, entry) for crate in self.crates for entry in crate.entries if entry.breaking]

    @property
    def features(self) -> list[tuple[str, Entry]]:
        return [
            (crate.name, entry) for crate in self.crates for entry in crate.entries
            if entry.feature and not entry.breaking
        ]


def entry(sha: str, message: str, pull: int | None = None) -> Entry:
    """A commit message as a changelog entry: conventional ones by type, anything else as "Other".

    `pull` is the pull request that merged it, appended as `(#N)` unless the subject names one.
    """
    subject = message.strip().splitlines()[0] if message.strip() else ""
    if pull is not None and not PR_NUMBER.search(subject):
        subject = f"{subject} (#{pull})"
    found = CONVENTIONAL.match(subject)
    if not found:
        return Entry(OTHER, None, False, subject, sha)
    breaking = bool(found["bang"]) or bool(BREAKING_FOOTER.search(message))
    kind = found["type"].lower()
    heading = HEADINGS.get(kind, OTHER)
    return Entry(heading, found["scope"] or None, breaking, found["description"].strip(), sha, kind == "feat")


def entry_line(item: Entry, repo_url: str) -> str:
    description = PR_NUMBER.sub(rf"([#\1]({repo_url}/pull/\1))", item.description)
    breaking = "[**breaking**] " if item.breaking else ""
    scope = f"*({item.scope})* " if item.scope else ""
    return f"- {scope}{breaking}{description}"


def section(crate: CrateBump, version: rg.Version, group: str, date: str, repo_url: str) -> str:
    """The `## [version]` section of one crate's changelog, heading included."""
    if crate.previous is None:
        link = f"{repo_url}/releases/tag/{rg.crate_tag(crate.name, version)}"
    else:
        link = f"{repo_url}/compare/{rg.crate_tag(crate.name, crate.previous)}...{rg.crate_tag(crate.name, version)}"
    lines = [f"## [{version}]({link}) - {date}", ""]
    entries = crate.entries or [Entry(OTHER, None, False, f"released with the {group} group; no change of its own", "")]
    for heading in sorted({item.heading for item in entries}):
        lines += [f"### {heading}", ""]
        lines += [entry_line(item, repo_url) for item in entries if item.heading == heading]
        lines.append("")
    return "\n".join(lines)


def existing_date(text: str, version: rg.Version) -> str | None:
    found = re.search(rf"(?m)^## \[{re.escape(str(version))}\][^\n]* - (\d{{4}}-\d{{2}}-\d{{2}})\s*$", text)
    return found.group(1) if found else None


def write_section(path: pathlib.Path, version: rg.Version, body: str) -> None:
    """Put `body` in the changelog: in place of this version's section, else under `## [Unreleased]`."""
    text = path.read_text() if path.is_file() else CHANGELOG_HEADER
    lines = text.splitlines()
    start = next((i for i, line in enumerate(lines) if line.startswith(f"## [{version}]")), None)
    if start is not None:
        end = next((i for i in range(start + 1, len(lines)) if lines[i].startswith("## [")), len(lines))
    else:
        unreleased = next((i for i, line in enumerate(lines) if line.startswith("## [Unreleased]")), None)
        if unreleased is not None:
            start = end = unreleased + 1
            while start < len(lines) and not lines[start].strip():
                start += 1
            end = start
        else:
            start = end = next((i for i, line in enumerate(lines) if line.startswith("## [")), len(lines))
    before = lines[:start]
    after = lines[end:]
    if before and before[-1].strip():
        before.append("")
    merged = before + body.rstrip("\n").splitlines() + ([""] + after if after else [])
    path.write_text("\n".join(merged).rstrip("\n") + "\n")


def previous_release(root: pathlib.Path, crate: str) -> rg.Version | None:
    """The crate's highest stable tag reachable from HEAD."""
    tags = rg.tag_names(rg.git(root, "tag", "--merged", "HEAD", "--list", f"{crate}-v*").stdout)
    versions = [version for _, version in rg.tagged_versions(tags, f"{crate}-v") if version.stable]
    return max(versions, key=rg.Version.key) if versions else None


@dataclasses.dataclass(frozen=True)
class Commit:
    sha: str
    message: str
    files: tuple[str, ...]


def matches(path: str, pattern: str) -> bool:
    """Whether a path inside a crate matches a manifest `include`/`exclude` pattern.

    Cargo reads those as gitignore patterns; this covers the forms flusso's manifests use: a
    pattern without a slash matches any path component, one with a slash the path or a parent
    of it, both with `*` globs.
    """
    pattern = pattern.strip("/")
    parts = path.split("/")
    if "/" not in pattern:
        return any(fnmatch.fnmatchcase(part, pattern) for part in parts)
    return any(fnmatch.fnmatchcase("/".join(parts[:end]), pattern) for end in range(1, len(parts) + 1))


@dataclasses.dataclass(frozen=True)
class Package:
    """What of the repository a crate publishes or inherits: its files and its workspace keys."""

    name: str
    directory: str
    nested: tuple[str, ...]
    include: tuple[str, ...]
    exclude: tuple[str, ...]
    dependencies: frozenset[str]
    package_keys: frozenset[str]

    def holds(self, path: str) -> bool:
        """Whether `path` (from the repository root) is a file this crate's package carries."""
        if not path.startswith(self.directory + "/"):
            return False
        if any(path == nested or path.startswith(nested + "/") for nested in self.nested):
            return False
        inside = path[len(self.directory) + 1:]
        if inside == "CHANGELOG.md":
            return False
        if self.include:
            return any(matches(inside, pattern) for pattern in self.include)
        return not any(matches(inside, pattern) for pattern in self.exclude)


def inherited(manifest: dict) -> tuple[frozenset[str], frozenset[str]]:
    """The `[workspace.dependencies]` keys a manifest inherits outside its dev-dependencies, and its
    inherited `[package]` keys."""
    tables = [manifest.get("dependencies", {}), manifest.get("build-dependencies", {})]
    for target in manifest.get("target", {}).values():
        tables += [target.get("dependencies", {}), target.get("build-dependencies", {})]
    dependencies = {
        key for table in tables for key, value in table.items()
        if isinstance(value, dict) and value.get("workspace") is True
    }
    keys = {
        key for key, value in manifest.get("package", {}).items()
        if isinstance(value, dict) and value.get("workspace") is True
    }
    return frozenset(dependencies), frozenset(keys)


def packages(root: pathlib.Path) -> dict[str, Package]:
    workspace = rg.crates(root)
    directories = {name: crate.directory.relative_to(root).as_posix() for name, crate in workspace.items()}
    found = {}
    for name, crate in workspace.items():
        manifest = rg.read_toml(crate.directory / "Cargo.toml")
        package = manifest.get("package", {})
        directory = directories[name]
        nested = tuple(other for other in directories.values() if other.startswith(directory + "/"))
        dependencies, keys = inherited(manifest)
        found[name] = Package(
            name, directory, nested, tuple(package.get("include", [])), tuple(package.get("exclude", [])),
            dependencies, keys,
        )
    return found


class History:
    """The commits of the branch since a release, and what each changes (cached per range)."""

    def __init__(self, root: pathlib.Path) -> None:
        self.root = root
        self.packages = packages(root)

    @functools.cache
    def commits(self, since: str | None) -> tuple[Commit, ...]:
        """The commits since `since` (all when `None`), newest first, merges and bump commits left out."""
        revision = f"{since}..HEAD" if since else "HEAD"
        log = rg.git(self.root, "log", "--no-merges", "--name-only", "--format=%x1e%H%x1f%B%x1d", revision).stdout
        found = []
        for record in log.split("\x1e")[1:]:
            head, _, files = record.partition("\x1d")
            sha, _, message = head.partition("\x1f")
            if BUMP_COMMIT.match(message.strip()):
                continue
            found.append(Commit(sha.strip(), message, tuple(line for line in files.splitlines() if line.strip())))
        return tuple(found)

    @functools.cache
    def pulls(self, since: str | None) -> dict[str, int]:
        """Each commit since `since` mapped to the pull request whose merge brought it in."""
        revision = f"{since}..HEAD" if since else "HEAD"
        merges = rg.git(self.root, "log", "--merges", "--first-parent", "--reverse", "--format=%H%x1f%s", revision).stdout
        found: dict[str, int] = {}
        for line in merges.splitlines():
            sha, _, subject = line.partition("\x1f")
            number = MERGED_PR.match(subject)
            if not number:
                continue
            for brought in rg.git(self.root, "rev-list", f"{sha}^1..{sha}^2").stdout.split():
                found.setdefault(brought, int(number.group(1)))
        return found

    @functools.cache
    def toml_at(self, revision: str, path: str) -> dict:
        shown = rg.git(self.root, "show", f"{revision}:{path}", check=False)
        return tomllib.loads(shown.stdout) if shown.returncode == 0 else {}

    def root_changes(self, sha: str) -> set[str]:
        """The crates a commit's change to the root `Cargo.toml` reaches."""
        before, after = self.toml_at(f"{sha}^", "Cargo.toml"), self.toml_at(sha, "Cargo.toml")
        old_workspace, new_workspace = before.get("workspace", {}), after.get("workspace", {})
        reached = set()
        old_deps, new_deps = old_workspace.get("dependencies", {}), new_workspace.get("dependencies", {})
        moved = {key for key in old_deps.keys() | new_deps.keys() if old_deps.get(key) != new_deps.get(key)}
        old_keys, new_keys = old_workspace.get("package", {}), new_workspace.get("package", {})
        moved_keys = {key for key in old_keys.keys() | new_keys.keys() if old_keys.get(key) != new_keys.get(key)}
        for package in self.packages.values():
            if package.dependencies & moved or package.package_keys & moved_keys:
                reached.add(package.name)
        if before.get("profile") != after.get("profile"):
            reached.add(rg.BINARY_CRATE)
        return reached

    def lock_changed(self, sha: str) -> bool:
        """Whether a commit changed an external package in `Cargo.lock` (not only member versions)."""
        def external(lock: dict) -> set[tuple]:
            return {
                (entry.get("name"), entry.get("version"), entry.get("source"), entry.get("checksum"))
                for entry in lock.get("package", []) if entry.get("source")
            }
        return external(self.toml_at(f"{sha}^", "Cargo.lock")) != external(self.toml_at(sha, "Cargo.lock"))

    def touches(self, commit: Commit, crate: str) -> bool:
        """Whether `commit` changes what `crate` publishes or, for the binary crate, what it ships."""
        package = self.packages[crate]
        if any(package.holds(path) for path in commit.files):
            return True
        if "Cargo.toml" in commit.files and crate in self.root_changes(commit.sha):
            return True
        if crate != rg.BINARY_CRATE:
            return False
        if "rust-toolchain.toml" in commit.files:
            return True
        return "Cargo.lock" in commit.files and self.lock_changed(commit.sha)

    def changes(self, crate: str, since: str | None) -> list[Entry]:
        """The commits since `since` that change `crate`, newest first, as changelog entries."""
        pulls = self.pulls(since)
        return [
            entry(commit.sha, commit.message, pulls.get(commit.sha))
            for commit in self.commits(since) if self.touches(commit, crate)
        ]


def plan(root: pathlib.Path, branch: str) -> list[GroupBump]:
    """The groups to release from this branch, with their versions and changes; refuses a broken branch."""
    line = rg.LINE_BRANCH.match(branch)
    if line is None:
        raise rg.Refused(f"`{branch}` is no release branch; a bump runs on `release/X.Y`")
    wanted = (int(line["major"]), int(line["minor"]))
    workspace = rg.crates(root)
    history = History(root)
    bumps = []
    for group, names in rg.groups(root).items():
        versions = {workspace[name].version for name in names}
        if len(versions) != 1:
            raise rg.Refused(f"the {group} group disagrees within itself: {sorted(versions)}")
        current = rg.Version.parse(versions.pop())
        if current is None or current.line != wanted:
            raise rg.Refused(f"the {group} group is at {current} on `{branch}`; only the patch moves on a release line")
        members = []
        for name in names:
            previous = previous_release(root, name)
            since = rg.crate_tag(name, previous) if previous else None
            members.append(CrateBump(name, previous, history.changes(name, since)))
        known = [member.previous for member in members if member.previous is not None]
        previous = max(known, key=rg.Version.key) if known else None
        if previous is not None and current < previous:
            raise rg.Refused(f"the {group} group is at {current}, behind its release {previous}")
        if previous is None or current > previous:
            version = current
        elif any(member.entries for member in members):
            version = current.next_patch()
        else:
            continue
        bumps.append(GroupBump(group, previous, version, members))
    return bumps


def apply(root: pathlib.Path, bumps: list[GroupBump], date: str, repo_url: str) -> None:
    workspace = rg.crates(root)
    for bump in bumps:
        for crate in bump.crates:
            if workspace[crate.name].version != str(bump.version):
                rg.set_version(root, crate.name, str(bump.version))
            path = workspace[crate.name].directory / "CHANGELOG.md"
            kept = existing_date(path.read_text(), bump.version) if path.is_file() else None
            write_section(path, bump.version, section(crate, bump.version, bump.group, kept or date, repo_url))


def title(bumps: list[GroupBump]) -> str:
    return "chore(release): " + ", ".join(f"{bump.group} {bump.version}" for bump in bumps)


def body(branch: str, bumps: list[GroupBump], repo_url: str) -> str:
    """The bump pull request's description: what each group becomes, and the tags to push after merging."""
    lines = [f"The next release of each group that changed on `{branch}`.", ""]
    lines += ["| Group | From | To | Tag after merging |", "| --- | --- | --- | --- |"]
    for bump in bumps:
        lines.append(f"| {bump.group} | {bump.previous or '—'} | {bump.version} | `{bump.group}-v{bump.version}` |")
    breaking = [(bump.group, name, item) for bump in bumps for name, item in bump.breaking]
    if breaking:
        lines += ["", "> [!WARNING]", "> A breaking commit is on a release line, where only the patch moves:"]
        lines += [f"> - {group} / {name}: {item.description} ({item.sha[:12]})" for group, name, item in breaking]
    features = [(bump.group, name, item) for bump in bumps for name, item in bump.features]
    if features:
        lines += ["", "> [!NOTE]", "> A `feat` commit is on a release line, which takes fixes; check it belongs in a patch:"]
        lines += [f"> - {group} / {name}: {item.description} ({item.sha[:12]})" for group, name, item in features]
    lines += [
        "",
        "Merging this publishes nothing. After the merge, push each group's tag on the merge commit,",
        "a group another depends on first (libs, then cli and query):",
        "",
        "```sh",
        "git fetch origin && git checkout origin/" + branch,
    ]
    lines += [f"git tag {bump.group}-v{bump.version} && git push origin {bump.group}-v{bump.version}" for bump in bumps]
    lines += ["```", "", "The process: docs/src/contribute/releasing.md.", ""]
    for bump in bumps:
        lines += [f"<details><summary>{bump.group} {bump.version}</summary>", ""]
        for crate in bump.crates:
            notes = section(crate, bump.version, bump.group, "…", repo_url).split("\n", 2)[2]
            lines += [f"#### {crate.name}", "", notes.replace("### ", "##### ")]
        lines += ["</details>", ""]
    return "\n".join(lines)


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=pathlib.Path, default=rg.ROOT)
    parser.add_argument("--branch", help="the release branch (default: the checked-out branch)")
    parser.add_argument("--date", default=datetime.datetime.now(datetime.timezone.utc).date().isoformat())
    parser.add_argument("--repo-url", default=None)
    parser.add_argument("--body", help="write the pull request body here")
    parser.add_argument("--output", help="append changed/title/groups here ($GITHUB_OUTPUT)")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    branch = args.branch or rg.git(root, "rev-parse", "--abbrev-ref", "HEAD").stdout.strip()
    server, repository = os.environ.get("GITHUB_SERVER_URL"), os.environ.get("GITHUB_REPOSITORY")
    repo_url = args.repo_url or (f"{server}/{repository}" if server and repository else DEFAULT_REPO)
    try:
        bumps = plan(root, branch)
    except rg.Refused as refusal:
        print(f"::error::{refusal}")
        return 1
    apply(root, bumps, args.date, repo_url)
    changed = bool(rg.git(root, "status", "--porcelain").stdout.strip())
    if args.body:
        pathlib.Path(args.body).write_text(body(branch, bumps, repo_url))
    rg.write_outputs(args.output, {
        "changed": "true" if changed else "false",
        "title": title(bumps) if bumps else "",
        "groups": " ".join(f"{bump.group}-v{bump.version}" for bump in bumps),
    })
    for bump in bumps:
        print(f"{bump.group}: {bump.previous or 'none'} -> {bump.version}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
