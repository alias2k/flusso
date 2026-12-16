#!/usr/bin/env python3
"""Lay test-postgres's setup client over a base that predates it, for review-ab.sh.

    review-ab-setup-client.py <head tree> <base tree>

The head's bench sources open their sessions through `test_postgres::sql`
(`dev/test-postgres/src/sql.rs`). A base from before it (one still on sqlx)
has neither the module nor its dependencies, so the head's benches would not
build there. This copies the head's module into the base tree, declares it in
the base's `lib.rs`, and adds to the base's `dev/test-postgres/Cargo.toml`
every `[dependencies]` entry of the head's that the base's lacks. An entry
that reads `workspace = true` is kept as it is when the base's workspace
declares that dependency, and is otherwise written out with the head
workspace's declaration, the member's own features added. An entry both
declare gets the head's features the base's lacks, appended in place (a
base from before the pool declares `tokio` without `time`).

The base's `lib.rs` and manifest are rewritten from what the tree holds, so
the caller resets them to the base commit first; on a reset tree a second run
changes nothing more. Cargo resolves the added dependencies into the base's
own lock in its warm tree.
"""
import pathlib
import re
import shutil
import sys
import tomllib

MODULE = pathlib.Path("dev/test-postgres/src/sql.rs")
LIB = pathlib.Path("dev/test-postgres/src/lib.rs")
MANIFEST = pathlib.Path("dev/test-postgres/Cargo.toml")
WORKSPACE = pathlib.Path("Cargo.toml")


def read_toml(path: pathlib.Path) -> dict:
    return tomllib.loads(path.read_text())


def workspace_dependencies(root: pathlib.Path) -> dict:
    return read_toml(root / WORKSPACE).get("workspace", {}).get("dependencies", {})


def as_table(spec) -> dict:
    return {"version": spec} if isinstance(spec, str) else dict(spec)


def resolved(spec, head_workspace: dict, base_workspace: dict, name: str) -> dict:
    """The head member's `spec` for `name`, as the base's manifest can declare it."""
    member = as_table(spec)
    if not member.get("workspace") or name in base_workspace:
        return member
    if name not in head_workspace:
        raise SystemExit(f"error: the head's workspace doesn't declare `{name}`, which test-postgres inherits")
    out = as_table(head_workspace[name])
    features = list(out.get("features", []))
    features += [f for f in member.get("features", []) if f not in features]
    if features:
        out["features"] = features
    for key, value in member.items():
        if key not in ("workspace", "features"):
            out[key] = value
    return out


def toml_value(value) -> str:
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, int):
        return str(value)
    if isinstance(value, str):
        return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'
    if isinstance(value, list):
        return "[" + ", ".join(toml_value(v) for v in value) + "]"
    raise SystemExit(f"error: can't write {value!r} into the base's manifest")


def missing_dependencies(head: pathlib.Path, base: pathlib.Path) -> dict[str, dict]:
    head_member = read_toml(head / MANIFEST).get("dependencies", {})
    base_member = read_toml(base / MANIFEST).get("dependencies", {})
    head_workspace = workspace_dependencies(head)
    base_workspace = workspace_dependencies(base)
    return {
        name: resolved(spec, head_workspace, base_workspace, name)
        for name, spec in head_member.items()
        if name not in base_member
    }


def missing_features(head: pathlib.Path, base: pathlib.Path) -> dict[str, list[str]]:
    """For each entry both manifests declare, the head's features the base's lacks."""
    head_member = read_toml(head / MANIFEST).get("dependencies", {})
    base_member = read_toml(base / MANIFEST).get("dependencies", {})
    missing = {}
    for name, spec in head_member.items():
        if name not in base_member:
            continue
        have = as_table(base_member[name]).get("features", [])
        wanted = [f for f in as_table(spec).get("features", []) if f not in have]
        if wanted:
            missing[name] = wanted
    return missing


def extend_features(line: str, features: list[str]) -> str:
    """`line`'s `features = [...]` array with `features` appended."""
    match = re.search(r"features\s*=\s*\[([^\]]*)\]", line)
    if not match:
        raise SystemExit(f"error: can't find a one-line `features` array in {line.strip()!r}")
    inner = match.group(1).rstrip()
    added = ", ".join(toml_value(f) for f in features)
    joined = f"{inner}, {added}" if inner.strip() else added
    return line[: match.start(1)] + joined + line[match.end(1) :]


def with_features(line: str, name: str, features: list[str]) -> str:
    """The inline `[dependencies]` entry `line` declaring `features` too."""
    if re.search(r"features\s*=", line):
        return extend_features(line, features)
    array = toml_value(features)
    table = re.match(r"(\s*\S+\s*=\s*\{.*?)\s*\}(\s*)$", line)
    if table:
        return f"{table.group(1)}, features = {array} }}{table.group(2)}"
    version = re.match(r"(\s*\S+\s*=\s*)(\"[^\"]*\")(\s*)$", line)
    if version:
        return f"{version.group(1)}{{ version = {version.group(2)}, features = {array} }}{version.group(3)}"
    raise SystemExit(f"error: can't add features to `{name}` in {line.strip()!r}")


def widen(manifest: str, name: str, features: list[str]) -> str:
    """`manifest` with `features` added to its `[dependencies]` entry for `name`."""
    lines = manifest.splitlines(keepends=True)
    section = None
    for at, line in enumerate(lines):
        stripped = line.strip()
        if stripped.startswith("["):
            section = stripped
            if section == f"[dependencies.{name}]":
                features_at = next(
                    (
                        i
                        for i in range(at + 1, len(lines))
                        if not lines[i].strip().startswith("[") and re.match(r"\s*features\s*=", lines[i])
                    ),
                    None,
                )
                end = next((i for i in range(at + 1, len(lines)) if lines[i].strip().startswith("[")), len(lines))
                if features_at is not None and features_at < end:
                    lines[features_at] = extend_features(lines[features_at], features)
                else:
                    lines.insert(at + 1, f"features = {toml_value(features)}\n")
                return "".join(lines)
            continue
        if section == "[dependencies]" and re.match(rf"{re.escape(name)}(\.workspace)?\s*=", stripped):
            if stripped.startswith(f"{name}.workspace"):
                lines[at] = re.sub(
                    rf"{re.escape(name)}\.workspace\s*=\s*true",
                    f"{name} = {{ workspace = true, features = {toml_value(features)} }}",
                    line,
                )
            else:
                lines[at] = with_features(line, name, features)
            return "".join(lines)
    raise SystemExit(f"error: can't find `{name}` in the base's test-postgres manifest")


def lay_over(head: pathlib.Path, base: pathlib.Path) -> None:
    shutil.copyfile(head / MODULE, base / MODULE)
    lib = base / LIB
    if "pub mod sql;" not in lib.read_text().splitlines():
        with lib.open("a") as out:
            out.write("\npub mod sql;\n")
    manifest = base / MANIFEST
    text = manifest.read_text()
    for name, features in missing_features(head, base).items():
        text = widen(text, name, features)
    manifest.write_text(text)
    added = missing_dependencies(head, base)
    if not added:
        return
    with (base / MANIFEST).open("a") as out:
        for name, table in added.items():
            out.write(f"\n[dependencies.{name}]\n")
            for key, value in table.items():
                out.write(f"{key} = {toml_value(value)}\n")


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__, file=sys.stderr)
        return 2
    lay_over(pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]))
    return 0


if __name__ == "__main__":
    sys.exit(main())
