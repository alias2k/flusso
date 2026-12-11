"""What a commit changes for the release groups, read from git (issue #529).

    import release_history
    history = release_history.History(root)              # HEAD, or History(root, head=sha)
    previous = release_history.previous_release(root, "flusso-cli")
    [c for c in history.commits("flusso-cli-v0.19.0") if history.touches(c, "flusso-cli")]

Shared by `release-bump.py` (which groups move, and their changelog) and `release_groups.py`'s
`check-tag` (a group tagged while a group it depends on holds unreleased changes is refused), so
the two never disagree about what "changed" means.

**A commit touches a crate** when it changes what the crate publishes or what the binaries ship:

- a file the crate's package holds: under its directory, not in a nested crate, not its
  `CHANGELOG.md` (written by the bump), and kept by the manifest's `include`/`exclude` as
  `cargo package --list` keeps it. So `tests/` counts (it ships in the package), and so does
  `apps/cli/ADOPTIONS.md`, the trigger for shipping a libs fix in the binaries;
- in the root `Cargo.toml`, a `[workspace.dependencies]` entry the crate inherits outside its
  dev-dependencies (a dev-dependency changes nothing a user builds), or a `[workspace.package]`
  key it inherits;
- for `flusso-cli`, whose release ships every program (`PROGRAMS`: the binaries of `flusso` and
  `flusso-design`, and the Docker images of those two and the dashboard), also: a `[profile.*]`
  change, `rust-toolchain.toml`, `.cargo/`, `Dockerfile`, `.dockerignore`, `dist-workspace.toml`,
  and a `Cargo.lock` change to an external package one of those programs reaches through normal and
  build dependencies (`reached_from`). A library is published without the workspace lock its users
  resolve their own, so a lock change moves no other crate.

**Links**: a commit's entry names the pull request whose merge brought it in (`Merge pull request
#N`) and, for a cherry-pick (`(cherry picked from commit X)`), the pull request that merged `X` on
`main`, or `X` itself when none is found.
"""
import dataclasses
import fnmatch
import functools
import pathlib
import re
import sys

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import release_groups as rg  # noqa: E402  (first: it stops an older Python before tomllib)
import tomllib  # noqa: E402

BUMP_COMMIT = re.compile(r"^chore(?:\(release\)|: release v|: main is [0-9])")
MERGED_PR = re.compile(r"^Merge pull request #([0-9]+) ")
CHERRY_PICKED = re.compile(r"(?m)^\(cherry picked from commit ([0-9a-f]{7,40})\)\s*$")
# What a `flusso-cli` release ships, by the crate it is built from.
PROGRAMS = (rg.BINARY_CRATE, "flusso-design", "flusso-dashboard")
# What the binaries and the images are built from, beside the crate: a change moves `flusso-cli`.
BINARY_INPUTS = ("rust-toolchain.toml", "Dockerfile", ".dockerignore", "dist-workspace.toml")
BINARY_INPUT_DIRS = (".cargo/",)
DEFAULT_MAIN = "origin/main"


@dataclasses.dataclass(frozen=True)
class Commit:
    sha: str
    message: str
    files: tuple[str, ...]

    @property
    def picked_from(self) -> str | None:
        found = CHERRY_PICKED.search(self.message)
        return found.group(1) if found else None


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
    """What of the repository a crate publishes or inherits: its files, its workspace keys, and the
    packages its normal and build dependencies name."""

    name: str
    directory: str
    nested: tuple[str, ...]
    include: tuple[str, ...]
    exclude: tuple[str, ...]
    dependencies: frozenset[str]
    package_keys: frozenset[str]
    depends_on: frozenset[str]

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


def dependency_tables(manifest: dict) -> list[dict]:
    """A manifest's normal and build dependency tables, target-specific ones included."""
    tables = [manifest.get("dependencies", {}), manifest.get("build-dependencies", {})]
    for target in manifest.get("target", {}).values():
        tables += [target.get("dependencies", {}), target.get("build-dependencies", {})]
    return tables


def inherited(manifest: dict) -> tuple[frozenset[str], frozenset[str]]:
    """The `[workspace.dependencies]` keys a manifest inherits outside its dev-dependencies, and its
    inherited `[package]` keys."""
    dependencies = {
        key for table in dependency_tables(manifest) for key, value in table.items()
        if isinstance(value, dict) and value.get("workspace") is True
    }
    keys = {
        key for key, value in manifest.get("package", {}).items()
        if isinstance(value, dict) and value.get("workspace") is True
    }
    return frozenset(dependencies), frozenset(keys)


def package_names(manifest: dict, workspace_dependencies: dict) -> frozenset[str]:
    """The package each normal or build dependency of a manifest names (a rename's `package`)."""
    found = set()
    for table in dependency_tables(manifest):
        for key, value in table.items():
            if isinstance(value, dict) and value.get("workspace") is True:
                value = workspace_dependencies.get(key, {})
            found.add(value.get("package", key) if isinstance(value, dict) else key)
    return frozenset(found)


def packages(root: pathlib.Path) -> dict[str, Package]:
    workspace = rg.crates(root)
    shared = rg.read_toml(root / "Cargo.toml").get("workspace", {}).get("dependencies", {})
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
            dependencies, keys, package_names(manifest, shared),
        )
    return found


def reached_from(crate: str, lock: dict, members: dict[str, Package]) -> set[str]:
    """Every package `crate` reaches in a `Cargo.lock`: through its own and other members' normal
    and build dependencies, and every dependency of an external package (the lock lists no
    external package's dev-dependencies). Optional features are taken as enabled."""
    listed: dict[str, list[str]] = {}
    for entry in lock.get("package", []):
        listed.setdefault(entry.get("name"), []).extend(
            dependency.split()[0] for dependency in entry.get("dependencies", [])
        )
    seen = {crate}
    queue = [crate]
    while queue:
        name = queue.pop()
        following = members[name].depends_on if name in members else listed.get(name, [])
        for next_name in following:
            if next_name not in seen:
                seen.add(next_name)
                queue.append(next_name)
    return seen


def previous_release(root: pathlib.Path, crate: str, head: str = "HEAD") -> rg.Version | None:
    """The crate's highest stable tag reachable from `head`."""
    tags = rg.tag_names(rg.git(root, "tag", "--merged", head, "--list", f"{crate}-v*").stdout)
    versions = [version for _, version in rg.tagged_versions(tags, f"{crate}-v") if version.stable]
    return max(versions, key=rg.Version.key) if versions else None


class History:
    """The commits up to `head` since a release, and what each changes (cached per range)."""

    def __init__(self, root: pathlib.Path, head: str = "HEAD", main: str = DEFAULT_MAIN) -> None:
        self.root = root
        self.head = head
        self.main = main
        self.packages = packages(root)

    def range(self, since: str | None) -> str:
        return f"{since}..{self.head}" if since else self.head

    @functools.cache
    def commits(self, since: str | None) -> tuple[Commit, ...]:
        """The commits since `since` (all when `None`), newest first, merges and bump commits left out."""
        log = rg.git(self.root, "log", "--no-merges", "--name-only", "--format=%x1e%H%x1f%B%x1d",
                     self.range(since)).stdout
        found = []
        for record in log.split("\x1e")[1:]:
            head, _, files = record.partition("\x1d")
            sha, _, message = head.partition("\x1f")
            if BUMP_COMMIT.match(message.strip()):
                continue
            found.append(Commit(sha.strip(), message, tuple(line for line in files.splitlines() if line.strip())))
        return tuple(found)

    @functools.cache
    def merged(self, revision: str) -> dict[str, int]:
        """Each commit of `revision` (a range) mapped to the pull request whose merge brought it in."""
        merges = rg.git(self.root, "log", "--merges", "--first-parent", "--reverse", "--format=%H%x1f%s",
                        revision, check=False).stdout
        found: dict[str, int] = {}
        for line in merges.splitlines():
            sha, _, subject = line.partition("\x1f")
            number = MERGED_PR.match(subject)
            if not number:
                continue
            for brought in rg.git(self.root, "rev-list", f"{sha}^1..{sha}^2").stdout.split():
                found.setdefault(brought, int(number.group(1)))
        return found

    def pulls(self, since: str | None) -> dict[str, int]:
        return self.merged(self.range(since))

    @functools.cache
    def original_pull(self, picked: str) -> int | None:
        """The pull request that merged `picked` on `main`, when `main` is known here."""
        if rg.git(self.root, "rev-parse", "--verify", "--quiet", f"{self.main}^{{commit}}", check=False).returncode:
            return None
        full = rg.git(self.root, "rev-parse", "--verify", "--quiet", f"{picked}^{{commit}}", check=False).stdout.strip()
        if not full:
            return None
        return self.merged(f"{full}^..{self.main}").get(full)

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

    def lock_reaches(self, sha: str, crates: tuple[str, ...]) -> bool:
        """Whether a commit changed, in `Cargo.lock`, an external package one of `crates` reaches."""
        before, after = self.toml_at(f"{sha}^", "Cargo.lock"), self.toml_at(sha, "Cargo.lock")

        def external(lock: dict) -> set[tuple]:
            return {
                (entry.get("name"), entry.get("version"), entry.get("source"), entry.get("checksum"))
                for entry in lock.get("package", []) if entry.get("source")
            }

        changed = {entry[0] for entry in external(before) ^ external(after)}
        if not changed:
            return False
        return any(
            changed & (reached_from(crate, before, self.packages) | reached_from(crate, after, self.packages))
            for crate in crates
        )

    def touches(self, commit: Commit, crate: str) -> bool:
        """Whether `commit` changes what `crate` publishes or, for the binary crate, what it ships."""
        package = self.packages[crate]
        if any(package.holds(path) for path in commit.files):
            return True
        if "Cargo.toml" in commit.files and crate in self.root_changes(commit.sha):
            return True
        if crate != rg.BINARY_CRATE:
            return False
        if any(path in BINARY_INPUTS or path.startswith(BINARY_INPUT_DIRS) for path in commit.files):
            return True
        return "Cargo.lock" in commit.files and self.lock_reaches(commit.sha, PROGRAMS)

    def touching(self, crate: str, since: str | None) -> list[Commit]:
        """The commits since `since` that change `crate`, newest first."""
        return [commit for commit in self.commits(since) if self.touches(commit, crate)]
