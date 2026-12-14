# Your own Postgres and OpenSearch

Prepare a Postgres and an OpenSearch you operate so flusso can stream from one into the other, and verify each prerequisite before the first run.

## When to use this

You've run the [Quickstart](../start/quickstart.md) against the dev stack and now want flusso as a guest in your infrastructure. The requirement tables live in [Source: Postgres](../reference/source-postgres.md#server-requirements) and [Sink: OpenSearch](../reference/sink-opensearch.md#cluster-requirements); these steps verify them in order.

## Steps

1. **Turn on logical replication.** Postgres 14 or newer, with `wal_level = logical`. This needs a restart. Leave room in `max_wal_senders` and `max_replication_slots` for flusso plus any other consumer, and in `max_connections` for [its SQL connections](../reference/source-postgres.md#connections-flusso-holds).

   ```sql
   SHOW wal_level;                 -- logical
   SHOW max_replication_slots;     -- at least 1 free
   ```

2. **Create the role.** `REPLICATION` to stream and create the slot, `SELECT` on every table any index reads.

   ```sql
   CREATE ROLE flusso WITH LOGIN REPLICATION PASSWORD '…';
   GRANT SELECT ON ALL TABLES IN SCHEMA public TO flusso;
   ```

   To let flusso manage the publication and set [`REPLICA IDENTITY FULL`](../reference/source-postgres.md#replica-identity) on the tables an index reads too, the role must own those tables (and hold `CREATE` on the database, for the publication). Otherwise flusso prints the SQL and you run it as a privileged role.

3. **Confirm row identity.** Every replicated table needs a single-column primary key or an explicit `REPLICA IDENTITY`. A table without a primary key works only as a junction; see [Tables without a primary key](../reference/source-postgres.md#tables-without-a-primary-key).

   ```sql
   SELECT relname FROM pg_class c
   WHERE relkind = 'r' AND relnamespace = 'public'::regnamespace
     AND NOT EXISTS (SELECT 1 FROM pg_index i WHERE i.indrelid = c.oid AND i.indisprimary);
   ```

   An empty result means every table has a primary key.

   Child tables (the target of a `has_one`/`has_many`, a junction) also need their parent link in the WAL, or deleting a child row leaves its old parent's document stale. flusso sets `REPLICA IDENTITY FULL` on them itself when the role owns them; otherwise `flusso check` lists them with the `ALTER TABLE` to run. See [Deleted and re-parented rows](../reference/source-postgres.md#deleted-and-re-parented-rows).

4. **Create the publication, or let flusso.** With a privileged role, `flusso run` creates and extends it. To do it yourself, take the table list from `flusso check`'s coverage report:

   ```sql
   CREATE PUBLICATION flusso FOR TABLE users, orders, order_items
     WITH (publish_via_partition_root = true);
   ```

   The option makes a partitioned table's changes arrive under its own name rather than each partition's; see [Capture](../reference/source-postgres.md#capture).

5. **Prepare the OpenSearch user.** OpenSearch 2.x, reachable over HTTP(S), with a user that can create, alias, write, and delete flusso's indexes and the `flusso_meta` index, and read `flusso_meta` with `_mget` ([every requirement](../reference/sink-opensearch.md#cluster-requirements)). Verify the endpoint and credentials:

   ```sh
   curl -u flusso:"$OS_PASSWORD" https://search.internal:9200/
   ```

   With `text_analysis = "icu"`, confirm the plugin: `curl …/_cat/plugins | grep analysis-icu`.

6. **Run `check` against both.**

   ```sh
   SOURCE_POSTGRES_CONNECTION_URL=… PRIMARY_OPENSEARCH_URL=… flusso check --config flusso.toml
   ```

   A passing check means the files load, every declared type matches a live column, and the publication and replica identities cover every table, or the next `run` closes what's missing itself. Anything else is an error with the SQL to run: see [Capture gaps](../reference/checks.md#capture-gaps).

## Options and variations

- **TLS to Postgres.** A managed provider's `…?sslmode=require` URL works as pasted, but `require` doesn't verify the server. Set `ssl_mode = "verify-full"` and `ssl_root_cert` for production. See [TLS](../reference/source-postgres.md#tls).
- **OpenSearch behind a private CA.** Set `ca_file` on the sink to the CA's PEM bundle; see [TLS](../reference/sink-opensearch.md#tls-and-transport-errors). `tls_verify = false` skips verification, for development only.
- **WAL retention.** Postgres keeps WAL until the slot confirms it. A flusso that stays down for days grows the WAL. Drop the slot when retiring a deployment: `SELECT pg_drop_replication_slot('flusso');`.
- **Slot and publication names** are the `slot` and `publication` keys of `[source]`; the `--slot` and `--publication` flags override them. See [Source: Postgres](../reference/source-postgres.md#capture).

## Related

- [Source: Postgres](../reference/source-postgres.md) and [Sink: OpenSearch](../reference/sink-opensearch.md) for every option.
- [Recover from a dropped slot](../operate/dropped-slot.md) for what happens when the slot goes missing later.
