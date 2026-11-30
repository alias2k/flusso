# Releasing

`main` is the nightly; each minor lives on its own `release/X.Y` branch, and a release is a group tag pushed on that branch and approved by an owner of the alias2k organization. Nothing publishes on a merge.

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

`dev/search-api`, `dev/query-e2e`, `dev/query-manual`, `dev/bench` and `dev/test-postgres` are `publish = false` and in no group. The published crates take `dev/test-postgres` as a path-only dev-dependency, which `cargo publish` drops. The pre-0.16 names (`flusso-schema-core` and the rest) stay on crates.io at their last release; `scripts/tombstone-crates.sh` publishes a final pointer README under each (by hand, with a token).

## The version rules

`.github/scripts/check-release-trains.py` runs in `clippy + tests`' build job on every pull request and push. It fails when:

- a group's crates differ in version;
- two groups differ in `major.minor`;
- a publishable crate is in no group;
- on `release/X.Y` (the pushed branch, or a pull request's base), a publishable crate isn't `X.Y.*`;
- on `main`, a publishable crate isn't on the minor right after the newest `release/*` line (same major). The job reads the lines with `git ls-remote`, so cutting `release/0.19` turns `main` red until it holds `0.20.*`.

A major release changes the `main` rule first; nothing moves a version to a new major by accident.

## Why the groups stay decoupled

Internal requirements in `[workspace.dependencies]` are **minor-precision** (`"0.19"`, never `"0.19.1"`). A patch therefore never touches the crates that depend on the patched one, so a libs patch releases libs alone. Never tighten those requirements to patch precision.

The binaries build in-tree from the `flusso-cli-v*` tag, with path dependencies, so they carry the line's libs as they stand. A libs fix reaches the Docker image and the installers only through a cli release: land a `fix(cli): adopt <crate> <version> (<reason>)` commit appending a line to `apps/cli/ADOPTIONS.md`. The file ships in the cli crate, so the commit moves the cli group.

## Cutting a line

When `main` is ready to become `X.Y`:

1. Open the pull request that moves `main` to the next minor: every crate's `version`, the `[workspace.dependencies]` requirements, the derive's exact pin in `sdk/query/Cargo.toml` and `Cargo.lock`.
2. Before merging it, create the line from `main`'s tip: `git push origin origin/main:refs/heads/release/X.Y`.
3. Merge the pull request. `main` is now on the next minor, and the version rules hold on both.

The repository ruleset that protects `main` covers `release/**` too: changes arrive by pull request, and the required checks gate them.

## The bump pull request

On every push to `release/X.Y`, `release-pr.yml` runs `.github/scripts/release-bump.py` and opens or refreshes `release-bump/X.Y` into the line. A crate's previous release is its highest `<crate>-vX.Y.Z` tag reachable from the line, and a commit since then moves its group when it changes what the crate publishes or what the binaries ship:

- a file the crate's package holds (its directory, less nested crates, its `CHANGELOG.md` and what its manifest's `include`/`exclude` leaves out, as `cargo package --list` would). `tests/` and `benches/` ship in the package, so **a test-only cherry-pick publishes a patch** of its group; land test-only changes on a line only when the patch is worth it;
- in the root `Cargo.toml`, a `[workspace.dependencies]` entry the crate inherits outside its dev-dependencies, or a `[workspace.package]` key it inherits; a `[profile.*]` change moves cli;
- for cli only, what the binaries are built from: `rust-toolchain.toml`, `Dockerfile`, `.dockerignore`, `dist-workspace.toml`, `.cargo/`, and an external package in `Cargo.lock` that `flusso-cli` reaches through its normal or build dependencies. A dependency's security update on a line is therefore a cli patch, while a lock change only a test crate reaches (an unpublished crate's dev-dependency) moves nothing. The libraries publish without the lock: a user's own lock picks their dependencies' versions.

The release workflows (`.github/workflows/*`) move nothing: they don't change what is built from a tag, and a fix to one reaches an existing release by running it by hand (below). Docs pages move nothing either: a docs-only fix on a line reaches the manual's root only when some group on that line releases (the root is rebuilt on each release tag).

A changed group moves one patch (a manifest already past its release, as on a line's first release, keeps its version), and each crate's `CHANGELOG.md` gets a `## [X.Y.Z]` section in the Keep a Changelog form the files already use. Each entry links the pull request that merged it into the line; a backport cherry-picked with `-x` also names the original pull request on `main` (`([#540](…), backport of [#520](…))`), or the original commit when no pull request merged it. A number in a commit message that names no merged pull request links the issue. A breaking or `feat` commit is flagged in the pull request: a line takes fixes. Merging it publishes nothing.

The bot rebuilds the branch from the line's tip on every push, and an approval stays on a refreshed pull request. The approval is not the release gate: the tag and the environment's reviewer are (below).

> ℹ️ **Info** — release-plz can't do this job. It compares each crate with the newest version on crates.io, or with the highest git tag in `git_only` mode, whatever line that version came from, so on `release/0.18` it would diff against 0.19.0. It also has no patch-only mode: a breaking commit or a semver-check failure takes a 0.x crate to the next minor.

## Who can release

Any owner of the alias2k organization. Two things stand between a commit and crates.io:

- **The `release` environment's required reviewers, the organization's owners.** Every `publish.yml` publish job waits in the Actions UI ("Review deployments") until one of them approves it; one approval is enough, and the owner who pushed the tag may approve their own run. This is the gate: `publish.yml` runs as it is at the tagged commit, so a commit whose copy skips `verify` still waits for the approval before it can read `CARGO_REGISTRY_TOKEN`. Administrators can't bypass it.
- **Tag rulesets** on the group tags (`libs-v*`, `cli-v*`, `query-v*`) and on the per-crate release tags (`flusso-*-v*`, less the `-nightly` and `-rc` pre-release tags): only the organization's owners, and the release App for the per-crate tags `publish.yml` pushes, can create, move or delete them.

The environment names its reviewers one by one (GitHub takes up to six users or teams, and the organization has no owners team), so **the list is kept by hand**: when the organization's owners change, change the `release` environment's reviewers and nothing else (the rulesets name the organization-owner role, not people). `gh api "orgs/alias2k/members?role=admin"` lists the owners; `RELEASING.md` has the call that sets the reviewers.

A repository administrator who isn't an organization owner (today `hansbaas-a2k`) merges pull requests, cuts lines and runs workflows like anyone with write access, but can neither approve a publish nor push a group or release tag. Being an administrator, they can still edit the repository's environments and rulesets, so the gate keeps out mistakes, not an administrator set on getting around it.

What the gate does not cover: anyone approving a run without reading it approves whatever its workflow file does. Before approving, open the run and check that `verify` ran and passed, and that the tag is the one you pushed.

## Tagging a release

After the bump pull request is merged, and its merge commit's push CI is green, tag that commit:

```sh
git fetch origin && git checkout origin/release/X.Y
git tag libs-vX.Y.Z && git push origin libs-vX.Y.Z
```

Each tag runs `publish.yml` on its own, so several can go at once, but a group needs the groups it depends on to be on crates.io first: tag libs, wait for its publish, then cli and query. `verify` refuses the tag unless:

- its commit is on `release/X.Y`;
- the group's manifests at that commit hold exactly `X.Y.Z`, and the version rules hold;
- no crate of the group is already tagged, or on crates.io, at `X.Y.Z` from another commit;
- every required check of `release/X.Y` passed on that commit;
- every crate of another group it depends on is on crates.io, not yanked, at the version that commit holds;
- no group it depends on has a change, at that commit, that no release of it holds yet (the bump pull request's rule, above): a cli tag over a libs fix not released yet would ship binaries crates.io's libs don't match. The message names the group; release it first.

**When `verify` refuses**, its message says which rule and what to do. Nothing has been published, so fix the cause and re-run the failed job (Actions → the run → "Re-run failed jobs"): CI still running, or a dependency group not published yet, only needs the re-run once it's done. A refusal that needs a code change needs a new commit, and so a new patch.

Then an organization owner approves the `publish` job. It publishes the group's crates in dependency order, read from `cargo metadata` (`flusso-kernel-derive` before `flusso-kernel`, `flusso-design` before `flusso-cli`, `flusso-query-derive` before `flusso-query`), skipping each version already on crates.io. Last, it pushes the per-crate tags (`flusso-cli-vX.Y.Z`, …) as the release GitHub App, which start what a release starts: the Docker image and the binaries on `flusso-cli-v*`, the manual and the schemas on `flusso-{config,cli,query}-v*`. Each crate gets a GitHub release with its changelog section.

**A tag is the one step that can't be taken back.** A crate version on crates.io is permanent (it can be yanked, never replaced), and a group tag is never moved. A run that fails partway (a `cargo publish` error, a network failure) is re-run as it is: what is published is skipped, and `verify` accepts what was published from the same commit. A failure that needs a code change is the next patch; `verify` refuses a tag moved to another commit for a version already partly published.

A pre-release tag (`cli-vX.Y.Z-rc.N`) is no release.

When the GitHub API or crates.io can't be reached, a step fails with an `::error::` line naming the command and the failure, not a traceback; re-run the failed job.

## Rehearsing a publish

Before a group's first tag on a line, rehearse it on GitHub's runners:

```sh
gh workflow run publish.yml --ref release/X.Y -f tag=libs-vX.Y.Z
```

The run's `verify` checks the line's tip in report mode (each refusal a warning, so a rehearsal before the bump pull request is merged still runs), and `rehearse` runs the exact `cargo publish` the publish job would run, with `--dry-run`, in no environment, with no registry or App token. It needs no approval and publishes, tags and uploads nothing.

What it proves: the group packages (what each `.crate` holds) and every crate builds from its package as crates.io would get it, a crate verified against the group's other packages (cargo 1.90 publishes several packages in one command and resolves them from a local overlay, so `flusso-query` builds against the `=X.Y.Z` derive not on crates.io yet). What it can't prove: a dependency on another group resolves from crates.io as it is now, so rehearse libs before cli and query when libs moves; the upload itself (token, crate-name ownership, crates.io's own checks, rate limits); and the per-crate tags, GitHub releases, Docker image and binaries, which only the real tag runs.

## After a cli release

`publish.yml` creates the GitHub release of `flusso-cli-vX.Y.Z` as a draft; `Release` attaches the binaries and installers and publishes it, marked latest only at the highest stable version. Its last job, **binaries uploaded**, fails unless the release holds an archive for every target dist planned (a build leg cancelled or failed, nothing attached), so a red run is the signal, and a release still in draft is the other.

The Docker image runs in the `docker` environment, which holds the Docker Hub secrets and asks for no approval: one approval (the publish) releases cli. To put the image behind the publish's reviewers too, set the repository variable `DOCKER_ENVIRONMENT` to `release`; each cli release then waits for two more approvals in the `docker` run (the platform builds, then the manifest merge). Unset it to go back.

To attach binaries to a release that has none, run `Release` by hand on a branch whose code is that release's, naming the tag: `gh workflow run release.yml --ref <branch> -f tag=flusso-cli-vX.Y.Z`. Re-running the tag's own run uses the workflow file at the tag, with whatever broke it.

## Hotfixing an older line

The same path on an older branch: land the fix on `main`, cherry-pick it into a pull request against `release/0.18` (`git cherry-pick -x <sha>`), merge it, merge the bump pull request, tag. A fix that only `release/0.18` needs goes there alone.

An older line's release never takes over from a newer one:

- the GitHub "latest release" is only ever `flusso-cli`'s, at the highest stable version;
- the Docker `latest` tag moves only for the highest stable cli version; `X.Y` follows its own line;
- the manual at the site root comes from the highest released `major.minor`, the newest tag inside it;
- the editor schemas' `latest` is the highest `flusso-config` version, `v<minor>` its line's highest patch.

## Nightly and candidates

A **nightly** is `main` as it stands, built once a day when `main` moved. A **candidate** is a line's next patch as it stands, built on every push to `release/X.Y`. Neither is a release: nothing goes to crates.io, and either may break.

`prerelease.yml` builds them through the release workflows (`release.yml`, `docker-image.yml`), with the binary's version set to the pre-release's (`0.20.0-nightly`, `0.19.1-rc`), into a draft. Only when the binaries and the image both built does the draft replace the channel's earlier pre-release; a failed build leaves the previous one in place, and a failed nightly is built again the next night. A failed candidate is built again on the line's next push, or now: `gh workflow run prerelease.yml --ref release/X.Y` (`--ref main` for a nightly).

To use one:

- **Docker**: `alias2k/flusso:nightly` or `alias2k/flusso:0.19-rc` ([Ship with Docker](../deploy/docker.md)).
- **Binaries**: the pre-release `flusso-cli-v0.20.0-nightly` or `flusso-cli-v0.19.1-rc` on the releases page, with the same installer script a release has.
- **Crates**, through git; cargo finds each crate by name in the workspace:

  ```toml
  [dependencies]
  flusso-query = { git = "https://github.com/alias2k/flusso", branch = "main", features = ["derive"] }
  # or a line: branch = "release/0.19"
  ```

## Commit conventions

Conventional Commits with the crate as scope: `fix(engine): …`, `feat(query): …`, `docs(book): …`. The type decides the changelog heading (`feat` → Added, `fix` → Fixed, the rest → Other); what the commit changes decides which crate's changelog it lands in.

## Where this shows up

- The setup the workflows need (crates.io token, environments, the reviewers, the rulesets, the release App, Docker Hub) is in `RELEASING.md` at the repository root.
- Image tags: [Ship with Docker](../deploy/docker.md).
- The versioned editor schemas at `alias2k.github.io/flusso/schemas/` and the manual at the site root: [Writing docs](writing-docs.md#where-the-book-is-published).
- What a green build runs: [Testing](testing.md).
