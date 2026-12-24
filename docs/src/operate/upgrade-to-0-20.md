# Upgrade to 0.20

0.20 makes `/status` say what each sink found of each index, gives the visual designer a program of its own, and updates every dependency. Each change below links to its section.

**Check before upgrading**

- **Index states in `/status` say what each sink found** (breaking for tooling that reads them): four new states, `unseeded`, `live_only`, `detached` and `disabled`; `pending` only while the sink hasn't said; and a sink's phase follows them in two more cases: [Index states say what each sink found](#index-states-say-what-each-sink-found).
- **`flusso design` is now `flusso-design`** (breaking), a program you install on its own: [The designer is its own program](#the-designer-is-its-own-program).
- **Script time zones follow IANA 2026f**: Cuba's offset changes from 2026-11-01 on, and some Brazilian zones' in 1965 and 1966; values already indexed stay as they are: [Time zones follow IANA 2026f](#time-zones-follow-iana-2026f).
- **The image is on Debian 13**, which matters to an image built on top of one: [The image is on Debian 13](#the-image-is-on-debian-13).

**Running flusso**

- **A `json` value holding the key `$serde_json::private::RawValue` is indexed as written**; some used to crash flusso or stall their index: [A JSON key that crashed flusso](#a-json-key-that-crashed-flusso).
- **JSON flusso can't read no longer stalls an index set to `skip`**; its document is left out instead: [JSON flusso can't read is decided by on_error](#json-flusso-cant-read-is-decided-by-on_error).
- **Three kinds of row that stalled their index no longer do**, an integer overflow in an aggregate among them: [Values that stalled an index](#values-that-stalled-an-index).
- **The `flusso` binary is built for speed and allocates with mimalloc**, so it is larger and its memory use isn't 0.19's: [A binary built for speed](#a-binary-built-for-speed).

**Code that embeds the crates**

- **`flusso-query`'s `diesel-async` feature needs diesel-async 0.10** and diesel 2.4 (breaking), `flusso-script`'s `Zone::Named` holds jiff 1's `TimeZone` (breaking), and the crates need newer `serde_json`, `rustls` and `webpki-root-certs`: [Dependencies of the crates](#dependencies-of-the-crates).
- **A response `flusso-query` can't parse is `Error::Decode`**, no longer `Error::Http` (breaking for code that matches or retries on it): [Unreadable responses are Error::Decode](#unreadable-responses-are-errordecode).

## Index states say what each sink found

The same change is in 0.19 from 0.19.4 on; this section applies when you come from 0.19.3 or earlier.

**What was wrong.** A sink that started with some indexes seeded and others to backfill showed the seeded ones as `pending`, and its phase as `backfilling`, for the life of the process (issue #574). A sink that asked for no backfill showed every index as `seeded`, whatever it held.

**What changed.** `indexes` and `sinks.<name>.indexes` in [`/status`](../reference/http.md#index-states), and [`GET /indexes`](../reference/http.md#get-indexes), show what each sink reported of each index when it staged it, and nothing else:

- **`seeded` at the start.** An index the sink already holds complete reads `seeded` as soon as the sink has staged, beside others that read `backfilling`.
- **`unseeded`**: no complete snapshot and no backfill asked, as under `--skip-backfill`. Earlier releases read `seeded`.
- **`live_only`**: every index of a `backfill = false` sink, the stdout sink included. Earlier releases read `seeded`. An index only such sinks take reads `live_only` in the top-level `indexes` too.
- **`detached`**: an index whose lane is detached.
- **`disabled`**: an index with `enabled = false`, in the top-level `indexes` only. It has no entry under a sink or in `GET /indexes`, where earlier releases listed it as `pending` forever.
- **`pending` means "not reported".** An index reads `pending` while its sink starts, and while its lane is `restaging`: its target went missing, a restart set it aside, a reindex is retried before it could stage, or a rebuild over a gap waits for the slot. What it read before no longer shows: a `backfilling` or `seeded` index whose lane goes `restaging` reads `pending` until that staging ends.
- **A rebuild put back reads `detached`**, not the state it had before the rebuild.

**A sink's phase, and so `/readyz`, differs in two cases:**

- **A `backfilling` sink whose only backfilling index goes `restaging` reads `live`**, and `/readyz` stays `200`, until the backfill is asked again. That backfill was cut with its target, so none is in flight. Earlier releases kept the sink `backfilling` throughout.
- **A `failed` sink stays `failed`**, and `/readyz` `503`, until its staging ends. Earlier releases flipped it to `backfilling`, and `/readyz` to `200`, the moment that staging asked a backfill.

**Who is affected.** Tooling that matches index states, or that waits on a sink's phase or on `/readyz` around a restart of a sink.

**What to do.**

- Expect `unseeded`, `live_only`, `detached` and `disabled` beside `pending`, `backfilling`, `rebuilding` and `seeded`.
- Don't wait for `seeded` on a `backfill = false` sink: wait for `live_only`.
- Don't look for a disabled index under a sink.
- Read a `pending` index together with its lane's `health` and `reason` ([lane health](../reference/http.md#lane-health)).

## The designer is its own program

**What changed.** The visual designer left the `flusso` binary. It's a program and a Docker image of its own, with the same flags and variables.

| Before | 0.20 |
| --- | --- |
| `cargo install flusso-cli` | `cargo install flusso-design` for the designer, or [its installer or image](../author/design-visually.md#open-the-designer) |
| `flusso design --config flusso.toml` | `flusso-design --config flusso.toml` |
| `cargo install flusso-cli --no-default-features` | `cargo install flusso-cli`: there's no designer left to leave out |
| `--features design` | gone: cargo refuses it |

**Who is affected.** Whoever opens the designer, and every script, task runner or CI job that names `flusso design` or the `design` feature. `flusso design` fails with `unrecognized subcommand 'design'`. A deployment that only runs flusso isn't affected.

**What to do.** Install `flusso-design` and rename the command. Then, if you:

- **run it on `0.0.0.0` or another address that isn't loopback**: set `FLUSSO_DESIGN_PASSWORD`, or it doesn't start ([Login](../reference/flusso-design.md#login));
- **reach it on loopback under another host name**, through a proxy say: set the password too. Without one it answers only to `localhost`;
- **have a proxy in front**: make it pass the browser's `Host` on ([Over a network](../reference/flusso-design.md#over-a-network));
- **start it in a folder that doesn't exist yet**: create the folder first. Only a missing `flusso.toml` still opens an empty project;
- **collect its traces**: it no longer exports any;
- **use the `flusso-design` crate**: `DesignOptions` has a new field, `login`.

## Time zones follow IANA 2026f

**What changed.** The [zone database](../author/scripts/dates.md#the-rules) built into flusso moves from IANA release 2026e to 2026f. `in_zone` and `at_zone` in a [script field](../reference/scripts.md) give other results in 23 zones:

| Zones | When | Before | 0.20 |
| --- | --- | --- | --- |
| Cuba (`America/Havana`, `Cuba`) | from 2026-11-01 to 2027-03-14 | `-05` | `-04` |
| Brazil's | the night of 1965-03-31 | daylight time ends at 00:00 | it ends at 24:00 |
| Brazil's | the night of 1966-03-01 | daylight time ends at 00:00 | it ends at 01:00 |

**Who is affected.** Indexes with a script that converts to or from one of these zones, on values in those periods.

**What to do.** Nothing for new values. One already indexed keeps the old result until its row changes; to correct them all, [reindex](reindex.md).

## The image is on Debian 13

**What changed.** `alias2k/flusso` is built on Debian 13 (trixie) instead of 12 (bookworm).

**Who is affected.** An image built `FROM alias2k/flusso` that installs packages or copies in a program. One that only adds a lock or a config isn't.

**What to do.** Rebuild it, with package names and package sources that exist in Debian 13.

## A JSON key that crashed flusso

**What was wrong.** flusso read an object whose first key is `$serde_json::private::RawValue` as something its JSON library had written, in any column whose value it reads as JSON:

| Under that key | Earlier releases | 0.20 |
| --- | --- | --- |
| text holding JSON, `"[1,2]"` | indexed as `[1,2]` | indexed as written |
| other text, a number, or a second key beside it | the document couldn't be built, so its index stalled | indexed as written |
| text holding JSON with that key again, about 400 times over | flusso crashed | indexed as written |

**What to do.** Nothing: a stalled index goes on after the upgrade. A document indexed wrong is corrected when its row changes, or by a [reindex](reindex.md).

## JSON flusso can't read is decided by on_error

**What was wrong.** A row holding [JSON flusso can't read](../reference/index-and-on-error.md#documents-that-fail-to-build), such as a value nested more than 127 levels deep, stalled its index whatever `on_error` said.

**What changed.** It fails its own document, and the index's `on_error` decides:

- **`stop`** still stalls the index. The error now names the document and the field.
- **`skip`** leaves the document out and goes on.

**What to do.** Nothing. An index on `skip` that was stalled goes on after the upgrade, without that document. To hear of such documents, alert on `flusso_script_failures_total` ([Handle rejected documents](rejected-documents.md#options-and-variations)).

## Values that stalled an index

**What was wrong.** Some values made Postgres refuse the query that builds documents, so their index stalled whatever `on_error` said (issue #606).

**What changed.** Three of them no longer do:

| The row holds | 0.20 |
| --- | --- |
| integers that overflow in an [aggregate expression](../reference/aggregates.md#arithmetic-input), `quantity * unit_price` past 2³¹ | the true value is indexed |
| in a document or an object level of more than 50 fields: a `json` value with `\u0000`, half of a surrogate pair or a huge number | built as on a smaller level: `\u0000` is indexed, and the other two are [JSON flusso can't read](../reference/index-and-on-error.md#documents-that-fail-to-build), for `on_error` to decide |
| in an `array: true` field with `transforms`, over a `json` column: a string with `\u0000` or half of a surrogate pair | the document fails, naming the field, and `on_error` decides |

The [values that still stall](../reference/index-and-on-error.md#values-postgres-refuses) now say so: the error names the index and the usual causes.

**What to do.** Nothing: a stalled index goes on after the upgrade, and no index is rebuilt. Three things can look different:

- **A sum too big for its `value_type`** can now reach OpenSearch, which refuses the document: an item-level rejection `on_error` decides. Declare a wider type.
- **An aggregate expression over integers** costs Postgres somewhat more. Where nothing overflowed, its value is the same, and a `1.0 * …` written against overflow can go, unless the expression divides: without it, integer division truncates.
- **A number with an exponent** (`1e2`), on a level of more than 50 fields, can be spelled differently in `_source` the next time its document is built. Such levels used to rewrite it without one (`100`).

## A binary built for speed

**What changed.** The released binaries and images were compiled for size. They're now compiled for speed (`opt-level = 3`), and the `flusso` binary allocates with [mimalloc](https://github.com/microsoft/mimalloc) instead of the system allocator. No flag, key or output changes.

| | Earlier releases | 0.20 |
| --- | --- | --- |
| `flusso` on Linux x86-64 | about 18 MB | about 25 MB |
| Allocator of `flusso` | the system's | mimalloc |
| Allocator of `flusso-design` | the system's | the system's |

**Who is affected.**

- A deployment with a memory limit sized closely from an earlier release: another allocator keeps freed memory differently, so resident memory at the same `max_built_mib` can differ.
- Whoever builds `flusso-cli` from source for a target with no C compiler. The supported targets already needed one.

**What to do.**

- Watch resident memory after the upgrade before tightening a limit; [the memory budget](../reference/config-toml.md#concurrency) itself counts as before.
- To build with the system allocator: `cargo install flusso-cli --no-default-features`. `mimalloc` is the crate's one feature, on by default.

## Unreadable responses are Error::Decode

**What changed.** `flusso-query` returns `Error::Decode`, naming the request's path, where it returned `Error::Http` for:

- **A response that isn't the JSON expected:** an HTML page from a proxy, an empty body, JSON that stops halfway.
- **A document that doesn't fit the struct**, fetched with `get`. A search already returned `Error::Decode` for one.

`Error::Http` stays for a request that fails in transport, a connection dropped in the middle of a body included.

**Who is affected.** Code that matches or retries on `Error::Http` to handle one of these.

**What to do.** Match `Error::Decode` for them. The `serde_json::Error` inside is of category `Data` whatever the cause, so its `is_eof()` and `is_syntax()` don't tell them apart.

The same release reads a key that starts with `$serde_json::private::` [with a mark in front](../query/document-structs.md#flusso-types-to-rust-types).

## Dependencies of the crates

Versions a crate built against flusso's has to accept:

| Package | Earlier releases | 0.20 | Where it shows |
| --- | --- | --- | --- |
| `diesel-async` (breaking) | 0.9 | 0.10 | `flusso-query`'s `diesel-async` feature: [`position::diesel_async::current`](../query/read-your-writes.md#reading-the-position) takes its connection |
| `diesel` with `diesel-async` | 2.3 | 2.4 | the version diesel-async 0.10 takes |
| `jiff` (breaking) | 0.2 | 1.1 | `flusso-script`'s public `Zone::Named` |
| `serde_json` | 1 | 1.0.157 | every crate that reads JSON; it fixes RUSTSEC-2026-0650 |
| `rustls` | 0.23 | 0.23.46 | TLS connections; it fixes RUSTSEC-2026-0285 and RUSTSEC-2026-0349 |
| `webpki-root-certs` | 1 | 1.0.10 | the bundled root certificates, without those RUSTSEC-2026-0383 distrusts |

**What to do.** Move your own `diesel`, `diesel-async` and `jiff` to these versions with flusso's crates. For the other three, `cargo update -p <package>` is enough when a lock holds an older one.

## Related

- [flusso-design](../reference/flusso-design.md)
- [HTTP endpoints](../reference/http.md#get-status)
- [Upgrade to 0.19](upgrade-to-0-19.md)
