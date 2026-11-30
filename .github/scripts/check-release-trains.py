#!/usr/bin/env python3
"""Fail when the manifests break the release version rules.

    check-release-trains.py [<repo-root>] [--branch <branch>] [--default-branch <name>]
                            [--release-lines <names or `git ls-remote --heads` output>]

The rules are `release_groups.problems` (one home, shared with the publish workflow's checks):

- every crate of a group (`release-groups.toml`) has the same version;
- every group has the same `major.minor` (patches stay independent);
- every publishable workspace crate is in a group (`publish = false` crates are exempt);
- on `release/X.Y` (`--branch`, the pushed branch or a pull request's base) every publishable
  crate is `X.Y.*`: only the patch moves on a release line;
- on the default branch every publishable crate is on the minor right after the newest release
  line: same major, the next minor (0.20 after `release/0.19`). CI passes the lines it read with `git ls-remote --heads origin 'release/*'`, so
  the script makes no network call. No `--branch` checks the first three rules only.

The members come from the root `Cargo.toml`'s `[workspace] members` (globs included) minus
`exclude`, so a new crate or a new group is covered without editing this script. A version
inherited with `version.workspace = true` reads `[workspace.package] version`.

Prints one line per problem and exits 1 when there is any, 0 otherwise.
"""
import argparse
import pathlib
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import release_groups  # noqa: E402
from release_groups import problems  # noqa: E402,F401

ROOT = release_groups.ROOT


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("root", nargs="?", type=pathlib.Path, default=ROOT)
    parser.add_argument("--branch", help="the branch checked: the pushed branch, or a pull request's base")
    parser.add_argument("--default-branch", default=release_groups.DEFAULT_BRANCH)
    parser.add_argument("--release-lines", default="", help="the `release/X.Y` branches that exist")
    args = parser.parse_args(argv)
    found = problems(
        args.root.resolve(), args.branch, args.default_branch, release_groups.release_lines(args.release_lines)
    )
    for line in found:
        print(line)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
