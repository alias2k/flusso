# Releasing

`main` is the nightly; each minor lives on its own `release/X.Y` branch. A release is one press of the **Release a line** button on that branch and one approval by an owner of the alias2k organization. Nothing publishes on a merge.

## The model

| Where | What it is | What it publishes |
| --- | --- | --- |
| `main` | the trunk, **nightly** | the `nightly` Docker image and binaries on a rolling GitHub pre-release; nothing on crates.io |
| `release/X.Y` | one minor: a **release candidate** until tagged, then its maintenance line | the `X.Y-rc` Docker image and binaries on a rolling pre-release; nothing on crates.io |
| a group tag on `release/X.Y` | **the release** | the group's crates on crates.io, then per-crate tags, the Docker image, the binaries, the manual and the editor schemas |

The branch fixes `major.minor`. Only the patch ever moves, and only on a release line. Fixes land on `main` first and reach a line through a cherry-pick pull request; a fix for code `main` no longer has goes to the line alone.

## Releasing a line

1. **Press the button.** Actions → **Release a line** → Run workflow. Pick the release branch in the "Use workflow from" dropdown (`release/0.19`) and press Run. Nothing is typed: the line is the branch you picked, and `group` stays at `all`. Or:

   ```sh
   gh workflow run release-line.yml --ref release/0.19
   ```

2. **Approve.** When the run reaches *publish to crates.io* it waits for an organization owner ("Review deployments"). Its summary lists every crate and version about to be published and the commit; approve when that's what you mean to release. One approval covers the whole press, every group.
3. **Check the summary.** The run ends with what was released (each crate, with its crates.io page and GitHub release), the runs the tags started (binaries, Docker, the manual), and what is still to check: for a cli release, that the `Release` run's last job, *binaries uploaded*, ends green.

A press with nothing to release says so and ends green, changing nothing. A press that stops says why in its first red step; fix that, then press again (below).

To try it first, tick `dry-run`: the same run with nothing merged, tagged or uploaded and no approval asked. It checks the open bump pull request's head (else the line's tip), reports each refusal as a warning, and runs the exact `cargo publish` with `--dry-run`. Do one before a line's first release.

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

The bot rebuilds the branch from the line's tip on every push. The button merges it (as the release App, which the line's ruleset lets merge pull requests without a review, and push nothing directly) once its required checks passed, so it needs no approval of its own: the publish's approval is the gate, and the run's summary links the bump it merged.

> ℹ️ **Info** — release-plz can't do this job. It compares each crate with the newest version on crates.io, or with the highest git tag in `git_only` mode, whatever line that version came from, so on `release/0.18` it would diff against 0.19.0. It also has no patch-only mode: a breaking commit or a semver-check failure takes a 0.x crate to the next minor.

## Who can release

Any owner of the alias2k organization. Two things stand between a commit and crates.io:

- **The `release` environment's required reviewers, the organization's owners.** Every publish, a press of the button or a hand-pushed tag, waits in the Actions UI ("Review deployments") until one of them approves it; one approval is enough, and whoever pressed the button or pushed the tag may approve their own run. This is the gate: a run reads its workflow from the line or the tag, so a commit whose copy skips the checks still waits for the approval before it can read `CARGO_REGISTRY_TOKEN`, which only that job sees. Administrators can't bypass it.
- **Tag rulesets** on the group tags (`libs-v*`, `cli-v*`, `query-v*`) and on the per-crate release tags (`flusso-*-v*`, less the `-nightly` and `-rc` pre-release tags): only the organization's owners, and the release App (which pushes the button's group tags and every per-crate tag), can create, move or delete them.

The environment names its reviewers one by one (GitHub takes up to six users or teams, and the organization has no owners team), so **the list is kept by hand**: when the organization's owners change, change the `release` environment's reviewers and nothing else (the rulesets name the organization-owner role, not people). `gh api "orgs/alias2k/members?role=admin"` lists the owners; `RELEASING.md` has the call that sets the reviewers.

A repository administrator who isn't an organization owner (today `hansbaas-a2k`) merges pull requests, cuts lines and runs workflows like anyone with write access, so they can press the button (and a dry run needs nothing more), but can neither approve a publish nor push a group or release tag. Being an administrator, they can still edit the repository's environments and rulesets, so the gate keeps out mistakes, not an administrator set on getting around it.

What the gate does not cover: anyone approving a run without reading it approves whatever its workflow file does. Before approving, check that the run is the button on the line you mean (or the tag you pushed) and that its summary lists the crates and versions you mean to release.

## What the button does

In order, stopping at the first thing that isn't right (`release-line.yml`; the publish itself is `publish-groups.yml`, which a hand-pushed tag runs too):

1. **The line** is the branch the run was started on. Anything but a `release/X.Y` branch (`main`, a work branch, a tag) stops the run, saying what to pick. The run reads its workflow and scripts from that line: the tooling on a line is what releases that line, so **a fix to the release tooling is backported to each maintained line**, like any other fix.
2. **The bump.** An open bump pull request (`release-bump/X.Y`) is merged once its required checks passed (waited for up to 120 minutes), and only at the head whose checks were read: a bump the bot refreshed meanwhile stops the run. Then the line's required checks on the merge commit are waited for the same way.
3. **What is pending.** Each group (or the one named in `group`) whose manifest version isn't finished: a crate not on crates.io, without its crate tag, or without its GitHub release. Nothing pending: the run says so and ends green.
4. **Every check, before any tag.** For each group, in dependency order, `verify` refuses unless:
   - the commit is on `release/X.Y`;
   - the group's manifests there hold that version, and the version rules hold;
   - the group tag, when it exists already, is at the commit, and no crate of the group is already tagged, or on crates.io, at that version from another commit;
   - every required check of `release/X.Y` passed on the commit;
   - every crate of another group it depends on is on crates.io, not yanked, at the version the commit holds, or is released earlier in the same run;
   - no group it depends on holds a change, at that commit, that no release of it holds (the bump pull request's rule, above) unless the same run releases it: a cli release over a libs fix not released would ship binaries crates.io's libs don't match.
   Then the summary lists every crate and version about to be published.
5. **The approval**, then, in the `release` environment: the group tags at the commit, one push each, as the release App (each carries a trailer, `Released-by: release-line.yml`, so the `publish` run its push starts leaves it to the button); then one `cargo publish` for every crate not on crates.io yet, a dependency before its dependents (`flusso-kernel-derive` before `flusso-kernel`, the libs before cli and query, `flusso-query-derive` before `flusso-query`), cargo waiting for each to reach the index before its dependents.
6. **The release tags**: each crate's `flusso-…-vX.Y.Z`, one push each as the release App, which start what a release starts: the Docker image and the binaries on `flusso-cli-v*`, the manual and the schemas on `flusso-{config,cli,query}-v*`. Each crate gets a GitHub release with its changelog section. Then the summary.

Only the publish job sees `CARGO_REGISTRY_TOKEN`; the merge, the group tags and the release tags use the release App's token, in the steps that need it; everything else reads with the workflow's own read-only token.

**Two presses** of one line run one after the other: the second finds what the first left, most often nothing. Don't push a group tag by hand while a press runs: a press refuses to start while a hand-pushed tag of its line is still publishing, but a tag pushed after it started runs beside it, and both then wait for an approval for the same crates (approve one; the other skips what is published or fails, and a re-run finishes).

## When the button stops

Its first red step says why. Nothing it did before is lost, and nothing is done twice when it's pressed again:

- **CI not green yet** (the bump's or the line's, past 120 minutes) or **failed**: fix the line (a new commit), wait for its checks, press again.
- **The bump couldn't be merged**: the bot refreshed it after its checks were read, or the release App can't merge into the line (`RELEASING.md`); press again.
- **A check refused** (step 4): nothing was tagged or published. A dependency group not released yet is released by the same press unless `group` left it out; a refusal that needs a code change needs a new commit, and so a new patch.
- **Rejected or never approved**: nothing was tagged or published; press again to ask again.
- **Failed partway** (a `cargo publish` error, a network failure; an `::error::` line names the command): press again. A published crate is skipped, a tag already at the commit is kept, the per-crate tags and releases already made are kept. A version is made of one commit: if the fix needs new code, that's the next patch, since a tag is never moved and a crate version on crates.io is permanent (it can be yanked, never replaced).

**A tag is the one step that can't be taken back**, and the button takes it only after the approval.

## Pushing a group tag by hand

Still possible, for one group, and not the documented path. After the bump pull request is merged and its merge commit's checks are green:

```sh
git fetch origin && git checkout origin/release/X.Y
git tag libs-vX.Y.Z && git push origin libs-vX.Y.Z
```

`publish.yml` runs `publish-groups.yml` for that group alone, with the same checks, the same approval and the same publish as the button; the tag just replaces steps 1 to 3. A group needs the groups it depends on released first (tag libs, wait for its publish, then cli and query). When a check refuses, fix the cause and re-run the failed job (Actions → the run → "Re-run failed jobs"); a tag the button pushed is finished by pressing the button again, not by re-running its `publish` run. A pre-release tag (`cli-vX.Y.Z-rc.N`) is no release.

## What a dry run proves

A dry run packages every crate (what each `.crate` holds) and builds it from its package as crates.io would get it. The crates of one press are verified against each other's packages (cargo 1.90 publishes several packages in one command and resolves them from a local overlay), so `flusso-query` builds against the `=X.Y.Z` derive and cli against the line's libs when the press releases them too. It can't prove: a dependency on a group the press doesn't release resolves from crates.io as it is now; the upload itself (the token, the crate names' owners, crates.io's own checks, rate limits); the merge (the App's permission on the line); and the tags, GitHub releases, Docker image and binaries, which only the real press makes.

## After a cli release

The release tags step creates the GitHub release of `flusso-cli-vX.Y.Z` as a draft; `Release` attaches the binaries and installers and publishes it, marked latest only at the highest stable version. Its last job, **binaries uploaded**, fails unless the release holds an archive for every target dist planned (a build leg cancelled or failed, nothing attached), so a red run is the signal, and a release still in draft is the other.

The Docker image runs in the `docker` environment, which holds the Docker Hub secrets and asks for no approval: one approval (the publish) releases cli. To put the image behind the publish's reviewers too, set the repository variable `DOCKER_ENVIRONMENT` to `release`; each cli release then waits for two more approvals in the `docker` run (the platform builds, then the manifest merge). Unset it to go back.

To attach binaries to a release that has none, run `Release` by hand on a branch whose code is that release's, naming the tag: `gh workflow run release.yml --ref <branch> -f tag=flusso-cli-vX.Y.Z`. Re-running the tag's own run uses the workflow file at the tag, with whatever broke it.

## Hotfixing an older line

The same path on an older branch: land the fix on `main`, cherry-pick it into a pull request against `release/0.18` (`git cherry-pick -x <sha>`), merge it, then press the button on `release/0.18`. A fix that only `release/0.18` needs goes there alone.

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
