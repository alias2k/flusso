# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.19.3](https://github.com/alias2k/flusso/compare/flusso-stream-v0.19.2...flusso-stream-v0.19.3) - 2026-12-09

### Other

- released with the libs group; no change of its own

## [0.19.2](https://github.com/alias2k/flusso/compare/flusso-stream-v0.19.1...flusso-stream-v0.19.2) - 2026-12-03

### Other

- released with the libs group; no change of its own

## [0.19.1](https://github.com/alias2k/flusso/compare/flusso-stream-v0.19.0...flusso-stream-v0.19.1) - 2026-12-02

### Other

- released with the libs group; no change of its own

## [0.19.0](https://github.com/alias2k/flusso/compare/flusso-stream-v0.18.0...flusso-stream-v0.19.0) - 2026-11-30

### Added

- *(engine)* attach a detached lane by quiescing its index's builder, and publish nothing to a detached lane
- *(engine)* a builder serves a parked lane's fresh build on a substitute lane

### Fixed

- *(engine)* a backfill whose target was created anew no longer seeds it

### Other

- the release trains share a minor
- *(engine)* a lane item carries its build's own ids, not a key per envelope
- *(engine)* a document's key rides in its envelope, not in a vector of its own
- *(stream)* a returned delivery comes back in lane order, before anything new
- *(engine)* drop the change counts nothing reads
- *(engine)* [**breaking**] key lane items per index, not by their position
- the target identity rule in CLAUDE.md, the ticket's process assumption

## [0.18.0](https://github.com/alias2k/flusso/compare/flusso-stream-v0.17.0...flusso-stream-v0.18.0) - 2026-11-19

### Added

- *(engine)* write several lane items at once per sink (#386 stage 2)

### Other

- Batch.walked and Request::Backfill.after (touches all constructors)
- a published batch carries its charge until its last copy is dropped
- one lane per (index, sink): stream, Progress, sink engine, publish, requests, fence
- READMEs and a doc link no longer name the stream's watermark
- the engines confirm and fence from one Progress; the stream keeps no watermark
- Position carries its seq and the source's stamps (touches all constructors)

## [0.17.0](https://github.com/alias2k/flusso/compare/flusso-stream-v0.16.0...flusso-stream-v0.17.0) - 2026-11-12

### Other

- say the root manual is the newest release and /main/ tracks main

## [0.16.0](https://github.com/alias2k/flusso/compare/flusso-stream-v0.15.1...flusso-stream-v0.16.0) - 2026-10-09

### Added

- *(engine)* [**breaking**] build-once ingest engine and one sink engine per sink over a bidirectional stream
- *(query-derive)* [**breaking**] deprecate path= instead of deleting it
- improve upon claude skills
- add the publication management
- change the "run" command to follow the "cargo" pattern of updating the "lock" file
- DEPLOY.md for docker recipie
- license, security, coc, contributing and github templates
- rename flusso-search to flusso-query
- move files to correctly reflect dependencies
- create alias pointing to the latest index
- add belong_to
- start client, add geo
- rename config.toml to flusso.toml and flusso.bin to flusso.lock
- add compile functionality
- better opensearch defaults
- improve env vars handling and readme about sinks and sources
- backfill and renaming
- rebranding to storno
- update deps
- documentation

### Fixed

- *(engine)* [**breaking**] review fixes — positions monotonic across streams, per-sink envelope stamping, supervisor loop

### Other

- *(engine)* share published envelopes via Arc, sink stamps own nam
- describe the kernel / ports / adapters layout and adapter-owned config
- *(arch)* [**breaking**] lay out kernel / ports / adapters / engine / daemon and sdk/
- root README as a pitch, flusso-query README as a landing; track the Start here pages
- the lock is deterministic TOML; formats frozen for the major
- source TLS — configuration guide section, README, crate README, plugin skills
- document the visual schema designer
- lead README with the tagline, move AI disclosure below it
- consistency pass — fix factual errors and terminology drift
- rewrite all docs to the prose style guide
- clarify pre-commit hook formats the whole workspace
- add dev workflow tooling
- split into an mdBook manual + per-crate READMEs
- Merge pull request #9 from alias2k/feature/run-command-rewamp
- preparation for going public
- documentation
- add requirements section
- add SCHEMA.md
- readme
- readme and cleanup
- README

## [0.14.0](https://github.com/alias2k/flusso/compare/flusso-queue-core-v0.13.0...flusso-queue-core-v0.14.0) - 2026-08-14

### Added

- *(query-derive)* [**breaking**] deprecate path= instead of deleting it

## [0.11.0](https://github.com/alias2k/flusso/compare/flusso-queue-core-v0.10.1...flusso-queue-core-v0.11.0) - 2026-07-23

### Other

- document the visual schema designer

## [0.10.1](https://github.com/alias2k/flusso/compare/flusso-queue-core-v0.10.0...flusso-queue-core-v0.10.1) - 2026-06-26

### Other

- lead README with the tagline, move AI disclosure below it
- consistency pass — fix factual errors and terminology drift
- rewrite all docs to the prose style guide
- clarify pre-commit hook formats the whole workspace
- add dev workflow tooling
- split into an mdBook manual + per-crate READMEs

## [0.3.1](https://github.com/alias2k/flusso/compare/flusso-queue-core-v0.3.0...flusso-queue-core-v0.3.1) - 2026-06-19

### Added

- improve upon claude skills

## [0.2.0](https://github.com/alias2k/flusso/compare/flusso-queue-core-v0.1.1...flusso-queue-core-v0.2.0) - 2026-06-18

### Added

- add the publication management

## [0.1.1](https://github.com/alias2k/flusso/compare/flusso-queue-core-v0.1.0...flusso-queue-core-v0.1.1) - 2026-06-17

### Added

- change the "run" command to follow the "cargo" pattern of updating the "lock" file

### Other

- Merge pull request #9 from alias2k/feature/run-command-rewamp
