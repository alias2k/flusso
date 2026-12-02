# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.19.2](https://github.com/alias2k/flusso/compare/flusso-query-v0.19.1...flusso-query-v0.19.2) - 2026-12-02

### Fixed

- *(query)* read the fence position from a marker written after the commit ([#544](https://github.com/alias2k/flusso/pull/544))

### Other

- trim the fence marker's comments to what was checked ([#544](https://github.com/alias2k/flusso/pull/544))

## [0.19.1](https://github.com/alias2k/flusso/compare/flusso-query-v0.19.0...flusso-query-v0.19.1) - 2026-12-01

### Fixed

- *(query)* every handle is Clone whatever its kind and subfield markers ([#528](https://github.com/alias2k/flusso/pull/528))
- *(query)* a search is Clone and Debug whatever its document type ([#528](https://github.com/alias2k/flusso/pull/528))
- *(query)* SortBuilder::by takes a bare direction of the caller's own type ([#527](https://github.com/alias2k/flusso/pull/527))
- *(query)* a SortBuilder tiebreak no longer cancels or_default ([#520](https://github.com/alias2k/flusso/pull/520))

### Other

- *(query)* examples check what their pages say, and carry their imports ([#528](https://github.com/alias2k/flusso/pull/528))
- *(query)* date types come from the chrono feature; INDEX is the logical name ([#528](https://github.com/alias2k/flusso/pull/528))

## [0.19.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.18.0...flusso-query-v0.19.0) - 2026-11-30

### Fixed

- *(query-derive)* the array advice names aggregates and constants, which hold one value
- *(query-derive)* an array type at a single-valued field leads with `array: true`

### Other

- the release trains share a minor

## [0.18.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.17.0...flusso-query-v0.18.0) - 2026-11-19

### Added

- *(query)* [**breaking**] read-time fields: a root's context, rule fields and computed fields
- *(query)* [**breaking**] a fenced read rides out a restart of flusso
- *(query-derive)* read an array column as a Vec or an array newtype ([#276](https://github.com/alias2k/flusso/pull/276))
- *(query)* Client::ca_file and ca_pem add a private CA to the pinned roots

### Fixed

- *(query)* a rule reads a value the index coerced as the index stored it
- *(query)* no value, the value order and partial dates decide alike on both sides
- *(query)* jitter never drops a retry that fits; a spinning pacing test fails
- *(query)* pace, bound and classify fence retries (#377 review)
- *(source-postgres)* a float reads as Postgres casts to float4; exact reads pinned in flusso-query
- *(source-postgres)* read and write every number exactly
- *(query-derive)* an Arc<str>/Rc<str> field without `rc` names the feature ([#306](https://github.com/alias2k/flusso/pull/306))
- *(query-derive)* string alternatives, Decimal by its kinds, a true message ([#306](https://github.com/alias2k/flusso/pull/306))
- *(query-derive)* a fragment accepts what a root accepts ([#306](https://github.com/alias2k/flusso/pull/306))
- *(query-derive)* read null map values, refuse exhaustive enums without variants, name the tagged-newtype refusals
- *(query-derive)* check typed maps against what they read; pin the boundary
- *(query)* GeoPoint reads a compact format's fields as written ([#307](https://github.com/alias2k/flusso/pull/307))
- *(query)* GeoPoint reads every form a geo field is written in
- *(query-derive)* [**breaking**] refuse a flattened non-object and a map type that reads no object
- *(query-derive)* [**breaking**] a newtype reads an array only as one of the two array kinds
- *(query-derive)* say why an array newtype does not fit a single value
- *(query-derive)* an array newtype of values holds leaf values only
- *(query-derive)* a value type is no sub-document at a nested or object field
- *(query-derive)* refuse an array of arrays at any depth of newtypes
- *(query-derive)* an array newtype needs a sub-document element
- *(query-derive)* [**breaking**] arrays of maps, newtypes over a Vec, hand-written values in fragments
- *(query-derive)* [**breaking**] root and fragment agree on maps; reject a rename serde does not see
- *(query-derive)* match a fragment's opaque to a root's, and close the review gaps
- *(query-derive)* [**breaking**] reject the remaining unread attributes

### Other

- flusso-query: UnavailableCause::Backfilling
- docs: a slow index holds up only itself; a stop-refused document or a missing index still stops the sink (review 3)
- a configured lane holds the backstop, not the backstop times the sinks (review 11); search.rs doc order (review 9)
- docs: /wait?index, /status lanes, flusso.lane.outstanding, the client's per-index fence, upgrade page, CLAUDE.md, CONTEXT.md, stage notes as built
- query: a fenced read waits on the indexes it reads; the cache is per level and index
- Merge remote-tracking branch 'origin/main' into feat/read-time-fields
- *(query)* read-time fields
- *(query)* keep the test stub's TLS key out of the package
- *(query-derive)* no assert on a field type named Arc<str> or Rc<str> ([#306](https://github.com/alias2k/flusso/pull/306))
- Merge pull request #300 from alias2k/fix/derive-map-boundary-294
- *(query)* a GeoPoint written by a compact format reads back as written ([#307](https://github.com/alias2k/flusso/pull/307))
- *(query)* GeoPoint reads every form a geo field is written in

### Changed

- *(query)* a fenced read waits on the indexes it reads (`/wait?index=…`), once per level and index; `Client::wait_on` waits on named indexes; `MsearchBundle::indexes` (default none: every index)

## [0.17.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.16.0...flusso-query-v0.17.0) - 2026-11-12

### Added

- *(query)* [**breaking**] move every HTTP client to reqwest 0.13
- *(query)* the exact family on a keyword map with subfields, over each key's .keyword
- *(query)* fenced reads through Client::after, and helpers to read the source position
- *(query)* [**breaking**] a map handle mirrors its values kind across all keys
- *(query)* [**breaking**] map keys have the plain-field surface; contains and a configurable cross-key search
- *(query)* Walk — stream a whole cursor walk as pages, hits, or ids
- *(query)* live cursor walks by default, point_in_time() to pin one
- *(query)* page cursors over a point-in-time and search_after

### Fixed

- review findings for the fence
- *(query)* cross-key terms keep operator words, wildcard escapes and an empty only_preferred literal
- *(query)* cross-key fuzzy, regexp and wildcard keep the plain handle's edges
- *(query)* a cross-key phrase prefix skips the keys' keyword subfields
- *(query)* [**breaking**] a decimal map's keys take the decimal kind
- *(query)* an empty or blank contains value matches nothing
- *(query)* review fixes for Walk
- *(query)* review fixes for live/pinned cursors
- *(query)* review fixes for page cursors

### Other

- say the root manual is the newest release and /main/ tracks main
- Merge pull request #193 from alias2k/feat/keyword-map-exact
- crate READMEs for fences (source, sinks, engine, daemon, flusso-query)
- maps mirror their values kind across every key
- *(query)* document DateMap::at
- *(query)* share the cross-key field list, the keyword_lowercase suffix and the first-present sort script
- map keys are mapped, queried and sorted like a plain field of their values kind
- *(query)* Streaming a walk gets its own manual page
- *(query)* streaming a walk — manual, README, skill, CLAUDE.md
- *(query)* cursor searches fetch from an explicit cursor
- *(query)* live cursors by default, pinned walks opt-in — ADR 0008, manual, skill, glossary
- *(plugin)* flusso-query skill owns paging — offset vs page cursor
- *(query)* paging chapter — offset vs cursor, the token, expiry, nested and union notes

## [0.16.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.15.1...flusso-query-v0.16.0) - 2026-10-09

### Other

- *(arch)* [**breaking**] lay out kernel / ports / adapters / engine / daemon and sdk/
- root README as a pitch, flusso-query README as a landing; track the Start here pages
- the lock is deterministic TOML; formats frozen for the major
- source TLS — configuration guide section, README, crate README, plugin skills

## [0.15.1](https://github.com/alias2k/flusso/compare/flusso-query-v0.15.0...flusso-query-v0.15.1) - 2026-08-17

### Fixed

- *(query-derive)* finish the map-in-fragment story the derive fix started

### Other

- Merge branch 'main' into fix/query-derive-map-in-fragments
- *(query)* the manual documents map document types

## [0.15.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.14.0...flusso-query-v0.15.0) - 2026-08-17

### Fixed

- *(query-derive)* FlussoMap accepts any struct, and carries its value kind
- *(query-derive)* [**breaking**] generated scopes live in a module, not the caller's namespace

### Other

- *(query-derive)* [**breaking**] name the generated module flusso_<root>_query
- *(query-derive)* pin the namespace collision, and cover the dev example

## [0.14.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.13.0...flusso-query-v0.14.0) - 2026-08-14

### Added

- *(query-derive)* [**breaking**] remove the old form outright — no deprecation tail
- *(query-derive)* [**breaking**] deprecate path= instead of deleting it
- *(query-derive)* [**breaking**] rename the derive to FlussoRoot; accept transparent newtypes
- *(query-derive)* the root bakes the mapping and drives fragment checks
- *(query-derive)* FlussoFragment — a location-free, reusable document shape
- *(query-derive)* FlussoValue carries its kinds and variants as constants
- *(query)* const-check vocabulary for validating embedded fragments

### Other

- *(query)* show the scope rename where namespaces are explained
- *(query)* document the scope-rename attribute
- *(query)* the root/fragment model is the documented way
- *(query)* [**breaking**] rename FlussoIndex to FlussoRoot, FlussoDocument trait to FlussoScope

## [0.13.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.12.0...flusso-query-v0.13.0) - 2026-07-24

### Added

- *(query)* order-aware Enum handle sorting on the .sort subfield
- *(core)* carry declared enum order on Column + Mapping.enum_order

### Other

- document declared enum ordering

## [0.11.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.10.1...flusso-query-v0.11.0) - 2026-07-23

### Other

- document the visual schema designer

## [0.10.1](https://github.com/alias2k/flusso/compare/flusso-query-v0.10.0...flusso-query-v0.10.1) - 2026-06-26

### Fixed

- *(query)* dispatch combined-search hits by generation-suffixed _index

### Other

- *(query)* allow unused dev-deps in the lib test target
- *(query)* correct combined-search dispatch — hits carry the generation index
- *(query)* add live combined-search e2e against a real OpenSearch sink
- *(query)* cover generation-suffixed _index dispatch in combined search
- lead README with the tagline, move AI disclosure below it
- readability pass — front-load lookups, de-densify
- consistency pass — fix factual errors and terminology drift
- rewrite all docs to the prose style guide
- clarify pre-commit hook formats the whole workspace
- add dev workflow tooling
- split into an mdBook manual + per-crate READMEs

## [0.10.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.9.2...flusso-query-v0.10.0) - 2026-06-25

### Added

- *(query)* log get_one found/not-found outcome
- *(query)* log per-slot msearch outcomes and failures
- *(query)* surface shard failures and timeouts as partial results
- *(query)* log the OpenSearch query body in request traces

### Fixed

- *(query)* export ShardStats from the crate root

### Other

- chore(fmt)

## [0.9.2](https://github.com/alias2k/flusso/compare/flusso-query-v0.9.1...flusso-query-v0.9.2) - 2026-06-24

### Added

- *(query)* typed map-key sort with language fallback

### Fixed

- *(query)* drop field-only sort modifiers on a map-key script sort

### Other

- *(query)* chainable map-key sort through the normal .by()
- record map-key fallback sort (issue #58)

## [0.9.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.8.0...flusso-query-v0.9.0) - 2026-06-23

### Added

- *(query)* SortBuilder + nesting-aware Sortable sort surface
- *(query)* path metadata + FlussoDocument/FlussoIndex trait split

### Other

- *(query)* rustfmt + fix intra-doc links after trait split
- *(query)* cover nesting-aware sort + SortBuilder (refs #49)

## [0.8.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.7.0...flusso-query-v0.8.0) - 2026-06-23

### Fixed

- *(query)* per-type numeric kinds + kind-based values for every kind ([#45](https://github.com/alias2k/flusso/pull/45))

## [0.6.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.5.0...flusso-query-v0.6.0) - 2026-06-22

### Added

- *(query)* [**breaking**] compile-time gating of subfield accessors
- *(query)* add a prelude module
- *(query)* [**breaking**] typed MinimumShouldMatch over stringly-typed option
- *(query)* [**breaking**] typed geo distance (Distance + DistanceUnit)
- *(query)* [**breaking**] enum params for geo + sort options
- *(query)* sort sugar for Text, Bool, and geo distance
- *(query)* [**breaking**] unify geo predicates under the within family
- *(query)* [**breaking**] closed enum params over stringly-typed options
- *(query)* [**breaking**] typed Date inputs via FlussoValue<kind::Date>
- *(query)* [**breaking**] rename in_ to any_of and extend to Date/Text

### Other

- *(query)* drop the prelude module
- *(query)* rustfmt the enum-param edits

## [0.5.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.4.0...flusso-query-v0.5.0) - 2026-06-22

### Added

- *(query)* complete the map matrix with NumberMap and DateMap
- *(query)* typed map handles and the FlussoMap marker trait

## [0.4.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.3.2...flusso-query-v0.4.0) - 2026-06-19

### Added

- runtime index prefix to namespace all indices ([#24](https://github.com/alias2k/flusso/pull/24))

### Added

- `Client::index_prefix`: apply a runtime index prefix to every request, so one
  consumer binary can read any prefixed deployment.

## [0.3.2](https://github.com/alias2k/flusso/compare/flusso-query-v0.3.1...flusso-query-v0.3.2) - 2026-06-19

### Added

- *(query)* typed subfield accessors on string handles (§1c)
- *(query)* uuid cargo feature — Uuid is a keyword value (§1a)
- *(query)* search-level controls + highlight builder (§6)
- *(query)* standalone query types (§4)
- *(query)* bool minimum_should_match + compound queries (§2)
- *(query)* builder-returning leaf queries with options (§0/§3/§5)

### Other

- document the completed query surface (§1b) + CHANGELOGs

### Added

- Complete the typed query surface (issue #19): leaf operators now return
  per-query builders carrying that query's options plus the universal `boost` /
  `name`, composing via `AsQuery`. Adds `case_insensitive` / `fuzziness` /
  `slop` / `operator` / … on the existing query types; `minimum_should_match`
  and the compound/scoring queries `constant_score` / `dis_max` /
  `function_score` / `boosting`; the standalone queries `ids` / `query_string` /
  `simple_query_string` / `combined_fields` / `match_bool_prefix` / `script` /
  `script_score` / `distance_feature` / `rank_feature` / `more_like_this`; sort
  features (`Sort::score()` / `missing` / `mode` / nested / script); and the
  search-level controls `min_score` / `track_total_hits` / `track_scores` /
  `search_after` / `collapse` / `post_filter` / `highlight`.
- `uuid` cargo feature: `uuid::Uuid` is a valid `keyword` value, so id /
  foreign-key fields need no `#[flusso(skip)]`.
- Typed subfield accessors on string handles (`Text::keyword()` /
  `keyword_lowercase()`, `Keyword::text()` / `keyword_lowercase()`), so exact /
  wildcard / case-insensitive-sort / full-text targeting needs no string path.

## [0.3.1](https://github.com/alias2k/flusso/compare/flusso-query-v0.3.0...flusso-query-v0.3.1) - 2026-06-19

### Added

- improve upon claude skills

## [0.2.0](https://github.com/alias2k/flusso/compare/flusso-query-v0.1.1...flusso-query-v0.2.0) - 2026-06-18

### Added

- add the publication management

### Other

- code hygene, removed useless comments

## [0.1.1](https://github.com/alias2k/flusso/compare/flusso-query-v0.1.0...flusso-query-v0.1.1) - 2026-06-17

### Added

- change the "run" command to follow the "cargo" pattern of updating the "lock" file

### Other

- Merge pull request #9 from alias2k/feature/run-command-rewamp
- release v0.1.0

## [0.1.0](https://github.com/alias2k/flusso/releases/tag/flusso-query-v0.1.0) - 2026-06-17

### Added

- correct workflows for deployment, code quality corrections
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

### Other

- preparation for going public
- documentation
- add requirements section
- add SCHEMA.md
- readme
- readme and cleanup
- README
