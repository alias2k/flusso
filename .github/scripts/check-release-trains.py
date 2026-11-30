#!/usr/bin/env python3
"""Fail when the release trains drift apart.

    check-release-trains.py [<repo-root>]

The workspace releases as independent trains, one `version_group` each in
`release-plz.toml` (libs, cli, query; issue #110). They share one rule:

- every member of a group has the same version (release-plz keeps them so; a hand edit may not);
- every group has the same `major.minor` (patches stay independent): when one train takes a
  minor, a commit bumps the others' manifests to it, and release-plz keeps a manifest version
  that is already ahead of the published one;
- every publishable workspace crate is in a group (`publish = false` crates are exempt).

The groups are read from `release-plz.toml`, the members from the root `Cargo.toml`'s
`[workspace] members` (globs included) minus `exclude`, so a new crate or a new train is
covered without editing this script. A version inherited with `version.workspace = true` reads
`[workspace.package] version`.

Prints one line per problem and exits 1 when there is any, 0 otherwise.
"""
import pathlib
import sys
import tomllib

ROOT = pathlib.Path(__file__).resolve().parents[2]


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


def crates(root: pathlib.Path) -> dict[str, tuple[str, bool]]:
    """Every workspace crate's name, mapped to its version and whether it publishes."""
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
        found[package["name"]] = (version, publish is not False and publish != [])
    return found


def groups(root: pathlib.Path) -> dict[str, list[str]]:
    """Every `version_group` in `release-plz.toml`, mapped to its crates in file order."""
    found: dict[str, list[str]] = {}
    for package in read_toml(root / "release-plz.toml").get("package", []):
        group = package.get("version_group")
        if group is not None:
            found.setdefault(group, []).append(package["name"])
    return found


def minor(version: str) -> str:
    return ".".join(version.split(".")[:2])


def problems(root: pathlib.Path) -> list[str]:
    workspace = crates(root)
    trains = groups(root)
    found = []

    grouped = {name for names in trains.values() for name in names}
    for name, (version, publishes) in sorted(workspace.items()):
        if publishes and name not in grouped:
            found.append(
                f"{name} {version} publishes but is in no version_group of release-plz.toml; "
                "add it to its train"
            )

    train_versions: dict[str, str] = {}
    for group, names in trains.items():
        versions = {}
        for name in names:
            if name not in workspace:
                found.append(f"{name} is in version_group {group!r} but is no workspace crate")
            else:
                versions[name] = workspace[name][0]
        if len(set(versions.values())) > 1:
            listed = ", ".join(f"{name} {version}" for name, version in versions.items())
            found.append(f"version_group {group!r} disagrees within itself: {listed}")
        elif versions:
            train_versions[group] = next(iter(versions.values()))

    minors = {minor(version) for version in train_versions.values()}
    if len(minors) > 1:
        listed = ", ".join(f"{group} {version}" for group, version in train_versions.items())
        found.append(
            f"the trains differ in major.minor: {listed}; on main, bump every train's "
            "manifests to the highest minor's .0 (patches may differ)"
        )
    return found


def main() -> int:
    root = pathlib.Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else ROOT
    found = problems(root)
    for line in found:
        print(line)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
