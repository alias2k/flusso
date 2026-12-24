//! `flusso-bench`: run one scenario against the real `flusso` binary and
//! report the headline metrics.
//!
//! A run is four phases, each timed and capped:
//!
//! 1. **Seed.** Start Postgres and OpenSearch (or take them from
//!    `BENCH_PG_URL` / `BENCH_OS_URL`), create the scenario's store, seed it
//!    deterministically at the chosen scale.
//! 2. **Backfill.** Spawn `flusso run` and wait until `/status` reports `live`
//!    with every index seeded. Reports `backfill_docs_per_s`.
//! 3. **Latency.** A paced trickle of changes; each stamped root-row update is
//!    timed until its document is searchable. Reports `visible_latency_p50_ms`
//!    and `_p99_ms` — refresh included, as a user sees it.
//! 4. **Drain.** A burst of changes from several writers as fast as Postgres
//!    accepts; time until every sink has nothing in flight. Reports
//!    `drain_changes_per_s`.
//!
//! The `sync-standby` scenario runs `reference` with phases 3 and 4 committing
//! behind an emulated synchronous standby (see `standby.rs`), so every change
//! reaches flusso before it is visible and is held until it is.
//!
//! Throughout, the child's peak resident set and CPU time are sampled
//! (`peak_rss_mib`, `cpu_seconds`), and the flush-duration histogram from
//! `/metrics` gives the attribution figures (`flush_p50_ms`, `flush_p99_ms`).
//! Each of phases 2–4 also gets an **attribution table** (`attribution.rs`):
//! the share of its wall time each pipeline stage took, per sink, read from
//! flusso's `flusso.stage.duration` histogram, logged and written to
//! `attribution.md` and `summary.json` (not a data point). It ends with what
//! the phase cost OpenSearch by its own counters (`opensearch.rs`): refreshes
//! per shard copy, merges, documents indexed and segments, read from `_stats`
//! at the same boundaries.
//!
//! ```text
//! flusso-bench --scenario reference --scale ci --out target/bench/reference-ci
//! ```
//!
//! `--startup <COPIES>` measures start-up instead (see `startup.rs`): time to
//! `live` with each index declared `COPIES` times and the backfill skipped.
//!
//! `--backfill-sizes <INDEXES>` measures a backfill of many indexes of very
//! different sizes instead (see `sizes.rs`): when each index is seeded.
//!
//! `--trickle` measures what a sparse live stream costs OpenSearch in
//! refreshes and merges instead (see `trickle.rs`): single-row commits at
//! fixed gaps after the backfill, with no search sent.
//!
//! `--pg-delay-ms <MS>` (`BENCH_PG_DELAY_MS`) puts that round trip between
//! flusso and Postgres through Toxiproxy (see `delay.rs`); the harness's own
//! sessions stay direct.
//!
//! Four options serve backfill experiments (issues #652, #654):
//! `--backfill-only` stops after phase 2, `--rows-factor <N>` multiplies the
//! preset's root tables, `--sink-set <KEY=TOML>` (repeatable) adds an option
//! to the scenario's `[sinks.primary]` table, and `--profile` reads what
//! surrounds the backfill into `summary.json` (`profile.rs`). The child inherits the environment, so
//! `FLUSSO_WRITES`, `FLUSSO_BUILDS` and `FLUSSO_BATCH_MAX_CHANGES` reach it.
//!
//! Needs Docker (or the two env URLs) and the `flusso` binary: `--flusso-bin`
//! or `FLUSSO_BIN`, else a release build of `flusso-cli` is made first.

mod attribution;
mod delay;
mod flusso;
mod opensearch;
mod probe;
mod profile;
mod report;
mod scale;
mod scenario;
mod services;
mod sizes;
mod standby;
mod startup;
mod trickle;
mod writer;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use clap::Parser;

use crate::attribution::{Attribution, Scrape};
use crate::opensearch::Snapshot;
use crate::report::{Failure, Report};
use crate::scale::{Scale, ScaleName};
use crate::scenario::{Scenario, ScenarioName};

#[derive(Debug, Parser)]
#[command(
    name = "flusso-bench",
    about = "Run a flusso benchmark scenario against the real binary"
)]
struct Args {
    /// The scenario to run.
    #[arg(long, value_enum, default_value_t = ScenarioName::Reference)]
    scenario: ScenarioName,
    /// The scale preset.
    #[arg(long, value_enum, default_value_t = ScaleName::Ci)]
    scale: ScaleName,
    /// Directory for `smaller.json`, `bigger.json`, `summary.json` (or
    /// `failure.json`).
    #[arg(long, default_value = "target/bench")]
    out: PathBuf,
    /// The `flusso` binary to drive; built from the workspace when omitted.
    #[arg(long, env = "FLUSSO_BIN")]
    flusso_bin: Option<PathBuf>,
    /// Seed for the change generator.
    #[arg(long, default_value_t = 42)]
    seed: u64,
    /// Measure start-up instead of the four phases: each index declared this
    /// many times, the backfill skipped, time to `live` fresh and on restart.
    #[arg(long, value_name = "COPIES")]
    startup: Option<usize>,
    /// How many fresh + restart rounds `--startup` times, or how many
    /// backfills `--backfill-sizes` does.
    #[arg(long, default_value_t = 3)]
    runs: usize,
    /// Measure a backfill of this many indexes of very different sizes
    /// instead of the four phases: when each index is seeded. Its store is
    /// its own, whatever `--scenario` says.
    #[arg(long, value_name = "INDEXES")]
    backfill_sizes: Option<usize>,
    /// The rows of the largest table `--backfill-sizes` fills.
    #[arg(long, default_value_t = 200_000, value_name = "ROWS")]
    largest: u64,
    /// Leave the tables `--backfill-sizes` fills without statistics.
    #[arg(long)]
    unanalysed: bool,
    /// Measure what a sparse live stream costs OpenSearch in refreshes and
    /// merges instead of the latency and drain phases: after the backfill,
    /// single-row commits at each `--trickle-gaps-ms` gap, then in clumps,
    /// with no search sent to the indexes.
    #[arg(long)]
    trickle: bool,
    /// The gaps `--trickle` commits at, in milliseconds: by default below,
    /// around and above the sink's 10 s `refresh_interval`.
    #[arg(
        long,
        value_delimiter = ',',
        default_value = "200,2000,20000",
        value_name = "MS"
    )]
    trickle_gaps_ms: Vec<u64>,
    /// Commits to each index's root table per `--trickle` gap.
    #[arg(long, default_value_t = 20, value_name = "CHANGES")]
    trickle_changes: u64,
    /// How long `--trickle` waits after a shape's last change landed before
    /// it reads the counters. By default 2 s past the longest
    /// `refresh_interval` the seeded indexes carry, so the refresh OpenSearch
    /// schedules for that change is counted with it.
    #[arg(long, value_name = "MS")]
    trickle_settle_ms: Option<u64>,
    /// Fail the run when flusso's peak RSS passes this many MiB: a check that
    /// the memory budget (`FLUSSO_MAX_BUILT_MIB`) still binds.
    #[arg(long, value_name = "MIB")]
    max_peak_rss_mib: Option<f64>,
    /// Add this round trip, in whole milliseconds, between flusso and
    /// Postgres through Toxiproxy (`0`: the proxy with no delay). The
    /// harness's own sessions stay direct. Linux only (host networking).
    #[arg(long, env = "BENCH_PG_DELAY_MS", value_name = "MS")]
    pg_delay_ms: Option<u64>,
    /// Stop once the backfill is seeded: no latency or drain phase.
    #[arg(long)]
    backfill_only: bool,
    /// Multiply the preset's root tables (users, products, orders) by this.
    #[arg(long, default_value_t = 1, value_name = "N")]
    rows_factor: i64,
    /// Add `KEY = TOML` to the scenario's `[sinks.primary]` table, e.g.
    /// `batch_size=2048` or `index_settings={ translog = { durability = "async" } }`.
    #[arg(long, value_name = "KEY=TOML")]
    sink_set: Vec<String>,
    /// Read what surrounds the backfill into `summary.json` (issue #654):
    /// flusso's step recorder, `pg_stat_statements`, OpenSearch's statistics
    /// and every process's CPU time.
    #[arg(long)]
    profile: bool,
    /// Create the scenario's tables in `BENCH_PG_URL`, seed them, `VACUUM
    /// ANALYZE`, `CHECKPOINT`, and stop: the rig (`rig/rig.sh`) seeds once.
    #[arg(long)]
    seed_only: bool,
    /// Run against a database `--seed-only` already seeded at the same
    /// `--rows-factor`.
    #[arg(long)]
    no_seed: bool,
    /// The run's wall-clock cap, in place of the preset's.
    #[arg(long, value_name = "SECS")]
    wall_cap_secs: Option<u64>,
}

/// What an experiment changes about a run of the four phases.
#[derive(Debug, Clone, Default)]
struct Experiment {
    backfill_only: bool,
    sink_set: Vec<String>,
    profile: bool,
    no_seed: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                "info,tokio_postgres=warn,testcontainers=warn,bollard=warn".into()
            }),
        )
        .with_writer(std::io::stderr)
        .init();
    let args = Args::parse();
    let mut scale = Scale::for_scenario(args.scenario, args.scale).times(args.rows_factor.max(1));
    if let Some(cap) = args.wall_cap_secs {
        scale.wall_cap_secs = cap;
    }
    let experiment = Experiment {
        backfill_only: args.backfill_only,
        sink_set: args.sink_set.clone(),
        profile: args.profile,
        no_seed: args.no_seed,
    };
    let scenario = Arc::new(Scenario::new(args.scenario));
    if args.seed_only {
        return seed_only(&scenario, &scale).await;
    }
    let out = args.out.join(format!(
        "{}-{}",
        args.scenario.as_str(),
        args.scale.as_str()
    ));
    let bin = match args.flusso_bin {
        // flusso runs as a container: there is no binary to find or build.
        None if flusso::in_container() => PathBuf::from("docker"),
        // The child runs in its own folder, so a relative path would miss.
        Some(bin) => bin
            .canonicalize()
            .with_context(|| format!("finding {}", bin.display()))?,
        None => build_flusso().await?,
    };
    if let Some(copies) = args.startup {
        let out = args.out.join(format!("{}-startup", args.scenario.as_str()));
        return startup::run(&scenario, copies, args.runs, &bin, &out, args.pg_delay_ms).await;
    }

    if let Some(indexes) = args.backfill_sizes {
        return sizes::run(
            indexes,
            args.largest,
            !args.unanalysed,
            args.runs,
            &bin,
            &args.out.join("backfill-sizes"),
            args.pg_delay_ms,
        )
        .await;
    }

    if args.trickle {
        let out = args.out.join(format!(
            "{}-{}-trickle",
            args.scenario.as_str(),
            args.scale.as_str()
        ));
        let options = trickle::Options {
            gaps: args
                .trickle_gaps_ms
                .iter()
                .map(|gap| Duration::from_millis(*gap))
                .collect(),
            changes: args.trickle_changes,
            settle: args.trickle_settle_ms.map(Duration::from_millis),
        };
        return trickle::run(&scenario, &scale, &bin, &out, args.pg_delay_ms, options).await;
    }

    let mut phase = "setup".to_owned();
    match run(
        &scenario,
        &scale,
        &bin,
        args.seed,
        args.pg_delay_ms,
        &experiment,
        &mut phase,
    )
    .await
    {
        Ok(report) => {
            report.write(&out)?;
            report.log();
            tracing::info!(dir = %out.display(), "report written");
            let peak = report
                .smaller
                .iter()
                .find(|point| point.name.ends_with("/peak_rss_mib"))
                .map(|point| point.value);
            match (args.max_peak_rss_mib, peak) {
                (Some(cap), Some(peak)) if peak > cap => anyhow::bail!(
                    "flusso's peak RSS was {peak:.0} MiB, past the cap of {cap:.0} MiB: \
                     is the memory budget still binding?"
                ),
                _ => Ok(()),
            }
        }
        Err(error) => {
            let failure = Failure {
                scenario: args.scenario.as_str().to_owned(),
                scale: args.scale.as_str().to_owned(),
                phase: phase.clone(),
                reason: format!("{error:#}"),
            };
            failure.write(&out)?;
            tracing::error!(phase, "run failed: {error:#}");
            Err(error)
        }
    }
}

/// Seed `BENCH_PG_URL` and leave it as a settled server would be: statistics
/// gathered, hint bits set, nothing left for the next checkpoint.
async fn seed_only(scenario: &Scenario, scale: &Scale) -> Result<()> {
    let url = std::env::var("BENCH_PG_URL").context("--seed-only needs BENCH_PG_URL")?;
    let admin = test_postgres::sql::connect(&url)
        .await
        .context("connecting to Postgres")?;
    let started = Instant::now();
    admin
        .batch_execute(scenario.schema_sql())
        .await
        .context("creating the scenario's tables")?;
    admin
        .batch_execute(&scenario.seed_sql(scale))
        .await
        .context("seeding the scenario")?;
    tracing::info!(
        documents = scenario.root_documents(scale),
        seconds = %format!("{:.1}", started.elapsed().as_secs_f64()),
        "seeded"
    );
    admin.batch_execute("VACUUM ANALYZE").await?;
    admin.batch_execute("CHECKPOINT").await?;
    tracing::info!(
        seconds = %format!("{:.1}", started.elapsed().as_secs_f64()),
        "vacuumed, analysed and checkpointed"
    );
    Ok(())
}

/// `cargo build --release -p flusso-cli`, and return the binary path.
async fn build_flusso() -> Result<PathBuf> {
    let root = workspace_root();
    tracing::info!("building flusso (release)");
    let status = tokio::process::Command::new("cargo")
        .args(["build", "--release", "-p", "flusso-cli"])
        .current_dir(&root)
        .status()
        .await
        .context("running cargo build")?;
    if !status.success() {
        bail!("cargo build failed with {status}");
    }
    let target = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| root.join("target"));
    let bin = target.join("release").join("flusso");
    if !bin.is_file() {
        bail!("built binary not found at {}", bin.display());
    }
    Ok(bin)
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from("."))
}

async fn run(
    scenario: &Arc<Scenario>,
    scale: &Scale,
    bin: &Path,
    seed: u64,
    pg_delay_ms: Option<u64>,
    experiment: &Experiment,
    phase: &mut String,
) -> Result<Report> {
    let run_started = Instant::now();
    let wall_cap = Duration::from_secs(scale.wall_cap_secs);
    let remaining = |phase: &str| -> Result<Duration> {
        wall_cap
            .checked_sub(run_started.elapsed())
            .with_context(|| format!("the wall-clock cap {wall_cap:?} ran out before {phase}"))
    };

    // ── 1. seed ──────────────────────────────────────────────────────────────
    let services = services::start(pg_delay_ms).await?;
    let admin = Arc::new(
        test_postgres::sql::connect(&services.pg_url)
            .await
            .context("connecting to Postgres")?,
    );
    let seed_started = Instant::now();
    if !experiment.no_seed {
        admin
            .batch_execute(scenario.schema_sql())
            .await
            .context("creating the scenario's tables")?;
        admin
            .batch_execute(&scenario.seed_sql(scale))
            .await
            .context("seeding the scenario")?;
    }
    let seed_seconds = seed_started.elapsed().as_secs_f64();
    let documents = scenario.root_documents(scale);
    tracing::info!(documents, seconds = %format!("{seed_seconds:.1}"), "seeded");

    // ── 2. backfill ──────────────────────────────────────────────────────────
    *phase = "backfill".to_owned();
    let os_client = reqwest::Client::new();
    let indexes: Vec<&str> = scenario
        .roots(scale)
        .iter()
        .map(|root| root.index)
        .collect();
    let opensearch = || Snapshot::read(&os_client, &services.os_url, &indexes);
    let os_empty = opensearch().await?;
    let workdir = tempfile::tempdir()?;
    let config = if experiment.sink_set.is_empty() {
        scenario.config_path()
    } else {
        let path = workdir.path().join("flusso.toml");
        std::fs::write(&path, scenario.config_with(&experiment.sink_set)?)?;
        path
    };
    let profiling = if experiment.profile {
        Some(profile::before(admin.as_ref(), &services).await)
    } else {
        None
    };
    let spawned = Instant::now();
    let mut child = flusso::Flusso::spawn(
        bin,
        &config,
        workdir.path(),
        &services.flusso_pg_url,
        &services.flusso_os_url,
        scale.rss_cap_mib,
        &[],
    )
    .await?;
    let backfill = match child.wait_seeded(spawned, remaining("backfill")?).await {
        Ok(backfill) => backfill,
        Err(error) => return Err(error.context(child.log_tail())),
    };
    let profiled = match profiling {
        Some(before) => {
            profile::after(
                before,
                &child,
                admin.as_ref(),
                &services,
                backfill.as_secs_f64(),
            )
            .await
        }
        None => serde_json::Value::Null,
    };
    let backfill_docs_per_s = documents as f64 / backfill.as_secs_f64();
    let seeded = Scrape::parse(&child.metrics().await?);
    let mut attributions = vec![
        Attribution::between(
            "backfill",
            &Scrape::default(),
            &seeded,
            backfill.as_secs_f64(),
        )
        .with_opensearch(opensearch().await?.since(&os_empty)),
    ];
    tracing::info!(
        seconds = %format!("{:.1}", backfill.as_secs_f64()),
        docs_per_s = %format!("{backfill_docs_per_s:.0}"),
        "backfilled"
    );

    if experiment.backfill_only {
        let resources = child.stop().await?;
        let mut report = Report {
            scenario: scenario.name.as_str().to_owned(),
            scale: serde_json::to_value(scale)?,
            images: services.images(),
            pg_round_trip: services.pg_delay.clone(),
            phases: serde_json::json!({
                "seed_seconds": seed_seconds,
                "backfill_seconds": backfill.as_secs_f64(),
                "backfill_documents": documents,
                "total_seconds": run_started.elapsed().as_secs_f64(),
                "attribution": attributions,
                "profile": profiled,
            }),
            smaller: Vec::new(),
            bigger: Vec::new(),
            attribution: attributions
                .iter()
                .map(Attribution::markdown)
                .collect::<Vec<_>>()
                .join("\n"),
        };
        report.smaller("peak_rss_mib", "MiB", resources.peak_rss_mib);
        report.smaller("cpu_seconds", "s", resources.cpu_seconds);
        report.bigger("backfill_docs_per_s", "docs/s", backfill_docs_per_s);
        return Ok(report);
    }

    // ── 3. latency ───────────────────────────────────────────────────────────
    *phase = "latency".to_owned();
    let writer_count = usize::try_from(scale.writers.max(1))?;
    let (_standby, writers) = if scenario.name == ScenarioName::SyncStandby {
        let (standby, writers) = standby::start(&admin, &services.pg_url, writer_count).await?;
        tracing::info!(round_trip = ?standby::ROUND_TRIP, "emulating a synchronous standby");
        (Some(standby), writers)
    } else {
        let writers = writer::Writers::connect(&services.pg_url, writer_count, None).await?;
        (None, writers)
    };
    let ids = Arc::new(scenario.id_counters(scale));
    let probe_cap = Duration::from_secs(60).min(remaining("latency")?);
    let trickle_before = Scrape::parse(&child.metrics().await?);
    let os_trickle_before = opensearch().await?;
    let trickle_started = Instant::now();
    let latencies = writer::probed_trickle(
        &writers,
        scenario,
        scale,
        &ids,
        &services.os_url,
        seed,
        probe_cap,
    )
    .await?;
    let trickle_seconds = trickle_started.elapsed().as_secs_f64();
    attributions.push(
        Attribution::between(
            "trickle",
            &trickle_before,
            &Scrape::parse(&child.metrics().await?),
            trickle_seconds,
        )
        .with_opensearch(opensearch().await?.since(&os_trickle_before)),
    );
    let p50 = latencies
        .percentile(0.5)
        .context("no latency samples")?
        .as_secs_f64()
        * 1_000.0;
    let p99 = latencies
        .percentile(0.99)
        .context("no latency samples")?
        .as_secs_f64()
        * 1_000.0;
    tracing::info!(
        probes = latencies.samples.len(),
        p50_ms = %format!("{p50:.1}"),
        p99_ms = %format!("{p99:.1}"),
        "latency measured"
    );

    // ── 4. drain ─────────────────────────────────────────────────────────────
    *phase = "drain".to_owned();
    child
        .wait_drained(0, 0, remaining("drain")?)
        .await
        .context("settling before the burst")?;
    let baseline = child.captured().await?;
    let burst_before = child.metrics().await?;
    let flushes_before =
        report::histogram_count(&burst_before, "flusso_flush_duration_seconds", "primary");
    let burst_before = Scrape::parse(&burst_before);
    let os_burst_before = opensearch().await?;
    let burst = writer::burst(
        &writers,
        Arc::clone(scenario),
        Arc::new(scale.clone()),
        Arc::clone(&ids),
        seed,
    )
    .await?;
    let drained = child
        .wait_drained(baseline, burst.rows, remaining("drain")?)
        .await?;
    let drain_seconds = drained.duration_since(burst.started).as_secs_f64();
    let write_seconds = burst
        .writers_done
        .duration_since(burst.started)
        .as_secs_f64();
    let drain_changes_per_s = burst.rows as f64 / drain_seconds;
    tracing::info!(
        rows = burst.rows,
        statements = burst.statements,
        write_seconds = %format!("{write_seconds:.1}"),
        drain_seconds = %format!("{drain_seconds:.1}"),
        changes_per_s = %format!("{drain_changes_per_s:.0}"),
        "burst drained"
    );

    // ── attribution + resources ──────────────────────────────────────────────
    let metrics = child.metrics().await?;
    attributions.push(
        Attribution::between(
            "burst",
            &burst_before,
            &Scrape::parse(&metrics),
            drain_seconds,
        )
        .with_opensearch(opensearch().await?.since(&os_burst_before)),
    );
    let burst_flushes =
        report::histogram_count(&metrics, "flusso_flush_duration_seconds", "primary")
            .zip(flushes_before)
            .map(|(after, before)| after - before);
    let flush_p50 =
        report::histogram_quantile(&metrics, "flusso_flush_duration_seconds", "primary", 0.5);
    let flush_p99 =
        report::histogram_quantile(&metrics, "flusso_flush_duration_seconds", "primary", 0.99);
    let resources = child.stop().await?;

    let mut report = Report {
        scenario: scenario.name.as_str().to_owned(),
        scale: serde_json::to_value(scale)?,
        images: services.images(),
        pg_round_trip: services.pg_delay.clone(),
        phases: serde_json::json!({
            "seed_seconds": seed_seconds,
            "backfill_seconds": backfill.as_secs_f64(),
            "backfill_documents": documents,
            "latency_probes": latencies.samples.len(),
            "latency_changes": latencies.changes,
            "burst_rows": burst.rows,
            "burst_statements": burst.statements,
            "burst_write_seconds": write_seconds,
            "drain_seconds": drain_seconds,
            "burst_flushes": burst_flushes,
            "total_seconds": run_started.elapsed().as_secs_f64(),
            "attribution": attributions,
        }),
        smaller: Vec::new(),
        bigger: Vec::new(),
        attribution: attributions
            .iter()
            .map(Attribution::markdown)
            .collect::<Vec<_>>()
            .join("\n"),
    };
    report.latency("visible_latency_p50_ms", p50);
    report.latency("visible_latency_p99_ms", p99);
    report.smaller("peak_rss_mib", "MiB", resources.peak_rss_mib);
    report.smaller("cpu_seconds", "s", resources.cpu_seconds);
    if let Some(p) = flush_p50 {
        report.smaller("flush_p50_ms", "ms", p * 1_000.0);
    }
    if let Some(p) = flush_p99 {
        report.smaller("flush_p99_ms", "ms", p * 1_000.0);
    }
    report.bigger("backfill_docs_per_s", "docs/s", backfill_docs_per_s);
    report.drain("drain_changes_per_s", "changes/s", drain_changes_per_s);
    Ok(report)
}
