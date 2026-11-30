#!/usr/bin/env python3
"""Write the next patch of each release group that changed on a `release/X.Y` branch.

    release-bump.py [--root <repo>] [--branch release/X.Y] [--date YYYY-MM-DD] [--repo-url <url>]
                    [--body <file>] [--output <$GITHUB_OUTPUT>]

Run by `.github/workflows/release-pr.yml` on every push to a release branch; the workflow commits
what this writes and opens (or refreshes) the bump pull request. Nothing is published here: a
release is the group tag pushed after that pull request is merged (`release_groups.py`).

For each group of `release-groups.toml`:

- **The previous release** of a crate is its highest `<crate>-v<X.Y.Z>` tag reachable from HEAD.
- **Its changes** are the commits since that tag touching the crate's directory, merges, the
  crate's `CHANGELOG.md`, nested crates and the bump commits themselves (`chore(release): …`)
  left out.
- **The version**: a manifest already past the previous release keeps its version (a line's first
  release, or a bump not yet tagged); a manifest at the previous release moves one patch when any
  crate of the group changed; otherwise the group is left alone. Only the patch ever moves: a
  version off the branch's line is refused, and a breaking commit is flagged in the body.
- **The changelog**: a `## [version]` section per crate, written where release-plz wrote its own
  (under `## [Unreleased]`), grouped by commit type in its Keep a Changelog form, so the existing
  files keep one format. A section that exists is rewritten in place, keeping its date, so running
  again after the merge changes nothing.

Writes `changed=true|false`, `title` and `groups` to `--output`, and the pull request body to `--body`.
"""
import argparse
import dataclasses
import datetime
import os
import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import release_groups as rg  # noqa: E402

DEFAULT_REPO = "https://github.com/alias2k/flusso"
CONVENTIONAL = re.compile(r"^(?P<type>[A-Za-z]+)(?:\((?P<scope>[^)]*)\))?(?P<bang>!)?: (?P<description>.+)$")
BUMP_COMMIT = re.compile(r"^chore(?:\(release\)|: release v)")
BREAKING_FOOTER = re.compile(r"(?m)^BREAKING[ -]CHANGE: ")
PR_NUMBER = re.compile(r"\(#([0-9]+)\)")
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


def entry(sha: str, message: str) -> Entry:
    """A commit message as a changelog entry: conventional ones by type, anything else as "Other"."""
    subject = message.strip().splitlines()[0] if message.strip() else ""
    found = CONVENTIONAL.match(subject)
    if not found:
        return Entry(OTHER, None, False, subject, sha)
    breaking = bool(found["bang"]) or bool(BREAKING_FOOTER.search(message))
    heading = HEADINGS.get(found["type"].lower(), OTHER)
    return Entry(heading, found["scope"] or None, breaking, found["description"].strip(), sha)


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


def changes(root: pathlib.Path, crate: rg.Crate, nested: list[pathlib.Path], since: str | None) -> list[Entry]:
    """The commits since `since` touching the crate, newest first, as changelog entries."""
    directory = crate.directory.relative_to(root).as_posix()
    paths = [directory, f":(exclude){directory}/CHANGELOG.md"]
    paths += [f":(exclude){path.relative_to(root).as_posix()}" for path in nested]
    revision = f"{since}..HEAD" if since else "HEAD"
    log = rg.git(root, "log", "--no-merges", "--format=%H%x1f%B%x1e", revision, "--", *paths).stdout
    found = []
    for record in log.split("\x1e"):
        if "\x1f" not in record:
            continue
        sha, message = record.strip("\n").split("\x1f", 1)
        if BUMP_COMMIT.match(message.strip()):
            continue
        found.append(entry(sha.strip(), message))
    return found


def plan(root: pathlib.Path, branch: str) -> list[GroupBump]:
    """The groups to release from this branch, with their versions and changes; refuses a broken branch."""
    line = rg.LINE_BRANCH.match(branch)
    if line is None:
        raise rg.Refused(f"`{branch}` is no release branch; a bump runs on `release/X.Y`")
    wanted = (int(line["major"]), int(line["minor"]))
    workspace = rg.crates(root)
    directories = [crate.directory for crate in workspace.values()]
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
            crate = workspace[name]
            previous = previous_release(root, name)
            nested = [d for d in directories if d != crate.directory and crate.directory in d.parents]
            since = rg.crate_tag(name, previous) if previous else None
            members.append(CrateBump(name, previous, changes(root, crate, nested, since)))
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
