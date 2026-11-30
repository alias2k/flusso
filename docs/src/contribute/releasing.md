# Releasing

`main` is the nightly; each minor lives on its own `release/X.Y` branch, and a release is a group tag pushed on that branch. Nothing publishes on a merge.

## The model

| Where | What it is | What it publishes |
| --- | --- | --- |
| `main` | the trunk, **nightly** | the `nightly` Docker image and binaries on a rolling GitHub pre-release; nothing on crates.io |
| `release/X.Y` | one minor: a **release candidate** until tagged, then its maintenance line | the `X.Y-rc` Docker image and binaries on a rolling pre-release; nothing on crates.io |
| a group tag on `release/X.Y` | **the release** | the group's crates on crates.io, then per-crate tags, the Docker image, the binaries, the manual and the editor schemas |

The branch fixes `major.minor`. Only the patch ever moves, and only on a release line. Fixes land on `main` first and reach a line through a cherry-pick pull request; a fix for code `main` no longer has goes to the line alone.

## The groups

| Group | Crates | Tag |
| --- | --- | --- |
| libs | every `libs/*` crate | `libs-vX.Y.Z` |
| cli | `flusso-cli`, `flusso-design` | `cli-vX.Y.Z` |
| query | `flusso-query`, `flusso-query-derive` | `query-vX.Y.Z` |

The groups are `release-groups.toml`. A group's crates share one version and publish together; the groups share `major.minor` and patch on their own. Each crate owns its `version`; there's no shared `[workspace.package] version`. The derive is exact-pinned by `flusso-query` (`=x.y.z`), serde-style.

## The version rules

`.github/scripts/check-release-trains.py` runs in `clippy + tests`' build job on every pull request and push. It fails when:

- a group's crates differ in version;
- two groups differ in `major.minor`;
- a publishable crate is in no group;
- on `release/X.Y` (the pushed branch, or a pull request's base), a publishable crate isn't `X.Y.*`;
- on `main`, a publishable crate isn't past the newest `release/*` line (same major, greater minor). The job reads the lines with `git ls-remote`, so cutting `release/0.19` turns `main` red until it holds `0.20.0`.

A major release changes the `main` rule first; nothing moves a version to a new major by accident.

## Why the groups stay decoupled

Internal requirements in `[workspace.dependencies]` are **minor-precision** (`"0.19"`, never `"0.19.1"`). A patch therefore never touches the crates that depend on the patched one, so a libs patch releases libs alone. Never tighten those requirements to patch precision.

The binaries build in-tree from the `flusso-cli-v*` tag, with path dependencies, so they carry the line's libs as they stand. A libs fix reaches the Docker image and the installers only through a cli release: land a `fix(cli): adopt <crate> <version> (<reason>)` commit appending a line to `apps/cli/ADOPTIONS.md`. The commit touches the cli crate, so the next bump moves the cli group.

## Cutting a line

When `main` is ready to become `X.Y`:

1. Open the pull request that moves `main` to the next minor: every crate's `version`, the `[workspace.dependencies]` requirements, the derive's exact pin in `sdk/query/Cargo.toml` and `Cargo.lock`.
2. Before merging it, create the line from `main`'s tip:

   ```sh
   git fetch origin
   git push origin origin/main:refs/heads/release/X.Y
   ```

3. Merge the pull request. `main` is now past the line, and the version rules hold on both.

The repository rulesets cover `release/**` like `main`: changes arrive by pull request, and the required checks gate them.

## The bump pull request

On every push to `release/X.Y`, `release-pr.yml` runs `.github/scripts/release-bump.py` and opens or refreshes the pull request `release-bump/X.Y` into the line. For each group:

- the previous release of a crate is its highest `<crate>-vX.Y.Z` tag reachable from the line;
- the group changed when a commit since then touches one of its crates (merges, `CHANGELOG.md` edits and the bump commits themselves don't count);
- a changed group moves one patch; a manifest already past its release (a line's first release, or a bump not tagged yet) keeps its version;
- each crate's `CHANGELOG.md` gets a `## [X.Y.Z]` section in the Keep a Changelog form the files already use, from the conventional commits.

A breaking commit (`!`) on a line is flagged in the pull request: only the patch moves there. Merging the pull request publishes nothing.

> ℹ️ **Info** — release-plz can't do this job. It compares each crate with the newest version on crates.io, or with the highest git tag in `git_only` mode, whatever line that version came from, so on `release/0.18` it would diff against 0.19.0. It also has no patch-only mode: a breaking commit or a semver-check failure takes a 0.x crate to the next minor.

## Tagging a release

After the bump pull request is merged, tag its merge commit, one group at a time, a group another depends on first (libs, then cli and query):

```sh
git fetch origin && git checkout origin/release/X.Y
git tag libs-vX.Y.Z && git push origin libs-vX.Y.Z
```

`publish.yml` refuses the tag unless:

- its commit is on `release/X.Y`;
- the group's manifests at that commit hold exactly `X.Y.Z`, and the version rules hold;
- every required check of `release/X.Y` passed on that commit (the push run of `clippy + tests` and the rest);
- every crate of another group it depends on is on crates.io at the version that commit holds (tag libs before the cli that needs the libs fix).

Then it publishes the group's crates in dependency order, read from `cargo metadata` (so `flusso-kernel-derive` before `flusso-kernel`, `flusso-design` before `flusso-cli`, `flusso-query-derive` before `flusso-query`), skipping each version already on crates.io: a failed run is re-run as it is. Last, it pushes the per-crate tags (`flusso-cli-vX.Y.Z`, …) as the release GitHub App, which start what a release starts: the Docker image and the binaries on `flusso-cli-v*`, the manual and the schemas on `flusso-{config,cli,query}-v*`. Each crate gets a GitHub release with its changelog section.

A pre-release tag (`cli-vX.Y.Z-rc.N`) is no release.

## Hotfixing an older line

The same path on an older branch: land the fix on `main`, cherry-pick it into a pull request against `release/0.18` (`git cherry-pick -x <sha>`), merge it, merge the bump pull request, tag. A fix that only `release/0.18` needs goes there alone.

An older line's release never takes over from a newer one:

- the GitHub "latest release" is only ever `flusso-cli`'s, at the highest stable version;
- the Docker `latest` tag moves only for the highest stable cli version; `X.Y` follows its own line;
- the manual at the site root comes from the highest released `major.minor`, the newest tag inside it;
- the editor schemas' `latest` is the highest `flusso-config` version, `v<minor>` its line's highest patch.

## Nightly and candidates

`prerelease.yml` builds through the release workflows (`docker-image.yml`, `release.yml`), with the binary's version set to the pre-release's:

- **nightly**: once a day from `main`, only when `main` moved since the last one (a dispatch with `force` builds anyway). Docker `nightly`, binaries on `flusso-cli-v<version>-nightly`.
- **candidate**: on every push to `release/X.Y`. Docker `X.Y-rc`, binaries on `flusso-cli-vX.Y.Z-rc`, where `X.Y.Z` is the line's next cli release.

Each is one rolling pre-release, replaced on every build; GitHub never marks a pre-release as the latest.

The crates of `main` or a line aren't on crates.io. Depend on them through git; cargo finds each crate by name in the workspace:

```toml
[dependencies]
flusso-query = { git = "https://github.com/alias2k/flusso", branch = "main", features = ["derive"] }
# or a line: branch = "release/0.19"
```

## Commit conventions

Conventional Commits with the crate as scope: `fix(engine): …`, `feat(query): …`, `docs(book): …`. The type decides the changelog heading (`feat` → Added, `fix` → Fixed, the rest → Other); the crate's directory decides which crate's changelog a commit lands in.

## Where this shows up

- The setup the workflows need (crates.io token, environments, the release App, Docker Hub) is in `RELEASING.md` at the repository root.
- Image tags: [Ship with Docker](../deploy/docker.md).
- The versioned editor schemas at `alias2k.github.io/flusso/schemas/` and the manual at the site root: [Writing docs](writing-docs.md#where-the-book-is-published).
- What a green build runs: [Testing](testing.md).
