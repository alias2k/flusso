//! `--backfill-sizes <INDEXES>`: when each index of a backfill of many
//! indexes of very different sizes is seeded (issue #666).
//!
//! The store is this mode's own: `INDEXES` tables `sized_1`, `sized_2`, …,
//! one index each on one sink. The first holds `--largest` rows; the others
//! take a tenth, a hundredth and a thousandth of it and no row at all, in
//! turn ([`rows_of`]), so most indexes are small and some are empty beside
//! one large one. Each of `--runs` rounds starts `flusso run` on a fresh
//! cluster side (no index, slot or publication) and polls `/status` until
//! every index reads `seeded`, keeping the moment each first did, from
//! spawning the binary.
//!
//! The tables are analysed after they are filled, so the source has a row
//! estimate for each walk; `--unanalysed` leaves them without statistics
//! (autovacuum off), the state right after a bulk load.
//!
//! ```text
//! flusso-bench --backfill-sizes 21 --largest 200000 --runs 3 --out target/bench
//! ```
//!
//! Writes `backfill-sizes/sizes.json`: per round, every index with its rows
//! and its seconds to `seeded`, the round's mean over the indexes and the
//! last index's time, and the load average at the start. Not a headline
//! metric: `bench.yml` does not run it and it adds no history series.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::flusso::Flusso;
use crate::services;

/// The longest one backfill may take.
const BACKFILL_CAP: Duration = Duration::from_secs(1800);

/// Above what a backfill of this store holds: the cap is not what this
/// measures.
const RSS_CAP_MIB: u64 = 8192;

/// One index of one round.
#[derive(Debug, Clone, Serialize)]
struct Seeded {
    index: String,
    rows: u64,
    seconds: f64,
}

/// One backfill.
#[derive(Debug, Serialize)]
struct Round {
    round: usize,
    load_average: Option<f64>,
    /// The mean of the indexes' seconds to `seeded`.
    mean_seconds: f64,
    /// When the last index was seeded.
    all_seconds: f64,
    indexes: Vec<Seeded>,
}

#[derive(Debug, Serialize)]
struct SizesReport {
    indexes: usize,
    largest: u64,
    analysed: bool,
    images: crate::report::Images,
    rounds: Vec<Round>,
}

/// The rows of the `position`th table (from 0): the first holds `largest`,
/// the rest a tenth, a hundredth, a thousandth of it and none, in turn.
fn rows_of(position: usize, largest: u64) -> u64 {
    if position == 0 {
        return largest;
    }
    match position % 4 {
        1 => largest / 10,
        2 => largest / 100,
        3 => largest / 1000,
        _ => 0,
    }
}

fn table(position: usize) -> String {
    format!("sized_{}", position + 1)
}

/// Run the measurement and write `out/sizes.json`.
pub(crate) async fn run(
    indexes: usize,
    largest: u64,
    analysed: bool,
    runs: usize,
    bin: &Path,
    out: &Path,
    pg_delay_ms: Option<u64>,
) -> Result<()> {
    if indexes < 2 || runs == 0 || largest == 0 {
        bail!("--backfill-sizes takes at least 2 indexes, --largest and --runs at least 1");
    }
    let services = services::start(pg_delay_ms).await?;
    let admin = test_postgres::sql::connect(&services.pg_url)
        .await
        .context("connecting to Postgres")?;
    let sizes: Vec<u64> = (0..indexes)
        .map(|position| rows_of(position, largest))
        .collect();
    for (position, rows) in sizes.iter().enumerate() {
        admin
            .batch_execute(&table_sql(&table(position), *rows, analysed))
            .await
            .with_context(|| format!("filling {}", table(position)))?;
    }

    let workdir = tempfile::tempdir()?;
    let config = write_config(indexes, workdir.path())?;
    tracing::info!(indexes, largest, analysed, "backfill of many indexes");
    let client = reqwest::Client::new();

    let mut rounds = Vec::new();
    for round in 1..=runs {
        crate::startup::reset(&admin, &client, &services.os_url).await?;
        let load_average = crate::startup::load_average();
        let spawned = Instant::now();
        let mut child = Flusso::spawn(
            bin,
            &config,
            workdir.path(),
            &services.flusso_pg_url,
            &services.flusso_os_url,
            RSS_CAP_MIB,
            &[],
        )
        .await?;
        let seeded = child.wait_each_seeded(spawned, BACKFILL_CAP).await?;
        child.stop().await?;
        let report = round_of(round, load_average, &sizes, &seeded)?;
        tracing::info!(
            round,
            mean = %format!("{:.3}", report.mean_seconds),
            all = %format!("{:.3}", report.all_seconds),
            load_average = ?load_average,
            "every index seeded, seconds"
        );
        rounds.push(report);
    }

    let report = SizesReport {
        indexes,
        largest,
        analysed,
        images: services.images(),
        rounds,
    };
    std::fs::create_dir_all(out)?;
    let path = out.join("sizes.json");
    std::fs::write(&path, serde_json::to_string_pretty(&report)?)?;
    tracing::info!(path = %path.display(), "report written");
    Ok(())
}

/// One round's report from the moment each index was first seen seeded.
fn round_of(
    round: usize,
    load_average: Option<f64>,
    sizes: &[u64],
    seeded: &BTreeMap<String, Duration>,
) -> Result<Round> {
    let mut indexes = Vec::with_capacity(sizes.len());
    for (position, rows) in sizes.iter().enumerate() {
        let index = table(position);
        let seconds = seeded
            .get(&index)
            .with_context(|| format!("{index} was never reported seeded"))?
            .as_secs_f64();
        indexes.push(Seeded {
            index,
            rows: *rows,
            seconds,
        });
    }
    let all_seconds = indexes
        .iter()
        .map(|index| index.seconds)
        .fold(0.0, f64::max);
    let mean_seconds = indexes.iter().map(|index| index.seconds).sum::<f64>() / sizes.len() as f64;
    Ok(Round {
        round,
        load_average,
        mean_seconds,
        all_seconds,
        indexes,
    })
}

/// Drops, creates and fills one table, analysed or left without statistics.
fn table_sql(table: &str, rows: u64, analysed: bool) -> String {
    let mut sql = format!(
        "DROP TABLE IF EXISTS {table}; \
         CREATE TABLE {table} (\
             id bigint PRIMARY KEY, name text NOT NULL, note text, amount integer NOT NULL, \
             created_at timestamptz NOT NULL DEFAULT now()\
         ) WITH (autovacuum_enabled = off); \
         INSERT INTO {table} (id, name, note, amount) \
         SELECT g, 'name ' || g, repeat('note ', 1 + (g % 7)::int), (g % 1000)::int \
         FROM generate_series(1, {rows}) g;"
    );
    if analysed {
        let _ = write!(sql, " ANALYZE {table};");
    }
    sql
}

/// A deployment of one index per table on one OpenSearch sink, its schemas
/// beside it. Returns the config's path.
fn write_config(indexes: usize, workdir: &Path) -> Result<PathBuf> {
    let mut config = String::from(
        "[source]\ntype = \"postgres\"\n\
         connection_url = \"postgres://postgres:postgres@127.0.0.1:5432/flusso\"\n\n\
         [sinks.primary]\ntype = \"opensearch\"\nurl = \"http://127.0.0.1:9200\"\n\
         tls_verify = false\n",
    );
    for position in 0..indexes {
        let table = table(position);
        let schema = workdir.join(format!("{table}.schema.yml"));
        std::fs::write(
            &schema,
            format!(
                "version: 1\ntable: {table}\nprimary_key: id\n\nfields:\n  \
                 - long: id\n    required: true\n  \
                 - text: name\n    required: true\n  \
                 - text: note\n    required: false\n  \
                 - integer: amount\n    required: true\n  \
                 - timestamp: createdAt\n    column: created_at\n    required: true\n"
            ),
        )?;
        writeln!(
            config,
            "\n[[index]]\nname = \"{table}\"\nschema = {:?}\nenabled = true",
            schema.display().to_string()
        )?;
    }
    let path = workdir.join("flusso.toml");
    std::fs::write(&path, config)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_table_is_large_and_the_rest_are_small_or_empty() {
        let sizes: Vec<u64> = (0..9).map(|position| rows_of(position, 200_000)).collect();

        assert_eq!(
            sizes,
            [200_000, 20_000, 2_000, 200, 0, 20_000, 2_000, 200, 0]
        );
    }

    #[test]
    fn the_deployment_declares_one_index_per_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_config(3, dir.path()).unwrap();
        let text = std::fs::read_to_string(path).unwrap();

        for name in ["sized_1", "sized_2", "sized_3"] {
            assert!(text.contains(&format!("name = \"{name}\"")), "{text}");
            assert!(dir.path().join(format!("{name}.schema.yml")).exists());
        }
        assert!(!text.contains("sized_4"), "{text}");
    }

    #[test]
    fn a_round_reports_each_index_its_mean_and_the_last() {
        let seeded = BTreeMap::from([
            ("sized_1".to_owned(), Duration::from_secs(9)),
            ("sized_2".to_owned(), Duration::from_secs(3)),
        ]);

        let round = round_of(1, None, &[100, 10], &seeded).unwrap();

        assert_eq!(round.all_seconds, 9.0);
        assert_eq!(round.mean_seconds, 6.0);
        assert_eq!(round.indexes.len(), 2);
        assert!(round_of(1, None, &[100, 10, 1], &seeded).is_err());
    }
}
