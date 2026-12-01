# Lib adoptions

The workspace releases as three groups (libs / cli+design / query — see
`release-groups.toml` and docs/src/contribute/releasing.md), so a libs release
does **not** ship new binaries by itself. To get a libs fix into the docker
image and dist installers, release the cli group too: on the release line,
append one line here in a `fix(cli): adopt <crate> <version> (<reason>)`
commit. The bump pull request counts the touched file as a cli change and
moves the cli group a patch; its `cli-v*` tag publishes it, and the
`flusso-cli-v*` tag that follows drives docker + dist. The binaries embed the
line's libs (path deps), so the appended line is both the trigger and the
audit trail of which lib fixes were deliberately shipped.

## Log

<!-- newest first: `- YYYY-MM-DD: <crate> <version> (<reason>)` -->
- 2026-12-01: flusso-source-postgres 0.19.1 (a non-transactional logical message moves the horizon, so a fence on a marker position passes at once on a quiet database — https://alias2k.github.io/flusso/reference/source-postgres.html#the-source-position)
- 2026-11-10: flusso-kernel, flusso-config, flusso-sink-opensearch 0.17.0 (`subfields: false` and `indexed: false` schema opt-outs — https://alias2k.github.io/flusso/author/keep-content-unindexed.html)
- 2026-11-10: flusso-kernel, flusso-sink-opensearch 0.17.0 (map keys mapped like plain fields; every index with a `map` field rebuilds once — https://alias2k.github.io/flusso/operate/upgrade-to-0-17.html)
