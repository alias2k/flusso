#!/usr/bin/env python3
"""Fail before Pages publishes a `config.schema.json` an editor cannot load.

    check-published-schemas.py <site/schemas>

`pages.yml` rebuilds the schema tree from every release tag: one `vX.Y.Z` directory per
release, each a copy of that tag's files. A schema that names a definition it does not
hold (issue #566: `#/definitions/SinkName`) is refused by taplo as a whole, so every
`flusso.toml` pinned at it shows an error. This reads each version's
`config.schema.json` and resolves every local `$ref` in it.

A release directory is a copy of its tag and never rewritten. The releases in
`PUBLISHED_BROKEN` went out before this check existed: they are published as they
are, each with a warning, since a tag cannot be changed and editors pinned at them
see what they saw before. Any other version with an unresolved reference, or that is
not JSON, fails the deploy: fix the generator and release again. A version listed in
`PUBLISHED_BROKEN` that resolves is an error too, so the list holds nothing stale.

The `vX.Y` and `latest` directories are copies of a release directory and are not read.
`index.schema.yml` is not read: this script has no YAML parser, and the config crate's
`index_schema` test checks its references before a release.

Prints one line per finding and exits 1 when there is any, 0 otherwise.
"""
import json
import pathlib
import re
import sys

# Released with `#/definitions/SinkName` unresolved (issue #566).
PUBLISHED_BROKEN = frozenset({"v0.16.0", "v0.17.0", "v0.18.0", "v0.19.0", "v0.19.1", "v0.19.2"})

RELEASE = re.compile(r"v\d+\.\d+\.\d+")


def references(node: object) -> list[str]:
    """Every `$ref` string under `node`."""
    if isinstance(node, dict):
        own = [node["$ref"]] if isinstance(node.get("$ref"), str) else []
        return own + [found for value in node.values() for found in references(value)]
    if isinstance(node, list):
        return [found for value in node for found in references(value)]
    return []


def resolves(schema: object, reference: str) -> bool:
    """Whether a `#/…` JSON pointer names a node of `schema`. Any other reference does not resolve:
    a published schema must stand alone."""
    if reference == "#":
        return True
    if not reference.startswith("#/"):
        return False
    node = schema
    for step in reference[2:].split("/"):
        step = step.replace("~1", "/").replace("~0", "~")
        if isinstance(node, dict) and step in node:
            node = node[step]
        elif isinstance(node, list) and step.isdigit() and int(step) < len(node):
            node = node[int(step)]
        else:
            return False
    return True


def problem(text: str) -> str | None:
    """What stops an editor from loading this schema, or None."""
    try:
        schema = json.loads(text)
    except json.JSONDecodeError as error:
        return f"is not JSON: {error}"
    unresolved = sorted({found for found in references(schema) if not resolves(schema, found)})
    if unresolved:
        return "names what it does not hold: " + ", ".join(unresolved)
    return None


def check(tree: pathlib.Path) -> tuple[list[str], list[str]]:
    """The errors and the warnings for a schema tree."""
    errors: list[str] = []
    warnings: list[str] = []
    versions = sorted(entry.name for entry in tree.iterdir() if entry.is_dir() and RELEASE.fullmatch(entry.name))
    if not versions:
        errors.append(f"{tree} holds no release directory")
    for version in versions:
        path = tree / version / "config.schema.json"
        if not path.is_file():
            errors.append(f"{path} is missing")
            continue
        found = problem(path.read_text(encoding="utf-8"))
        if found is None and version in PUBLISHED_BROKEN:
            errors.append(f"{path} loads, but PUBLISHED_BROKEN lists {version}: remove it from the list")
        elif found is not None and version in PUBLISHED_BROKEN:
            warnings.append(f"{path} {found} (released before the check; published as it is)")
        elif found is not None:
            errors.append(f"{path} {found}")
    return errors, warnings


def main(argv: list[str]) -> int:
    if len(argv) != 2:
        print(__doc__, file=sys.stderr)
        return 2
    errors, warnings = check(pathlib.Path(argv[1]))
    for warning in warnings:
        print(f"::warning::{warning}")
    for error in errors:
        print(f"::error::{error}")
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
