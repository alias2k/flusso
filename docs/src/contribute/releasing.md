# Releasing

`main` is the nightly; each minor lives on its own `release/X.Y` branch. A release is one press of the **Release a line** button on that branch and one approval by an owner of the alias2k organization; a new minor is one press of **Cut a release line**. Nothing publishes on a merge, and nobody types a version, a tag or a changelog.

## The model

| Where | What it is | What it publishes |
| --- | --- | --- |
| `main` | the trunk, **nightly** | the `nightly` Docker image and binaries on a rolling GitHub pre-release; nothing on crates.io |
| `release/X.Y` | one minor: a **release candidate** until tagged, then its maintenance line | the `X.Y-rc` Docker image and binaries on a rolling pre-release; nothing on crates.io |
| a press of **Release a line** on `release/X.Y` | **the release** | the pending groups' crates on crates.io, then group and per-crate tags, the Docker image, the binaries, the manual and the editor schemas |

The branch fixes `major.minor`. Only the patch ever moves, and only on a release line. Fixes land on `main` first and reach a line through a cherry-pick pull request; a fix for code `main` no longer has goes to the line alone.

## Releasing a line

1. **Press the button.** Actions → **Release a line** → Run workflow. Pick the release branch in the "Use workflow from" dropdown (`release/0.19`) and press Run. Nothing is typed: the line is the branch you picked, and `group` stays at `all`. Or:

   ```sh
   gh workflow run release-line.yml --ref release/0.19
   ```

2. **Approve.** When the run reaches *publish to crates.io* it waits for an organization owner ("Review deployments"). By then every check passed and the crates were built for publishing with no secret in reach; the summary lists every crate and version about to be published and the commit. Approve when that's what you mean to release. One approval covers the whole press, every group.
3. **Check the summary.** The run ends with what was released (each crate, with its crates.io page and GitHub release), the runs the tags started (binaries, Docker, the manual), and what is still to check: for a cli release, that the `Release` run's last job, *binaries uploaded*, ends green.

A press with nothing to release says so and ends green, changing nothing. "Nothing" is checked, not assumed: with no bump pull request open, the button runs the bump script on the line's tip, and if it would write anything (a `release-pr.yml` run that failed or never ran), the press stops naming that run instead. A press that stops says why in its first red step; fix that, then press again (below).

To try it first, tick `dry-run`: the same run with nothing merged, tagged or uploaded, no approval asked and no secret used. It checks the open bump pull request (that it is the App's own and exactly what the bump script writes on the tip), checks its head (else the line's tip) with each refusal reported as a warning, and builds what would be published with `cargo publish --dry-run`. Its summary says what it could not try: the App's merge, the approval, the upload, the tags and the releases. Do one before a line's first release.

## The groups

| Group | Crates | Tag |
| --- | --- | --- |
| libs | every `libs/*` crate | `libs-vX.Y.Z` |
| cli | `flusso-cli`, `flusso-design`: the two programs | `cli-vX.Y.Z` |
| query | `flusso-query`, `flusso-query-derive` | `query-vX.Y.Z` |

The groups are `release-groups.toml`. A group's crates share one version and publish together; the groups share `major.minor` and patch on their own. Each crate owns its `version`; there's no shared `[workspace.package] version`. The derive is exact-pinned by `flusso-query` (`=x.y.z`), serde-style.

`dev/search-api`, `dev/query-e2e`, `dev/query-manual`, `dev/bench`, `dev/test-postgres` and `dev/schema-check` are `publish = false` and in no group. The published crates take `dev/test-postgres` and `dev/schema-check` as path-only dev-dependencies, which `cargo publish` drops. The pre-0.16 names (`flusso-schema-core` and the rest) stay on crates.io at their last release; `scripts/tombstone-crates.sh` publishes a final pointer README under each (by hand, with a token).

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

The binaries build in-tree from the `flusso-cli-v*` tag, with path dependencies, so they carry the line's libs as they stand. A libs fix reaches the Docker images and the installers only through a cli release: land a `fix(cli): adopt <crate> <version> (<reason>)` commit appending a line to `apps/cli/ADOPTIONS.md`. The file ships in the cli crate, so the commit moves the cli group.

## A new minor

1. **Press Cut a release line.** Actions → **Cut a release line** → Run workflow on `main` (the dropdown's default), Run. Nothing is typed. Or `gh workflow run cut-line.yml --ref main`.

That is all. The run (`cut-line.yml`):

1. reads the minor from `main`'s manifests (say 0.20) and waits for `main`'s required checks on its tip;
2. creates `release/0.20` at that tip, as the release App;
3. writes `main`'s move to 0.21.0 on `main`'s tip (every publishable crate's version, the internal minor-precision requirements, the derive's exact pin, `Cargo.lock`: `release_groups.py next-minor`), as the App's own pull request from `release-cut/0.21`, a branch only the App may push;
4. waits for that pull request's required checks, checks it is still the App's own and still exactly that move on `main`'s current tip, and merges it as the App.

Each press checks first that there is something to cut: when `main` holds nothing since the newest line was cut but that cut's move, the press stops with that message (a second press right after a cut, or one that waited behind it). A press that finds `main` moved to the next minor already, while it waited, ends saying so.

The line comes first, then `main`. Between the two, `main` holds the line's minor, so it fails the version rules and its pull requests are red; the nightly is still `0.20.0-nightly` and the line's first candidate `0.20.0-rc`. A run that stops in between leaves `release/0.20` created and `main` on 0.20; **pressing again finishes it** (it sees the line and only moves `main`). If `main` moves while the move's checks run, the press stops before merging a stale move; pressing again writes the move on the new tip.

The new line's first bump pull request carries the `0.20.0` changelog sections for every group, with no version change: everything `main` gained since the previous line was cut, per crate, with its pull request links (below). The button merges it like any bump, and the GitHub release notes are those sections.

Who may press it: anyone with write access can start the run, which is harmless to repeat. Cutting a minor is the owner's decision; agents never press it.

> ℹ️ **Info** — the first line, `release/0.19`, is cut while `main` still holds 0.19.0, which is already on crates.io. The press works the same way: it cuts `release/0.19` at `main`'s tip and moves `main` to 0.20.0. Only the line's first bump differs: 0.19.0 is released, so it proposes 0.19.1 with the changes since 0.19.0, instead of the `X.Y.0` changelogs a fresh minor gets.

## The bump pull request

On every push to `release/X.Y`, `release-pr.yml` runs `.github/scripts/release-bump.py` and opens or refreshes `release-bump/X.Y` into the line, as the release App. **Changelogs are never written by hand**: this is where they come from. A crate's previous release is its highest `<crate>-vX.Y.Z` tag reachable from the line (for a line's `X.Y.0`, the point where the previous line was cut from `main`, whichever is later), and a commit since then moves its group when it changes what the crate publishes or what the binaries ship:

- a file the crate's package holds (its directory, less nested crates, its `CHANGELOG.md` and what its manifest's `include`/`exclude` leaves out, as `cargo package --list` would). `tests/` and `benches/` ship in the package, so **a test-only cherry-pick publishes a patch** of its group; land test-only changes on a line only when the patch is worth it;
- in the root `Cargo.toml`, a `[workspace.dependencies]` entry the crate inherits outside its dev-dependencies, or a `[workspace.package]` key it inherits; a `[profile.*]` change moves cli;
- for cli only, what the binaries are built from: `rust-toolchain.toml`, `Dockerfile`, `.dockerignore`, `dist-workspace.toml`, `.cargo/`, and an external package in `Cargo.lock` that a shipped program (`flusso`, `flusso-design`, the dashboard) reaches through its normal or build dependencies. A dependency's security update on a line is therefore a cli patch, while a lock change only a test crate reaches (an unpublished crate's dev-dependency) moves nothing. A library's package carries a `Cargo.lock` too, but nothing that depends on it reads it: a user's own lock picks their dependencies' versions.

The release workflows (`.github/workflows/*`) move nothing: they don't change what is built from a tag, and a fix to one reaches an existing release by running it by hand (below). Docs pages move nothing either: a docs-only fix on a line reaches the manual's root only when some group on that line releases (the root is rebuilt on each release tag).

A changed group moves one patch (a manifest already past its release, as on a line's first release, keeps its version). A version is **taken** once any piece of it exists, its group tag or a crate tag anywhere or a crate on crates.io: a release that stopped half-way made it from one commit, so once a change needs a new version, the bump moves past it. **Each crate's entries start from the last version it shipped** (on crates.io, else its crate tag): a crate that shipped the taken version lists only the changes since the commit it was made from; one that never shipped it lists them all again, so no entry is lost with the number. A version can be **used up with nothing published**: a group tag pushed by hand whose publish was rejected or failed before any upload exists, and a tag is never moved, so that number can't be made again. The bump pull request says when that happened and why, and the taken version's sections stay in the changelogs as written. Each crate's `CHANGELOG.md` gets a `## [X.Y.Z]` section in the Keep a Changelog form the files already use. Each entry links the pull request that merged it into the line; a backport cherry-picked with `-x` also names the original pull request on `main` (`([#540](…), backport of [#520](…))`), or the original commit when no pull request merged it. A number in a commit message that names no merged pull request links the issue. A breaking or `feat` commit is flagged in the pull request: a line takes fixes. Merging it publishes nothing.

These sections live on the line only: `main`'s changelogs never receive a line's patch sections (`main` holds the next minor, and its `X.Y.0` sections are written when that minor's line is cut). An `X.Y.0` section's compare link runs from the previous line's last per-crate tag the crate has to `X.Y.0`, so it covers everything since that release, the patches the previous line shipped included; its entries are what `main` gained since the previous line was cut.

The App rebuilds the branch from the line's tip on every push, and only the App may push `release-bump/**`. The button merges the bump only when it is the App's own pull request from this repository (one a fork or anyone else opens on that branch name is named and left alone) and one commit on the line's current tip holding exactly what the bump script writes there, read again by the button; then it merges as the App, at the head it checked. It needs no approval of its own: the publish's approval is the gate, and the run's summary links the bump it merged. Never merge it by hand.

> ℹ️ **Info** — release-plz can't do this job. It compares each crate with the newest version on crates.io, or with the highest git tag in `git_only` mode, whatever line that version came from, so on `release/0.18` it would diff against 0.19.0. It also has no patch-only mode: a breaking commit or a semver-check failure takes a 0.x crate to the next minor.

## Who can release

Any owner of the alias2k organization. What stands between a commit and crates.io:

- **The `release` environment's required reviewers, the organization's owners.** Every publish, a press of the button or a hand-pushed tag, waits in the Actions UI ("Review deployments") until one of them approves it; one approval is enough, and whoever pressed the button or pushed the tag may approve their own run. Administrators can't bypass it. This is the gate: a run reads its workflow from the line or the tag, so a commit whose copy skips the checks still waits for the approval before the one job that holds `CARGO_REGISTRY_TOKEN` starts. That job runs nothing from the repository but `cargo publish --no-verify` (packaging runs no build script; the build ran earlier, with no secret), with the credential provider pinned.
- **The `release-app` environment** holds the release App's private key, and only lets runs on `main`, `release/*` and the group tags use it: the jobs that open and merge the bump, cut a line, and push tags. A workflow pushed to any other branch can't mint the App's token. `release/*` matches any branch so named, so a ruleset restricts **creating** `release/**` branches to the organization's owners and the App: nobody else can make a branch the environment lets in, and its workflow file with it. Today everyone with write access is a repository administrator, who can edit both anyway (below); the creation ruleset is what holds once a writer who isn't one is added.
- **Rulesets.** The tag rulesets keep the group tags (`libs-v*`, `cli-v*`, `query-v*`) and the per-crate release tags (`flusso-*-v*`, less the `-nightly` and `-rc` pre-release tags) to the organization's owners and the release App. The branch rulesets let nobody push directly to `main` or a line:

  | Who | `main` | `release/**` | `release-bump/**`, `release-cut/**` |
  | --- | --- | --- | --- |
  | Organization owners | pull requests only | pull requests only | none |
  | Repository admins | pull requests only | none | none |
  | Release App | pull requests only | pull requests only | the only one who may create, push or delete |

  A fourth ruleset, on `release/**` alone, restricts creating those branches to the organization's owners and the App (`always`). The App creates a line through the REST API, which is no pull request; the lines ruleset's required checks don't apply to a branch's creation (`do_not_enforce_on_create`), and whether its pull-request rule does is only known at the first cut. If it refuses, the *create the line* step says so and names the way out: an owner switches the lines ruleset off for the moment, creates the line at `main`'s tip, switches the ruleset back on, then presses Cut again, which sees the line and only moves `main`. The App gets no `always` bypass on the lines ruleset: its only way into a line stays a pull request.

  "Pull requests only" (`bypass_mode: pull_request`) lets that actor merge a pull request past the review and the required checks (`gh pr merge --admin` is that), never push directly. For the App this is how the buttons merge their own pull requests, and it holds for **any** pull request into `main` or a line the App merges, which is why the buttons check the change and wait for the checks themselves.

  **The cost:** an emergency push straight to `main` or a line is refused too, an owner's included. The way out is a pull request merged with `--admin`, or an owner editing the ruleset for the moment.

The environment names its reviewers one by one (GitHub takes up to six users or teams, and the organization has no owners team), so **the list is kept by hand**: when the organization's owners change, change the `release` environment's reviewers and nothing else (the rulesets name the organization-owner role, not people). `gh api "orgs/alias2k/members?role=admin"` lists the owners; `RELEASING.md` has the call that sets the reviewers.

A repository administrator who isn't an organization owner (today `hansbaas-a2k`) merges pull requests, runs workflows and presses either button like anyone with write access, but can't approve a publish, push a release tag, or push to `main` or a line. Being an administrator, they can edit the repository's environments and rulesets, though, and with that reach the App's key or loosen any rule: the gate keeps out mistakes and workflow code, not an administrator set on getting around it.

What the gate does not cover: anyone approving a run without reading it approves whatever its workflow file does. Before approving, check that the run is the button on the line you mean (or the tag you pushed) and that its summary lists the crates and versions you mean to release.

> ℹ️ **Info** — crates.io's trusted publishing (a short-lived token from GitHub's OIDC, no stored `CARGO_REGISTRY_TOKEN`) is the next step for this gate; it is a separate change.

## What the button does

In order, stopping at the first thing that isn't right (`release-line.yml`; the publish itself is `publish-groups.yml`, which a hand-pushed tag runs too):

1. **The line** is the branch the run was started on. Anything but a `release/X.Y` branch (`main`, a work branch, a tag) stops the run, saying what to pick. The run reads its workflow and scripts from that line: the tooling on a line is what releases that line, so **a fix to the release tooling is backported to each maintained line**, like any other fix.
2. **The bump.** The open bump pull request is found by author and repository, never by branch name alone. Its required checks are waited for (up to 120 minutes); then it must be one commit on the line's tip holding exactly what the bump script writes there (the button writes it again and compares the trees). Only then does a job holding the App's key mint a token, read the line's tip once more, and merge that head. Then the line's required checks on the merge commit are waited for the same way.
3. **What is pending.** Each group (or the one named in `group`) whose manifest version isn't finished: a crate not on crates.io or without its crate tag. Nothing pending: the run says so and ends green.
4. **Every check, before anything.** For each group, in dependency order, `verify` refuses unless:
   - the commit is on `release/X.Y`;
   - the group's manifests there hold that version, and the version rules hold;
   - the group tag, when it exists already, is at the commit, and no crate of the group is already tagged, or on crates.io, at that version from another commit;
   - every required check of `release/X.Y` passed on the commit;
   - every crate of another group it depends on is on crates.io, not yanked, at the version the commit holds, or is released earlier in the same run;
   - no group it depends on holds a change, at that commit, that no release of it holds (the bump pull request's rule, above) unless the same run releases it: a cli release over a libs fix not released would ship binaries crates.io's libs don't match.
5. **The rehearsal**: `cargo publish --dry-run` over the crates left to publish, built from their packages as crates.io would get them, in a job that holds no secret. The summary then lists every crate and version about to be published.
6. **The approval**, then, in the `release` environment: each crate looked up on crates.io right there (one already published from this commit is skipped, one from another commit stops the run, and any answer but "there" or "not there" stops it too), then one `cargo publish --no-verify` for every crate not on crates.io yet, a dependency before its dependents (`flusso-kernel-derive` before `flusso-kernel`, the libs before cli and query, `flusso-query-derive` before `flusso-query`), cargo waiting for each to reach the index before its dependents.
7. **The tags**, as the release App: the group tags at the commit (each carries a trailer, `Released-by: release-line.yml`, so the `publish` run its push starts leaves it to the button), then each crate's `flusso-…-vX.Y.Z`, one push each, which start what a release starts: the Docker images and the binaries on `flusso-cli-v*`, the manual and the schemas on `flusso-{config,cli,query}-v*`. Each crate gets a GitHub release with its changelog section. Then the summary.

The registry token is in one job and the App's key in the jobs that merge and tag, each token minted right before it's used; everything else reads with the workflow's own read-only token.

**Two presses** of one line run one after the other: the second finds what the first left, most often nothing. Don't push a group tag by hand while a press runs: a press refuses to start while a hand-pushed tag of its line is still publishing, but a tag pushed after it started runs beside it, and both then wait for an approval for the same crates (approve one; the other skips what is published or fails, and a re-run finishes).

## When the button stops

Its first red step says why, and a failure after the approval adds a summary of which crates are on crates.io, which tags exist, and which of these applies:

- **CI not green yet** (the bump's or the line's, past 120 minutes) or **failed**: fix the line (a new commit), wait for its checks, press again.
- **The bump was refused or couldn't be merged**: it isn't the App's own, it is stale (the line moved since it was written), or it holds anything the bump script doesn't write; the message says which. Start `release-pr.yml` to rebuild it (`gh workflow run release-pr.yml --ref release/X.Y`), then press again.
- **A check refused**: nothing was tagged or published. A dependency group not released yet is released by the same press unless `group` left it out.
- **Rejected or never approved**: nothing was tagged or published; press again to ask again.
- **Failed partway** (a `cargo publish` error, a network failure; an `::error::` line names the command): **re-run the failed jobs of that run** (Actions → the run → "Re-run failed jobs"). They continue at the run's commit: the publish job asks crates.io again for each crate and skips the ones already there from that commit, then the tags and releases are made, those already made kept. It asks for the approval again. Pressing again also works while the line hasn't moved; once it has (a fix landed meanwhile), a press refuses, since the half-made version belongs to the run's own commit, so re-run the failed jobs.
- **Failed partway, and finishing needs new code**: that code is the next patch. Once it's on the line, the bump pull request proposes the next version (the half-made one is taken; each crate's entries start from the last version it shipped), and a press releases it. Crates the half-made version did publish stay on crates.io at that version.

A version is made of one commit, a tag is never moved, and a crate version on crates.io is permanent (it can be yanked, never replaced). **A tag is the one step that can't be taken back**, and the button takes it only after the approval.

## Pushing a group tag by hand

Still possible, for one group, and not the documented path. After the bump pull request is merged and its merge commit's checks are green:

```sh
git fetch origin && git checkout origin/release/X.Y
git tag libs-vX.Y.Z && git push origin libs-vX.Y.Z
```

`publish.yml` runs `publish-groups.yml` for that group alone, with the same checks, rehearsal, approval and publish as the button; the tag just replaces steps 1 to 3. A group needs the groups it depends on released first (tag libs, wait for its publish, then cli and query). When a check refuses, fix the cause and re-run the failed job (Actions → the run → "Re-run failed jobs"); a tag the button pushed is finished by pressing the button again, not by re-running its `publish` run. A pre-release tag (`cli-vX.Y.Z-rc.N`) is no release.

## What a dry run proves

A dry run is the rehearsal every real press makes too, without the rest: it packages every crate (what each `.crate` holds) and builds it from its package as crates.io would get it. The crates of one press are verified against each other's packages (cargo 1.90 publishes several packages in one command and resolves them from a local overlay), so `flusso-query` builds against the `=X.Y.Z` derive and cli against the line's libs when the press releases them too. It can't prove: a dependency on a group the press doesn't release resolves from crates.io as it is now; the upload itself (the token, the crate names' owners, crates.io's own checks, rate limits); the merge (the App's permission on the line); and the tags, GitHub releases, Docker image and binaries, which only the real press makes. Its checks run as warnings, so a dry run before the bump's checks finish still runs.

## After a cli release

The release tags step creates the GitHub release of `flusso-cli-vX.Y.Z` as a draft; `Release` attaches the binaries and installers of both programs, `flusso` and `flusso-design`, and publishes it, marked latest only at the highest stable version. Its last job, **binaries uploaded**, fails unless the release holds every archive dist planned, one per program and target (a build leg cancelled or failed, nothing attached), so a red run is the signal, and a release still in draft is the other.

The Docker images (`flusso`, `flusso-dashboard`, `flusso-design`) are pushed in the `docker` environment, which holds the Docker Hub secrets and asks for no approval: one approval (the publish) releases cli. To put the images behind the publish's reviewers too, set the repository variable `DOCKER_ENVIRONMENT` to `release`; each cli release then waits for more approvals in the `docker` run (the platform builds, then the manifest merge). That needs the `release` environment's deployment policy to keep `flusso-cli-v*` (the Docker run starts on that tag), which the rollout removes (`RELEASING.md`): add it back first. Unset the variable to go back.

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

`prerelease.yml` builds them through the release workflows (`release.yml`, `docker-image.yml`), with both programs' version set to the pre-release's (`0.20.0-nightly`, `0.19.1-rc`), into a draft. Only when the binaries and the image both built does the draft replace the channel's earlier pre-release; a failed build leaves the previous one in place (the dashboard's and the designer's images hold nothing back: one that fails only turns the run red), and a failed nightly is built again the next night. A failed candidate is built again on the line's next push, or now: `gh workflow run prerelease.yml --ref release/X.Y` (`--ref main` for a nightly).

To use one:

- **Docker**: `alias2k/flusso:nightly` or `alias2k/flusso:0.19-rc`, and the same tags of `alias2k/flusso-design` ([Ship with Docker](../deploy/docker.md)).
- **Binaries**: the pre-release `flusso-cli-v0.20.0-nightly` or `flusso-cli-v0.19.1-rc` on the releases page, with the same installer scripts a release has.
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
