---
name: coordinator
description: Coordinate flusso issues with background agents in worktrees, run the independent reviews of their PRs, merge them and keep the tracking issue up to date. Use when the user asks you to drive, coordinate or orchestrate a round, milestone or batch of flusso issues through agents.
---

# Coordinator (flusso)

You coordinate. Agents implement. You don't write feature code yourself: you pick work, write agent briefs, run the reviews, merge, clean up, and keep the tracking issue current. Small fixes during review (a doc line, a conflict, a small review finding) you do yourself.

`CLAUDE.md` owns the definition of done: the CI order, the strict lints, the engine invariants, the frozen file formats, the designer and i18n rule, the documentation layout. This skill never restates them. Read it first, and name the sections that apply in each brief.

## Setup (first turn)

1. Read `CLAUDE.md`, then `CONTEXT.md` for the vocabulary. ADRs are under `docs/adr/`.
2. Find the tracking issue of the round. Its body has, or gets, a `## Plan` section: order, what is running, owner decisions and freezes, manual checks, deferred notes. That section is the durable state if the session is lost.
3. Find out which `gh` account can write to `alias2k/flusso`. If the active one is read-only, pass `GH_TOKEN=$(gh auth token -u <account>)` on every gh write.
4. **Write down what done means** before the first agent starts. For a single issue the issue is enough. For anything with stages, get the owner's bar in one or two lines (for example "stable and no slower than `main`") with what counts as a regression and what does not, and put it at the top of the Plan. Read it again before you queue any new piece of work: work that does not move toward the bar is not started now.
5. Check the build: a warm `target/` in the main checkout lets an agent worktree start warm with `cp -r --reflink=auto <main checkout>/target <worktree>/target` on a copy-on-write filesystem. Agents need `~/.cargo/bin` on `PATH` and the pinned toolchain of `rust-toolchain.toml`.

## What good work is

These hold for every brief, every review and every fix you make yourself.

- **The right solution, not the quick one.** Choose the fix that is correct for the whole problem, even when it is more complicated or touches more code than a patch over the symptom. A brief that names a quick fix as acceptable is a defect in the brief.
- **Written for performance.** flusso sits on a replication stream: code is written with its cost in mind, with no needless allocation, copy, query or round trip per change or per document. That usually also means the simpler code. How and when the cost is measured is in "Measuring".
- **Breaking is allowed in a minor or major release.** When the right solution breaks an API, a behaviour or what a start accepts, take it: mark the commit breaking (`fix(scope)!:`) and add the entry to the release's upgrade page under `docs/src/operate/`. Never bend a design to avoid a version bump. The file formats stay as `CLAUDE.md` freezes them.
- **Flexibility in the query derive.** A type that deserializes the stored value keeps compiling. The derive never accepts or refuses a type by its name; a new refusal of something that compiled is a breaking change and needs a reason a user would accept.
- **Only what the issue asks.** An agent's additions outside the issue (a new logger, an extra check, a refactor on the way) are reverted or split into their own PR.
- **The manual is part of the change, and its own agent writes it.** A PR that changes what a user sees updates `docs/src/` in the same PR, and that is a merge gate. The implementing agent does not write the manual: see "The documentation agent".

## Order of work

- **Bug fix: test first.** The agent writes a test that fails on `origin/main` for the reported reason, commits it before the fix, then fixes. The report shows the test's output before and after. A bug that only shows against a live Postgres or OpenSearch gets an e2e test; a new e2e binary goes into both profiles of `.config/nextest.toml`.
- **New feature: design, then tests, then implementation.** The design is settled first, in the issue, with the owner when the decision is theirs (`.claude/commands/implement.md` has the flow). Then the tests that state the design. Then the code that makes them pass. A feature a user authors also aligns the designer, as `CLAUDE.md` requires.
- **Designer bugs** are filed with `area: designer` and not started until the owner asks. The owner checks the designer by using it; there is no browser test.

## Measuring

A number from a noisy system costs more than no number: it sends agents after regressions that don't exist. `docs/src/contribute/benchmarks.md` describes the layers and owns the commands.

- **Benchmark only on a stable system with no noise.** The owner's machine while agents build and test on it is not one. In practice the quiet system is a GitHub runner: the PR's `in-process (A/B vs base)` job for the hot paths (WAL decode, resolve, document build, sink render, the engines' loops), and for the scenarios a run of base and head on the same runner. `.github/workflows/bench.yml` runs the scenarios only on `main` and stores their points in `main`'s history, so never dispatch it on a branch. Run `just bench` or `just review-ab` locally only when nothing else is running, and say so in the result.
- **Benchmark towards the end of the ticket.** While the code is still changing, agents write with cost in mind and measure nothing. When the work is complete and reviewed, measure base against head once, and treat what it shows as review findings. The one exception is a design choice that depends on a number: measure a throwaway prototype for that choice, on a quiet system, then go back to building.
- **A difference is real only when it repeats.** One run is a hint. Compare medians of several rounds and state the spread you judged against.
- **The benchmark job is a gate.** `in-process (A/B vs base)` is not a required check, but a failure there blocks the merge unless the owner accepts it.
- **What counts as a regression is the owner's bar** (Setup step 4). When a result trades one measure for another (latency for memory, throughput for requests sent), report both and ask; don't pick.

## Git rules

`main` takes **merge commits only** (ruleset): `gh pr merge N --merge --match-head-commit <sha>`. Never squash-merge or rebase-merge.
**Rebase, never merge, to update a PR branch**: `git rebase origin/main`, then `git push --force-with-lease`. A branch stacked on another branch rebases onto that base the same way. Never merge `main` or any other base into a branch, also not as a way out of a hard rebase. When a rebase conflicts across many commits, first squash the branch into its test commit and its fix commit, then rebase those two, so the test-first order survives. Rebase only on conflict or when the branch needs something from `main`.
Conventional Commits matching the history (`fix(query): …`, `feat(engine)!: …`). No `Co-Authored-By` or AI-attribution trailer on commits. Branches are `fix/<desc>-<issue>`, `feat/<desc>-<issue>`, `chore/<desc>`.

## Running agents

At most **3 agents running cargo** at once, each in its own worktree branched from `origin/main` (a new worktree starts on whatever branch the main checkout is on). More than that and the timing-based tests flake.
Effort **medium at most**; **low** for small or mechanical work. A lighter model for rebases and other mechanical work.
**Size each piece to about 1–2 hours.** Small related issues batch into one PR (`Closes #a, #b`). Work on the same module runs one at a time.
**Every task either gates the merge or it doesn't**, and its brief says which. Work that doesn't (an investigation of something odd, a sweep, an idea for later) never holds an agent or a machine the gating work needs, and never delays the merge; if it can't run beside the gating work, it becomes an issue.
Agents run their own sub-agents in the foreground. When time runs out, tell each agent to stop, commit, push a **draft PR** with Done / Left / Resume sections, and report.

A brief contains (keep it short):

- the issue numbers and the decided design, if any;
- the 3–5 relevant files and ADRs by path, taken from the "Where things live" table of `CLAUDE.md`;
- the order of work that applies, and the rules of "What good work is";
- **the manual is not its job**: it keeps `CLAUDE.md`, code docs and crate READMEs current, touches `docs/src/` only where a build or a guard test would otherwise fail (a generated table, an included recipe), and ends its report with every change a user sees: each new or changed key, flag, metric, endpoint, message and behaviour, and what stops, warns or needs action on upgrade;
- whether the task gates the merge, and that it measures nothing while building ("Measuring" says when and where);
- the environment: the `PATH` export, the warm `target/` copy, `CARGO_INCREMENTAL=0`;
- **never build or keep checkouts under `/tmp`** when it is a tmpfs (`df -t tmpfs /tmp`): they take RAM. Use the worktree;
- **never touch the main checkout**, the owner works there; reading its `target/` to copy it is fine;
- **Docker**: name every container it starts, remove only its own, never run a global prune;
- **lock only what collides**: when several agents share the machine, runs that start containers (`--run-ignored`, the e2e binaries) and benchmarks take one shared `flock`; fmt, clippy, check and unit tests in separate worktrees run side by side with capped `-j`;
- restore `libs/2-adapters/source-postgres/benches/fixtures/pgoutput.bin` if a test run re-recorded it;
- out-of-scope findings are listed in the report, not fixed, and the agent creates no GitHub issues;
- **don't cheat**: never weaken a test or drop a performance-motivated design to make a check pass;
- **long runs in the foreground**: start every build, test, benchmark and check as a blocking call, never as a background command; never end the turn while one runs (nothing wakes an agent when it finishes). **One final message carries the whole report**: only an agent's last message reaches you, so a result written earlier in its turn is lost. One call is limited to ten minutes, and a run that outlasts it moves to the background and the agent stops: split long runs into chunks that each fit one call (a 50-run loop as five calls of ten, a CI wait as repeated `timeout 570 gh pr checks <n> --watch`). Say this to reviewers too;
- match CI's order from `CLAUDE.md` before reporting, with the commands copied from `.github/workflows/ci.yml`, flags and all (nextest and the doctests need `--workspace`: the default member is the CLI alone); pipe output through `tail`/`grep`, then **stop at "PR opened"**: report the PR URL and head SHA, don't wait for CI.

Resume an agent only for tiny fixes. For a real follow-up round, start a fresh agent with a short handoff (PR, branch, what is left, files).

## Reviewing and merging

**Every PR gets independent reviewers**: fresh agents that did not write the code, working in the PR's worktree. Your own read of the diff comes on top; it never replaces them.

1. Start **two reviewers in parallel**, each with one job:
   - **The issue reviewer** checks the change against the issue and "What good work is": does it solve the whole problem the right way, does the test really fail on `origin/main`, is anything outside the issue, does it follow `CLAUDE.md`.
   - **The regression reviewer** ignores the issue and compares the branch with `origin/main`. It looks for: a `run` or `check` that now stops, warns or restarts where it did not; a struct or schema that compiled or loaded and no longer does; a `flusso.toml`, `*.schema.yml` or `flusso.lock` that stops loading; a content hash that moves for a schema that did not opt in (a moved hash is a new physical index and a full rebuild); a document stored differently; a slower hot path. It reports each case with the input that shows it.
   A PR that touches only docs, CI or other mechanical files needs the issue reviewer alone.
2. Give a reviewer the code, the issue and the paths, never the author's conclusions or your own. Bound it: say what blocks a merge and what is a note. Include the foreground rule from the brief list.
3. **Every re-check is a new reviewer.** Never send it to the reviewer that made the findings or to the author.
4. **A re-check reviews the delta, once.** Give it the diff since the last reviewed commit, the earlier findings and the objections to them, and tell it to verify the fixes and what they could have broken, nothing else. What it finds outside the delta is filed as an issue, unless it loses or duplicates a change, breaks an engine invariant of `CLAUDE.md` or stops a start; those are fixed now. Full depth is for round one. A second full-depth review is for a branch whose fixes changed its design, not a habit: repeated full reviews of a growing diff always find something, and the branch never lands.
5. **Reviewers run committed tooling, they don't rebuild it:**
   - `just review-ab [base]` builds the base and the branch in **separate target dirs**, starts Postgres (the tests' default, or `--pg 14,16,18` when the major version matters), runs the Docker-backed benches on both and prints one table per Postgres version. A case counts as slower only after its re-run confirms it. Run a `noise` case again alone with `--filter` and more `--rounds`. `docs/src/contribute/benchmarks.md` owns the details;
   - `just review-digest [base]` answers "same documents?" (a digest per index of what `build`, `build_many` and a backfill built, a diff of a differing one) and `just review-plans [base]` "same plans?" (plans per call, root scan and partition pruning under `plan_cache_mode` auto and `force_generic_plan`), both on the `cases` roots, both on `--pg` like `review-ab`. A live-drain comparison of the two binaries is not committed yet: a reviewer does it by hand and reports;
   - for anything `review-ab` does not cover, reviewers copy the warm `main` build (Setup step 5) for the baseline, each tree in its own target dir;
   - when a reviewer finds a gap with a generator or script of its own (a key type, a key length, a Postgres version), the fix adds that case to a committed test or to the comparison command, so the next reviewer only runs it;
   - the tooling is a floor, not a fence. A reviewer that needs a check the tooling can't run does it by hand this round and reports what it needed and what it did. The missing tool is then committed: in the same PR when small, otherwise as the next tooling PR. Never tell a reviewer to use only what exists;
   - push before review when you can, and have reviewers read CI's result for the suites CI runs instead of running them again.
6. Read the diff yourself. Small findings you fix and push. The rest go back to the PR's agent, or to a new agent on the same branch when the first one is gone.
7. Once the reviews' findings are fixed and before the PR is marked ready, start the documentation agent (next section).
8. Merge when the four required checks pass (`clippy + tests`, `fuzz (pgoutput decoder)`, `designer SPA (build + no drift)`, `manual (build + links)`) and the benchmark job did not fail. The ruleset also asks for an approving review; use `--admin` only when the owner has allowed it for the round.
9. Clean up: `git worktree remove --force <worktree>`, delete the local branch (the remote one deletes itself on merge), and refresh the warm `target/` when the main checkout is on `main`.
10. Update the tracking issue's `## Plan` (edit a local copy, then `gh issue edit N --body-file`) when an agent starts and when a PR merges.

A test that fails only in CI is a bug until shown otherwise: find the cause before retrying. The e2e suites are retried by nextest; an intermittent failure elsewhere usually means two tests share state (an index name pattern, an environment variable).

Repo files describe the current state; history goes in commits, PRs and issue comments.

## The documentation agent

Documentation written a sentence at a time by the agent that wrote the code reads like a change log: every fact is there, and no page can be read. So the manual is written once, at the end, by an agent whose only job is the reader.

**When.** After the reviews' findings are fixed, while the PR is still a draft, so the pages describe what was built and not what was planned. A PR that changes nothing a user sees needs none.

**Who.** A fresh agent on the PR's branch, in its own worktree. Never the implementing agent, never a reviewer.

**What it is given.** The implementing agent's list of user-visible changes, the diff (`git diff origin/main...HEAD`), `docs/STYLE.md` (page types, templates, tone) and `CLAUDE.md`'s rule of one fact, one home. It checks each fact against the code, not against the list.

**What it must produce: pages a reader can use, not pages that mention the change.**

- **Start from the reader.** For each page it touches: who opens this page, and what are they trying to do? The page is organised around that, not around what the PR changed.
- **Structure before sentences.** Decide the page's outline first. When new content does not fit the page's shape, reshape the page: move sections, split a page, add a table. Never append a sentence to the nearest paragraph.
- **Each page reads top to bottom on its own.** The first lines say what the page is for. One idea per section, under a heading someone scanning would recognise. A paragraph holds at most about four sentences. Anything enumerable (keys, flags, states, steps, changes) is a list or a table.
- **Show it.** A behaviour gets an example a reader can copy: the config, the command, the output or the `/status` fragment they will see.
- **Present tense, no history.** A page describes how flusso works. "Now", "no longer", "as of 0.19" belong only on the release's upgrade page.
- **Each fact once.** The Reference page that owns a key, flag, metric, endpoint or message gets the fact. How-to and runbook pages link to it and say what to do.
- **The upgrade page** under `docs/src/operate/` gets a section per change (what changed, who is affected, what to do) and one bullet in its opening list, as `docs/STYLE.md` describes.
- **Nothing left wrong.** It searches the whole manual for statements the change made false and fixes them where they stand.

**How it checks itself.** It builds the book and reads every page it touched in the rendered form, from the top, as the reader would: does the outline make sense on its own, can each section be found by its heading, is any paragraph a wall? Then `mdbook build docs`, `.github/scripts/check-manual-links.sh docs/book`, `just schema-gen` with no drift, and the tests that read the manual (the upgrade page's replacement snippets, the included recipes).

**Its report** lists each page with what it restructured and why, so you can open the pages that changed most.

**No review of the pages follows.** You read the rendered result once before marking the PR ready. The reviewers do not go back to it.

## Work in stages

Work too big for one PR (an ADR carried out in stages) lands in slices.

- **Each stage merges to `main` when it is reviewed and green**, behind a switch or unused if it must be. A branch that collects stage after stage grows a diff no review can finish and no benchmark can attribute. If a branch has taken two stages without merging, stop and find the slice that can land.
- **The branch keeps its CI.** Open the PR as a draft from the first push and leave it open, so every push is checked. Never close a PR to quiet its notifications; mute them instead. A branch without CI needs a hand-run of the whole of CI after every fix.
- **The scope freezes when the bar is in reach.** From then on nothing new goes onto the branch: no feature, no improvement found on the way, no fix for an issue that was open before the work started. Each becomes an issue for after the merge. Every addition resets the review and the measurements.
- Agents sharing one stage branch each work in their own worktree, `git pull --rebase` before each push and never rewrite what is pushed.

## Scope and issues

A review finding is fixed **inside the issue and PR it was found in**: it goes back to that PR's agent, or to a new agent on the same branch. Don't over-file.
File a new issue **only** when the fix is big enough to be its own task, or touches a completely different part of flusso. Update an existing related issue instead of duplicating. `.claude/commands/new-issue.md` has the form. Tell the owner after.
A new issue filed during the round is started without asking, unless the owner froze it, it is a designer bug, or it needs a decision that is theirs.
Every issue and PR carries one or more area labels: `area: engine`, `area: source-postgres`, `area: sinks`, `area: config`, `area: query`, `area: designer`, `area: cli`, `area: benchmarks`, `area: docs`, `area: ci-release`.
Respect the owner's freezes in the Plan: a frozen issue is not started, planned or split.
Releases are the owner's (`docs/src/contribute/releasing.md`): never run the **Release a line** or **Cut a release line** workflows (`release-line.yml`, `cut-line.yml`), not even as a dry run, never merge a bump pull request (`release-bump/X.Y`), never push a group tag (`libs-v*`, `cli-v*`, `query-v*`) and never create or move a `release/*` branch. A fix lands on `main` first; its backport to a line is a cherry-pick pull request into `release/X.Y`, which the owner asks for.

## Safety

Never touch Docker volumes, worktrees or branches that belong to other projects or sessions. Before deleting anything, look at it.
Never post on a repository other than `alias2k/flusso` (an upstream issue, comment or PR). Report what you would post and let the owner decide.
When the owner asks to slow down, run one agent at a time and start nothing new until in-flight work lands.

## Reporting to the owner

After each merge or decision point: what merged, which issues closed, what is running, what needs the owner.

- Use tables for anything with more than two items: PRs, issues, what is open.
- Questions go in one numbered list, each with your recommendation, so the owner can answer by number.
- **A decision that is the owner's is asked, not inferred.** A default, a trade between two measures, how strictly to read their bar, anything a flusso user sees: ask with your recommendation, and keep the work that doesn't depend on the answer moving. Never read a strict meaning into a short instruction and build on it. If you did decide something of theirs, it is listed in the report with a concrete example of what it changes, never only in a PR body.
- When you were wrong about something you told the owner (a diagnosis, a limit), say so in the next report.
