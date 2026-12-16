---
name: flusso-postgres
description: flusso's Postgres source — logical replication, the slot, the publication, `wal_level`, `REPLICA IDENTITY`, privileges, TLS. Use to debug why a change isn't captured, or to check what flusso requires of the database.
---

# flusso's Postgres source (how the read-from side works)

flusso is a **logical-replication consumer**. It snapshots tables to seed an index, then follows the Postgres write-ahead log (WAL) so the index stays current. This skill explains what flusso needs from Postgres and why — for the *schema* side (how tables become a document) see **flusso-schema**; for the sink side see **flusso-opensearch**.

Postgres is the *substrate*. This covers only the slice flusso touches; for the mechanics themselves, the [PostgreSQL logical replication docs](https://www.postgresql.org/docs/current/logical-replication.html) are the authority.

## The three things Postgres must provide

| Requirement | Why | If missing |
| --- | --- | --- |
| `wal_level = logical` | Logical decoding can't run without it. Server-wide setting, **needs a restart**. | flusso can't start capture. |
| A **replication slot** | The server's bookmark of how far flusso has consumed; it gates WAL retention. | flusso **creates it automatically** before the first backfill (needs only the `REPLICATION` role attribute). |
| **Row identity** on every replicated table — a primary key (usual) or an explicit `REPLICA IDENTITY` | A change has to be addressable to a row so flusso can rebuild the right document. | A table without a primary key works **only as a junction** (`many_to_many` / aggregate `through`), under `REPLICA IDENTITY FULL` (flusso sets it). As any other relation target every build fails ("has no primary key"); as a root it's skipped in backfill and its live documents are keyed by the whole row; under `DEFAULT`/`NOTHING` a live change errors ("relation … carries no key columns"). Fix: add a primary key. |

## The replication slot — the one operational gotcha

flusso always creates the slot on first connect (default name `flusso`; the `[source] slot` key, overridden by `--slot` / `FLUSSO_SLOT`). The catch lives in how slots work:

> **Postgres retains WAL until the slot's consumer confirms it.** A flusso that is down for a long time means WAL piling up on the server — eventually a disk-full outage.

So: **one slot → one running instance** (this is why the Helm chart pins `replicas: 1`). And **drop the slot when you retire a deployment** (`SELECT pg_drop_replication_slot('flusso');`), or it leaks WAL forever.

**The slot is also the seed's alibi.** A seeded index is only trustworthy while the slot that fed it exists — a slot flusso has to *create* starts at the current WAL position and knows nothing of earlier changes. So on a start where the slot is missing but the sink reports indexes as seeded (a replaced database — Postgres refuses `DROP DATABASE` while a logical slot is bound to it, so the slot always goes too — or a hand-dropped slot), flusso warns and **rebuilds every seeded index from scratch** into a fresh generation. Dropping the slot is therefore the supported "rebuild everything on next start" lever; `--skip-backfill` suppresses the rebuild (warn only).

A **running** flusso is safe even when the indexed tables are idle: it advances the slot from the walsender's keepalives (and from commits the publication filtered out), so steady writes to *unwatched* tables don't pin WAL retention. Only a stopped flusso lets WAL pile up.

## The publication — which tables stream

A publication is the server-side allowlist of tables whose changes are decoded. flusso derives the **full table set from your schema** — every root table plus every table a join or aggregate reads — and, by default, manages the publication for you (default name `flusso`, override `--publication`):

- `manage_publication = true` (the default): on `run`, flusso **auto-creates or extends** the publication to cover that table set — *if* the source role can (it must own those tables and hold `CREATE` on the database, or be superuser).
- When the role **can't**, flusso doesn't fail — it logs the exact `CREATE PUBLICATION` / `ALTER PUBLICATION … ADD TABLE` SQL for you to run with a privileged role, and carries on.
- `flusso check` prints the same coverage report read-only (no writes), so you see the gap before running.
- Opt out with `manage_publication = false` (or `FLUSSO_MANAGE_PUBLICATION=false` / `--manage-publication false`) to own the publication yourself:
  ```sql
  CREATE PUBLICATION flusso FOR TABLE users, orders, order_items  -- or FOR ALL TABLES
    WITH (publish_via_partition_root = true);
  ```

**Partitioned tables stream under the partition's name** unless the publication sets `publish_via_partition_root = true`, and flusso matches changes by table name, so without it every change to a partitioned table is dropped (flusso warns once per table: "a change arrived for a table no index reads"). A publication flusso creates sets it; an existing one is altered when an index reads a partitioned table and the role owns the publication, else flusso prints `ALTER PUBLICATION … SET (publish_via_partition_root = true);`. `flusso check` lists such tables under coverage.

**A new join/aggregate pulls in a new table** → the publication must grow to include it. With management on, flusso extends it automatically; with management off, that's a manual `ALTER PUBLICATION`. This is the usual answer to "I added a `has_many` and its rows aren't syncing."

## REPLICA IDENTITY — what the WAL carries for updates and deletes

`REPLICA IDENTITY` decides what *old* row data the WAL sends on UPDATE/DELETE:

- **default** (primary key) — the PK columns of the old row. Enough for a root table.
- **FULL** — the entire old row. flusso still keys the change by the primary key (not by every column), and reads the old row's *link column* from it. It also compares the old row with the new one, so an update that changes no column a document reads (fields, filters, `order_by`, aggregate input, link, each aggregate `via` hop's `foreign_key` and `filters`) rebuilds nothing; the reference lists what still rebuilds (a `raw` filter, a partitioned table, …). "I updated a row and the document didn't change" on a `FULL` table usually means the changed column isn't read. Owned meaning: the [Postgres source reference](https://alias2k.github.io/flusso/main/reference/source-postgres.html#updates-that-change-nothing-a-document-reads).
- **USING INDEX** — the columns of a unique index; one over `(id, parent_id)` carries the link with less WAL than `FULL`. It must include the primary key: an index on the link alone (`UNIQUE (parent_id)`) keys changes by that column and carries nothing extra.
- **NOTHING / keyless** — no identity; the table can't be addressed (see the table above).

**flusso sets `REPLICA IDENTITY FULL` on every table an index reads** (root, joined, aggregated, `belongs_to` target, junction, `via` table): with `manage_replica_identity = true` (the default) and a role that owns the table, `flusso run` issues `ALTER TABLE … REPLICA IDENTITY FULL;` at startup, before the slot is created (each table under a 5 s `lock_timeout`, one failure doesn't stop the others; a partitioned table is left alone only while the parent and every partition log the PK and every parent link; a member that doesn't log the PK — `USING INDEX` on an index without it, a dropped identity index, `NOTHING` — is set alone, a missing link sets the parent and each partition, and a partition added later is checked and set at the next start). A `USING INDEX` identity whose index carries the whole PK and every parent link is **kept as is**: only the unread-column skip is lost there. The PK rule holds on every table, link or not: an identity index without the PK (or a dropped one) is set to `FULL`, since changes would otherwise be keyed by the index's columns. Cost: every update and delete logs the whole old row, so more WAL. **The PK in every old row** is a correctness need on every table and partition: a partition's change is decoded under the parent and keyed by the parent's PK, so a partition whose identity leaves it out yields a null key — such a change addresses no document (one keyed by the row stays until `flusso reindex`; parents are still rebuilt when the old row carries the link), the stream warns once per table, and `flusso check` lists it as `primary key …` in the same group as a missing link. Beyond the key, two things need it, at two severities. **The parent link** on a child table (a `has_one`/`has_many` target's `foreign_key`, a `via` table's `foreign_key`, a junction's `left_key` unless in its PK): once such a row is **deleted** or **moved to another parent**, only the pre-image names the old parent, so without it the old document silently keeps a stale copy; when flusso can't set it (not the owner, or opted out with `manage_replica_identity = false` / `--manage-replica-identity false`), it **warns** with the SQL and once per table on such a change. **The rest of the row** on any table: without it an update that changes no column a document reads still rebuilds (correct, slower); reported as one **info** line per start. `flusso check` prints a **Replica identity** section with both groups apart, saying per table whether the next run will set it or keep it. Changes made before the link was set stay stale until `flusso reindex`. Owned meaning: the [Postgres source reference](https://alias2k.github.io/flusso/main/reference/source-postgres.html#replica-identity).

## How relational structure becomes a document

The declaration lives in `*.schema.yml` (see **flusso-schema** for the verbs and their key
siblings). What matters on this side is **reverse resolution**: when a *related* row changes, flusso
computes which root documents to rebuild from that join's key. Which is why **`primary_key` is
mandatory on the root once any relation exists**, and why a new join or aggregate pulls a new table
into the publication.

## Privileges, minimally

- **Stream + create the slot:** a role with `REPLICATION` + `SELECT` on the published tables. That's the floor.
- **Also manage the publication:** the role must additionally **own** those tables and hold `CREATE` on the database (or be superuser). Short of that, flusso prints the SQL and you run it as someone who can.
- **Also set every read table's replica identity:** ownership of those tables (or superuser). Same fallback: flusso prints the `ALTER TABLE … REPLICA IDENTITY FULL`.

## TLS — managed Postgres, internal PKI, mTLS

flusso's replication stream and its SQL connections negotiate TLS from **one merged decision**: the URL's libpq parameters (`sslmode`, `sslrootcert`, `sslcert`, `sslkey`) plus the flat `[source]` keys (`ssl_mode`, `ssl_root_cert`, `ssl_cert`, `ssl_key`, `ssl_sni_hostname`) — **config keys win**. Default is `prefer` (try TLS, fall back to plaintext), so local plaintext keeps working and a managed provider's `…?sslmode=require` URL works as pasted.

- **`require` verifies nothing** (libpq semantics — any cert accepted); use `verify-full` in production, with `ssl_root_cert` for an internal CA / RDS bundle.
- **mTLS** needs both `ssl_cert` and `ssl_key`; one without the other is a config error.
- **`ssl_sni_hostname`** (config-only, replication-only): the handshake hostname when connecting by IP or through a load balancer — `verify-full` to an IP requires it.
- `sslmode=allow` in a URL is `prefer` on the replication stream and `disable` on the SQL connections; don't use it.
- **No libpq environment**: `PGSSLMODE`, `PGPASSWORD`, `~/.pgpass` and every other `PG*` variable are ignored (flusso warns at start, naming each it finds). Put everything in the URL's own parts (host, port, user, password, path, `sslmode`/`sslrootcert`/`sslcert`/`sslkey`): query keys like `?host=` or `?hostaddr=` reach the SQL connections only, not the replication stream.

Full reference: the [Postgres source reference, TLS section](https://alias2k.github.io/flusso/main/reference/source-postgres.html#tls).

## Debugging checklist ("changes aren't showing up")

1. `wal_level = logical`? (`SHOW wal_level;` — needs a restart if you just changed it.)
2. Is the changed table **in the publication**, under its own name? (New join target? Partitioned table without `publish_via_partition_root`? `flusso check` shows coverage.)
3. Does the table have a **primary key**? Without one it works only as a junction (see the table above).
4. Deleted or re-parented child rows still in the old parent's doc? → the child table's replica identity misses its link column and flusso couldn't set it (not the owner, or `manage_replica_identity = false`); `flusso check` says which and prints the `ALTER TABLE … REPLICA IDENTITY FULL`. Then `flusso reindex` to repair what went stale.
5. Is another flusso (or a leftover slot) consuming the same slot? One slot, one consumer.
