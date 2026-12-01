#!/usr/bin/env python3
"""Write the next patch of each release group that changed on a `release/X.Y` branch.

    release-bump.py [--root <repo>] [--branch release/X.Y] [--date YYYY-MM-DD] [--repo-url <url>]
                    [--body <file>] [--output <$GITHUB_OUTPUT>]

Run by `.github/workflows/release-pr.yml` on every push to a release branch; the workflow commits
what this writes and opens (or refreshes) the bump pull request. Nothing is published here: the
"Release a line" button (`release-line.yml`) merges that pull request and releases its groups.

For each group of `release-groups.toml`:

- **The previous release** of a crate is its highest `<crate>-v<X.Y.Z>` tag reachable from HEAD.
- **Its changes** are the commits since that tag (or since the previous line's fork point, for a
  line's `X.Y.0`: what `main` gained after the last cut) that touch the crate: what it publishes or, for
  `flusso-cli`, what the binaries and the image ship. The rule is `release_history.py`'s (shared
  with `release_groups.py check-tag`); merges, the bump commits (`chore(release): …`) and a cut's move of `main` (`chore: main is X.Y`) don't count.
- **Its entries** link the pull request that merged each commit (`Merge pull request #N`), as the
  existing changelogs do, and a cherry-pick also the pull request that merged its original on
  `main` (`backport of #N`). A `(#N)` a subject carries links the issue unless it is one of those.
- **The version**: a manifest already past the previous release keeps its version (a line's first
  release, or a bump not yet tagged); a manifest at the previous release moves one patch when any
  crate of the group changed; otherwise the group is left alone. A version is **taken** once any
  piece of it exists (its group tag or a crate tag anywhere, or a crate on crates.io): a run that
  stopped half-way made it from one commit, so its changes go to the next patch, each crate's
  entries starting from the last version it shipped (on crates.io, else its crate tag): a crate that
  shipped the taken version lists only the changes since the commit it was made from, one that never
  shipped it lists them all again (`release_groups.taken_at`, `released_at`). Only the patch ever moves: a version off
  the branch's line is refused, and a breaking or `feat` commit is flagged in the body.
- **The changelog**: a `## [version]` section per crate, written under `## [Unreleased]` and
  grouped by commit type in the Keep a Changelog form the files already use (release-plz's
  default). A section that exists is rewritten in place, keeping its date, so running again after
  the merge changes nothing.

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
import release_groups as rg  # noqa: E402  (first: it stops an older Python before tomllib)
import release_history as rh  # noqa: E402

DEFAULT_REPO = "https://github.com/alias2k/flusso"
CONVENTIONAL = re.compile(r"^(?P<type>[A-Za-z]+)(?:\((?P<scope>[^)]*)\))?(?P<bang>!)?: (?P<description>.+)$")
BUMP_COMMIT = re.compile(r"^chore(?:\(release\)|: release v|: main is [0-9])")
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
    feature: bool = False
    pull: int | None = None
    original: int | None = None
    picked_from: str | None = None


@dataclasses.dataclass
class CrateBump:
    name: str
    previous: rg.Version | None
    entries: list[Entry]


def changes(history: rh.History, crate: str, since: str | None) -> list[Entry]:
    """The commits since `since` that change `crate`, newest first, as changelog entries."""
    pulls = history.pulls(since)
    found = []
    for commit in history.touching(crate, since):
        original = history.original_pull(commit.picked_from) if commit.picked_from else None
        found.append(entry(commit.sha, commit.message, pulls.get(commit.sha), original, commit.picked_from))
    return found


@dataclasses.dataclass(frozen=True)
class Taken:
    """A version of a group that can't be made again: `made` is the commit it was made from (`""`
    unknown), `released` the crates of it on crates.io or tagged. The others never shipped it."""
    version: rg.Version
    made: str
    released: list[str]


def released_at(root: pathlib.Path, name: str, version: rg.Version, published=None) -> bool:
    """Whether `name` shipped `version`: on crates.io, or (crates.io silent) its crate tag exists."""
    if (published or rg.is_published)(name, str(version)):
        return True
    tag = f"refs/tags/{rg.crate_tag(name, version)}"
    return bool(rg.git(root, "rev-parse", "--verify", "--quiet", tag, check=False).stdout.strip())


@dataclasses.dataclass
class GroupBump:
    group: str
    previous: rg.Version | None
    version: rg.Version
    crates: list[CrateBump]
    taken: list[Taken] = dataclasses.field(default_factory=list)

    @property
    def breaking(self) -> list[tuple[str, Entry]]:
        return [(crate.name, entry) for crate in self.crates for entry in crate.entries if entry.breaking]

    @property
    def features(self) -> list[tuple[str, Entry]]:
        return [
            (crate.name, entry) for crate in self.crates for entry in crate.entries
            if entry.feature and not entry.breaking
        ]


def entry(
    sha: str, message: str, pull: int | None = None, original: int | None = None, picked_from: str | None = None
) -> Entry:
    """A commit message as a changelog entry: conventional ones by type, anything else as "Other".

    `pull` is the pull request that merged it here; `original` the one that merged the commit it
    was cherry-picked from (`picked_from`) on `main`.
    """
    subject = message.strip().splitlines()[0] if message.strip() else ""
    found = CONVENTIONAL.match(subject)
    links = {"pull": pull, "original": original, "picked_from": picked_from}
    if not found:
        return Entry(OTHER, None, False, subject, sha, **links)
    breaking = bool(found["bang"]) or bool(BREAKING_FOOTER.search(message))
    kind = found["type"].lower()
    heading = HEADINGS.get(kind, OTHER)
    return Entry(heading, found["scope"] or None, breaking, found["description"].strip(), sha, kind == "feat", **links)


def entry_line(item: Entry, repo_url: str) -> str:
    """One changelog line. A `(#N)` the subject carries links the pull request when `N` is one this
    entry knows as merged, else the issue (`/issues/N`, which GitHub also forwards for a pull)."""
    known = {number for number in (item.pull, item.original) if number is not None}

    def link(found: re.Match) -> str:
        number = int(found.group(1))
        kind = "pull" if number in known else "issues"
        return f"([#{number}]({repo_url}/{kind}/{number}))"

    description = PR_NUMBER.sub(link, item.description)
    named = {int(number) for number in PR_NUMBER.findall(item.description)}
    extra = []
    if item.pull is not None and item.pull not in named:
        extra.append(f"[#{item.pull}]({repo_url}/pull/{item.pull})")
    if item.original is not None and item.original not in named and item.original != item.pull:
        extra.append(f"backport of [#{item.original}]({repo_url}/pull/{item.original})")
    elif item.picked_from and item.original is None:
        extra.append(f"cherry-picked from {item.picked_from[:12]}")
    if extra:
        description = f"{description} ({', '.join(extra)})"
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


def repo_url() -> str:
    server, repository = os.environ.get("GITHUB_SERVER_URL"), os.environ.get("GITHUB_REPOSITORY")
    return f"{server}/{repository}" if server and repository else DEFAULT_REPO


def fork_point(root: pathlib.Path, wanted: tuple[int, int]) -> str | None:
    """Where the newest line before `wanted` left `main`: the merge base of HEAD and
    `origin/release/X.Y`, the highest line below this one. `None` with no such line."""
    listed = rg.git(root, "for-each-ref", "--format=%(refname)", "refs/remotes/origin/release/").stdout
    lines = [line for line in rg.release_lines(" ".join(ref.removeprefix("refs/remotes/origin/") for ref in listed.split()))
             if line < wanted]
    if not lines:
        return None
    ref = f"refs/remotes/origin/release/{rg.line_text(max(lines))}"
    found = rg.git(root, "merge-base", "HEAD", ref, check=False).stdout.strip()
    return found or None


def later(root: pathlib.Path, first: str | None, second: str | None) -> str | None:
    """The later of two commits on one history (the descendant), or whichever is given."""
    if not first or not second:
        return first or second
    return second if rg.is_ancestor(root, first, second) else first


def plan(root: pathlib.Path, branch: str, published=None, commit_of=None) -> list[GroupBump]:
    """The groups to release from this branch, with their versions and changes; refuses a broken branch.

    `published` and `commit_of` ask crates.io (`release_groups.is_published`, `published_commit`)
    whether a version is taken; the tests pass their own."""
    line = rg.LINE_BRANCH.match(branch)
    if line is None:
        raise rg.Refused(f"`{branch}` is no release branch; a bump runs on `release/X.Y`")
    wanted = (int(line["major"]), int(line["minor"]))
    workspace = rg.crates(root)
    history = rh.History(root)
    cut = fork_point(root, wanted)
    bumps = []
    for group, names in rg.groups(root).items():
        versions = {workspace[name].version for name in names}
        if len(versions) != 1:
            raise rg.Refused(f"the {group} group disagrees within itself: {sorted(versions)}")
        current = rg.Version.parse(versions.pop())
        if current is None or current.line != wanted:
            raise rg.Refused(f"the {group} group is at {current} on `{branch}`; only the patch moves on a release line")
        members = []
        starts = {}
        for name in names:
            previous = rh.previous_release(root, name)
            tagged = rg.git(root, "rev-parse", f"{rg.crate_tag(name, previous)}^{{commit}}").stdout.strip() if previous else None
            since = later(root, tagged, cut) if current.patch == 0 else tagged
            starts[name] = since
            members.append(CrateBump(name, previous, changes(history, name, since)))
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
        taken = []
        fresh = True
        while (made := rg.taken_at(root, group, version, names, published, commit_of)) is not None:
            released = [member.name for member in members if released_at(root, member.name, version, published)]
            taken.append(Taken(version, made, released))
            fresh = False
            for member in members:
                since_made = later(root, starts[member.name], made) if made else starts[member.name]
                newer = changes(history, member.name, since_made)
                fresh = fresh or bool(newer)
                if member.name in released:
                    starts[member.name] = since_made
                    member.previous = version
                    member.entries = newer
            version = version.next_patch()
        if not fresh:
            continue
        bumps.append(GroupBump(group, previous, version, members, taken))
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
    lines += ["| Group | From | To | Group tag |", "| --- | --- | --- | --- |"]
    for bump in bumps:
        lines.append(f"| {bump.group} | {bump.previous or '—'} | {bump.version} | `{bump.group}-v{bump.version}` |")
    patches = [bump for bump in bumps if bump.version.patch > 0]
    breaking = [(bump.group, name, item) for bump in patches for name, item in bump.breaking]
    if breaking:
        lines += ["", "> [!WARNING]", "> A breaking commit is on a release line, where only the patch moves:"]
        lines += [f"> - {group} / {name}: {item.description} ({item.sha[:12]})" for group, name, item in breaking]
    for bump in bumps:
        for taken in bump.taken:
            source = taken.made[:12] if taken.made else "an unknown commit"
            if not taken.released:
                what = (f"> {bump.group} {taken.version} was used up with nothing published: a piece of it (its group "
                        f"tag, made from {source}) exists, and a tag is never moved nor a version made twice. Nothing "
                        f"of it reached crates.io, so its changes are listed again under {bump.version}.")
            else:
                left = [crate.name for crate in bump.crates if crate.name not in taken.released]
                what = (f"> {bump.group} {taken.version} is taken: a release of it started from {source} and did not "
                        f"finish ({', '.join(taken.released)} shipped it"
                        + (f"; {', '.join(left)} did not, and list their changes again under {bump.version}" if left else "")
                        + f"). {bump.version}'s sections start from what each crate last shipped.")
            lines += ["", "> [!IMPORTANT]", what]
    features = [(bump.group, name, item) for bump in patches for name, item in bump.features]
    if features:
        lines += ["", "> [!NOTE]", "> A `feat` commit is on a release line, which takes fixes; check it belongs in a patch:"]
        lines += [f"> - {group} / {name}: {item.description} ({item.sha[:12]})" for group, name, item in features]
    lines += [
        "",
        "Merging this publishes nothing. Don't merge it by hand: the **Release a line** button merges it",
        f"once its checks passed, then releases {', '.join(f'`{bump.group}-v{bump.version}`' for bump in bumps)} "
        "behind one approval. Actions → Release a line → Run workflow, pick",
        f"`{branch}` under \"Use workflow from\", Run; or:",
        "",
        "```sh",
        f"gh workflow run release-line.yml --ref {branch}",
        "```",
        "",
        "The process: docs/src/contribute/releasing.md.",
        "",
    ]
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
    url = args.repo_url or repo_url()
    try:
        bumps = plan(root, branch)
    except rg.Refused as refusal:
        print(f"::error::{refusal}")
        return 1
    apply(root, bumps, args.date, url)
    changed = bool(rg.git(root, "status", "--porcelain").stdout.strip())
    if args.body:
        pathlib.Path(args.body).write_text(body(branch, bumps, url))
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
