# Upgrade to 0.20

0.20 makes `/status` say of each index what its sink found of it. Each change below links to its section.

**Check before upgrading**

- **Index states in `/status` say what each sink found** (breaking for tooling that reads them): four new states, `unseeded`, `live_only`, `detached` and `disabled`; `pending` only while the sink hasn't said; and a sink's phase follows them in two more cases: [Index states say what each sink found](#index-states-say-what-each-sink-found).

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

## Related

- [HTTP endpoints](../reference/http.md#get-status)
- [Upgrade to 0.19](upgrade-to-0-19.md)
