//! `--trickle`: what a sparse live stream costs OpenSearch in refreshes and
//! merges (issue #668).
//!
//! After the backfill the mode runs one **shape** after another, each a
//! schedule of single-row commits ([`Root::change`]: one document in one
//! index per commit):
//!
//! - a **gap** per `--trickle-gaps-ms` value (200, 2,000 and 20,000 ms by
//!   default: below, around and above the sink's 10 s `refresh_interval`):
//!   `--trickle-changes` rounds, each one commit to every index's root table,
//!   a gap apart;
//! - **clumps**: 4 commits within 100 ms to the first index's root table,
//!   every 3 s.
//!
//! No search is sent. The latency probe searches every few milliseconds and
//! would keep every shard awake, so this mode never runs it: a shape waits on
//! flusso's own `/status` until every change it committed was captured and no
//! sink has a change in flight, and the counters are read through `_stats`,
//! which is no search either.
//!
//! Around each shape the mode reads flusso's `/metrics` and OpenSearch's
//! counters (`opensearch.rs`). Before each reading it **settles**: the shape
//! drained, `--trickle-settle-ms` slept (12 s by default, past the
//! `refresh_interval`, so the scheduled refresh of the last change belongs to
//! the shape that wrote it), then no merge running, waited for at most
//! [`MERGES_WITHIN`].
//!
//! ```text
//! flusso-bench --scenario reference --scale ci --trickle --out target/bench
//! ```
//!
//! Writes `<scenario>-<scale>-trickle/trickle.json` and `trickle.md`: per
//! shape the [`Headline`] numbers and the attribution table. Not a headline
//! metric: `bench.yml` does not run it and it adds no history series.

use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::attribution::{Attribution, Scrape};
use crate::flusso::Flusso;
use crate::opensearch::{Moved, Snapshot};
use crate::scale::Scale;
use crate::scenario::{Root, Scenario, ScenarioName};
use crate::services;

/// How this mode knows a change landed, written into every report.
const PROBE: &str = "off: no search was sent to the indexes; each shape waited on flusso's \
                     /status (every change captured, no sink with a change in flight) and the \
                     counters were read through _stats";

/// The longest a shape's changes may take to land once committed.
const DRAIN_CAP: Duration = Duration::from_secs(120);

/// The longest a settle waits for OpenSearch's running merges to finish.
const MERGES_WITHIN: Duration = Duration::from_secs(120);

const CLUMP_COMMITS: u64 = 4;
const CLUMP_WITHIN: Duration = Duration::from_millis(100);
const CLUMP_EVERY: Duration = Duration::from_secs(3);

/// What `--trickle` runs with.
#[derive(Debug, Clone)]
pub(crate) struct Options {
    /// One gap shape per value.
    pub(crate) gaps: Vec<Duration>,
    /// Rounds per gap shape: commits to each index's root table.
    pub(crate) changes: u64,
    /// Slept after a shape drained, before its counters are read.
    pub(crate) settle: Duration,
}

/// One schedule of commits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// Every `gap`, one commit to each root.
    Gap(Duration),
    /// Every [`CLUMP_EVERY`], [`CLUMP_COMMITS`] commits to the first root
    /// within [`CLUMP_WITHIN`].
    Clumps,
}

/// One commit of a shape: when, from the shape's start, and to which root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Commit {
    at: Duration,
    root: usize,
}

fn times(duration: Duration, factor: u64) -> Duration {
    duration.saturating_mul(u32::try_from(factor).unwrap_or(u32::MAX))
}

impl Shape {
    fn name(self) -> String {
        match self {
            Self::Gap(gap) => format!("gap {} ms", gap.as_millis()),
            Self::Clumps => format!(
                "clumps of {CLUMP_COMMITS} in {} ms every {} s",
                CLUMP_WITHIN.as_millis(),
                CLUMP_EVERY.as_secs()
            ),
        }
    }

    /// The commits of `changes` rounds over `roots` root tables. A clumped
    /// shape writes about as many changes to its one root as a gap shape
    /// writes to each.
    fn schedule(self, changes: u64, roots: usize) -> Vec<Commit> {
        match self {
            Self::Gap(gap) => (0..changes)
                .flat_map(|round| {
                    (0..roots).map(move |root| Commit {
                        at: times(gap, round),
                        root,
                    })
                })
                .collect(),
            Self::Clumps => (0..changes.div_ceil(CLUMP_COMMITS))
                .flat_map(|clump| {
                    (0..CLUMP_COMMITS).map(move |nth| Commit {
                        at: times(CLUMP_EVERY, clump)
                            + times(CLUMP_WITHIN, nth)
                                / u32::try_from(CLUMP_COMMITS).unwrap_or(u32::MAX),
                        root: 0,
                    })
                })
                .collect(),
        }
    }
}

/// The numbers a shape is read by. `None` where the divisor was zero.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct Headline {
    /// Commits the shape made: one live change each.
    pub(crate) changes: u64,
    /// OpenSearch's `refresh.external_total` per change: forced by flusso
    /// and scheduled by OpenSearch together.
    pub(crate) external_refreshes_per_change: Option<f64>,
    /// flusso's `flusso.sink.refreshes` per change: the forced ones alone.
    pub(crate) flusso_refreshes_per_change: Option<f64>,
    /// `indexing.index_total` per change: above 1 where a change reaches
    /// several documents.
    pub(crate) indexed_documents_per_change: Option<f64>,
    /// `merges.total_docs` over `indexing.index_total`.
    pub(crate) merged_documents_per_indexed_document: Option<f64>,
    /// Refresh plus merge time over indexing time.
    pub(crate) refresh_and_merge_time_per_indexing_time: Option<f64>,
}

fn per(amount: f64, of: f64) -> Option<f64> {
    (of > 0.0).then(|| amount / of)
}

impl Headline {
    /// The headline of a shape of `changes` commits, from what OpenSearch's
    /// counters moved by over it and the refreshes flusso sent.
    pub(crate) fn of(opensearch: &Moved, changes: u64, flusso_refreshes: f64) -> Self {
        let changed = changes as f64;
        let indexed = opensearch.indexed_documents as f64;
        Self {
            changes,
            external_refreshes_per_change: per(opensearch.external_refreshes as f64, changed),
            flusso_refreshes_per_change: per(flusso_refreshes, changed),
            indexed_documents_per_change: per(indexed, changed),
            merged_documents_per_indexed_document: per(opensearch.merged_documents as f64, indexed),
            refresh_and_merge_time_per_indexing_time: per(
                opensearch.refresh_seconds + opensearch.merge_seconds,
                opensearch.indexing_seconds,
            ),
        }
    }

    fn row(&self, shape: &str) -> String {
        let cell = |value: Option<f64>| value.map_or_else(|| "—".to_owned(), |v| format!("{v:.2}"));
        format!(
            "| {shape} | {} | {} | {} | {} | {} | {} |",
            self.changes,
            cell(self.external_refreshes_per_change),
            cell(self.flusso_refreshes_per_change),
            cell(self.indexed_documents_per_change),
            cell(self.merged_documents_per_indexed_document),
            cell(self.refresh_and_merge_time_per_indexing_time)
        )
    }
}

/// One shape as it ran.
#[derive(Debug, Serialize)]
struct ShapeResult {
    shape: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    gap_ms: Option<u64>,
    /// From the first commit to the last.
    write_seconds: f64,
    headline: Headline,
    /// The whole shape, its settle included.
    attribution: Attribution,
}

#[derive(Debug, Serialize)]
struct Backfill {
    seconds: f64,
    documents: u64,
    attribution: Attribution,
}

#[derive(Debug, Serialize)]
struct TrickleReport {
    scenario: String,
    scale: serde_json::Value,
    images: crate::report::Images,
    #[serde(skip_serializing_if = "Option::is_none")]
    pg_round_trip: Option<crate::delay::RoundTrip>,
    probe: &'static str,
    changes_per_index: u64,
    settle_ms: u64,
    backfill: Backfill,
    shapes: Vec<ShapeResult>,
}

impl TrickleReport {
    fn markdown(&self) -> String {
        let scale = self
            .scale
            .get("name")
            .and_then(|name| name.as_str())
            .unwrap_or("unknown");
        let mut out = format!(
            "# Trickle: {}/{scale}\n\nProbe {}.\n\n\
             | shape | changes | external refreshes/change | flusso refreshes/change | indexed docs/change | merged docs/indexed doc | (refresh + merge) / indexing time |\n\
             | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
            self.scenario, self.probe
        );
        for shape in &self.shapes {
            let _ = writeln!(out, "{}", shape.headline.row(&shape.shape));
        }
        let _ = write!(out, "\n{}", self.backfill.attribution.markdown());
        for shape in &self.shapes {
            let _ = write!(out, "\n{}", shape.attribution.markdown());
        }
        out
    }
}

/// flusso and OpenSearch read at one boundary between shapes.
struct Boundary {
    at: Instant,
    scrape: Scrape,
    opensearch: Snapshot,
    captured: u64,
}

/// The run's handles a boundary is read through.
struct Bench<'a> {
    child: Flusso,
    client: reqwest::Client,
    os_url: &'a str,
    indexes: Vec<&'static str>,
    settle: Duration,
}

impl Bench<'_> {
    /// Wait until `expected` changes past `baseline` landed, settle, and
    /// read both sides.
    async fn boundary(&mut self, baseline: u64, expected: u64) -> Result<Boundary> {
        self.child
            .wait_drained(baseline, expected, DRAIN_CAP)
            .await?;
        tokio::time::sleep(self.settle).await;
        let waiting = Instant::now();
        let opensearch = loop {
            let read = Snapshot::read(&self.client, self.os_url, &self.indexes).await?;
            if read.merges_running() == 0 {
                break read;
            }
            if waiting.elapsed() > MERGES_WITHIN {
                tracing::warn!(
                    running = read.merges_running(),
                    "merges still running after {MERGES_WITHIN:?}: counted in the next shape"
                );
                break read;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        };
        Ok(Boundary {
            at: Instant::now(),
            scrape: Scrape::parse(&self.child.metrics().await?),
            opensearch,
            captured: self.child.captured().await?,
        })
    }
}

fn between(phase: &str, before: &Boundary, after: &Boundary) -> Attribution {
    Attribution::between(
        phase,
        &before.scrape,
        &after.scrape,
        after.at.duration_since(before.at).as_secs_f64(),
    )
    .with_opensearch(after.opensearch.since(&before.opensearch))
}

/// Run the mode and write `out/trickle.json` and `out/trickle.md`.
pub(crate) async fn run(
    scenario: &Scenario,
    scale: &Scale,
    bin: &Path,
    out: &Path,
    pg_delay_ms: Option<u64>,
    options: Options,
) -> Result<()> {
    if scenario.name == ScenarioName::SyncStandby {
        bail!("--trickle runs the `reference` or `complex` scenario");
    }
    if options.changes == 0 || options.gaps.is_empty() || options.gaps.iter().any(Duration::is_zero)
    {
        bail!("--trickle takes at least one gap above 0 ms and --trickle-changes at least 1");
    }
    let services = services::start(pg_delay_ms).await?;
    let writer = test_postgres::sql::connect(&services.pg_url)
        .await
        .context("connecting to Postgres")?;
    writer
        .batch_execute(scenario.schema_sql())
        .await
        .context("creating the scenario's tables")?;
    writer
        .batch_execute(&scenario.seed_sql(scale))
        .await
        .context("seeding the scenario")?;
    let roots = scenario.roots(scale);
    let client = reqwest::Client::new();
    let indexes: Vec<&'static str> = roots.iter().map(|root| root.index).collect();
    let empty = Boundary {
        at: Instant::now(),
        scrape: Scrape::default(),
        opensearch: Snapshot::read(&client, &services.os_url, &indexes).await?,
        captured: 0,
    };

    let workdir = tempfile::tempdir()?;
    let mut child = Flusso::spawn(
        bin,
        &scenario.config_path(),
        workdir.path(),
        &services.flusso_pg_url,
        &services.os_url,
        scale.rss_cap_mib,
        &[],
    )
    .await?;
    let seconds = child
        .wait_seeded(empty.at, Duration::from_secs(scale.wall_cap_secs))
        .await?
        .as_secs_f64();
    tracing::info!(seconds = %format!("{seconds:.1}"), "backfilled; settling");
    let mut bench = Bench {
        child,
        client,
        os_url: &services.os_url,
        indexes,
        settle: options.settle,
    };
    let mut before = bench.boundary(0, 0).await?;
    let backfill = Backfill {
        seconds,
        documents: scenario.root_documents(scale),
        attribution: between("backfill", &empty, &before),
    };

    let shapes = options
        .gaps
        .iter()
        .map(|gap| Shape::Gap(*gap))
        .chain([Shape::Clumps]);
    let mut written = vec![0u64; roots.len()];
    let mut results = Vec::new();
    for shape in shapes {
        let name = shape.name();
        let schedule = shape.schedule(options.changes, roots.len());
        tracing::info!(shape = %name, commits = schedule.len(), "trickling");
        let started = tokio::time::Instant::now();
        for commit in &schedule {
            tokio::time::sleep_until(started + commit.at).await;
            commit_one(&writer, &roots, &mut written, commit.root).await?;
        }
        let write_seconds = started.elapsed().as_secs_f64();
        let changes = schedule.len() as u64;
        let after = bench.boundary(before.captured, changes).await?;
        let attribution = between(&name, &before, &after);
        let moved = attribution
            .opensearch
            .as_ref()
            .map(|phase| phase.total)
            .unwrap_or_default();
        results.push(ShapeResult {
            shape: name,
            gap_ms: match shape {
                Shape::Gap(gap) => u64::try_from(gap.as_millis()).ok(),
                Shape::Clumps => None,
            },
            write_seconds,
            headline: Headline::of(&moved, changes, attribution.refreshes_sent()),
            attribution,
        });
        before = after;
    }
    bench.child.stop().await?;

    let report = TrickleReport {
        scenario: scenario.name.as_str().to_owned(),
        scale: serde_json::to_value(scale)?,
        images: services.images(),
        pg_round_trip: services.pg_delay.clone(),
        probe: PROBE,
        changes_per_index: options.changes,
        settle_ms: u64::try_from(options.settle.as_millis()).unwrap_or(u64::MAX),
        backfill,
        shapes: results,
    };
    std::fs::create_dir_all(out)?;
    let json = out.join("trickle.json");
    std::fs::write(&json, serde_json::to_string_pretty(&report)?)
        .with_context(|| format!("writing {}", json.display()))?;
    let markdown = report.markdown();
    let table = out.join("trickle.md");
    std::fs::write(&table, &markdown).with_context(|| format!("writing {}", table.display()))?;
    for line in markdown.lines() {
        tracing::info!("{line}");
    }
    tracing::info!(dir = %out.display(), "report written");
    Ok(())
}

/// Commit the next single-row change to `roots[root]`.
async fn commit_one(
    writer: &test_postgres::sql::tokio_postgres::Client,
    roots: &[Root],
    written: &mut [u64],
    root: usize,
) -> Result<()> {
    let (table, nth) = roots
        .get(root)
        .zip(written.get_mut(root))
        .with_context(|| format!("no root {root}"))?;
    let sql = table.change(*nth);
    *nth += 1;
    let rows = writer
        .execute(sql.as_str(), &[])
        .await
        .with_context(|| format!("committing `{sql}`"))?;
    if rows != 1 {
        bail!("`{sql}` changed {rows} rows, not 1");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn millis(schedule: &[Commit]) -> Vec<(u128, usize)> {
        schedule
            .iter()
            .map(|commit| (commit.at.as_millis(), commit.root))
            .collect()
    }

    #[test]
    fn a_gap_commits_to_every_root_once_per_round() {
        let schedule = Shape::Gap(Duration::from_millis(200)).schedule(3, 2);
        assert_eq!(
            millis(&schedule),
            [(0, 0), (0, 1), (200, 0), (200, 1), (400, 0), (400, 1)]
        );
    }

    #[test]
    fn clumps_are_four_commits_within_100_ms_to_one_root_every_three_seconds() {
        let schedule = Shape::Clumps.schedule(6, 3);
        assert_eq!(
            millis(&schedule),
            [
                (0, 0),
                (25, 0),
                (50, 0),
                (75, 0),
                (3_000, 0),
                (3_025, 0),
                (3_050, 0),
                (3_075, 0),
            ],
            "six changes round up to two whole clumps"
        );
    }

    fn moved() -> Moved {
        Moved {
            external_refreshes: 30,
            refreshes: 36,
            refresh_seconds: 1.5,
            merged_documents: 160,
            merge_seconds: 2.5,
            indexed_documents: 40,
            indexing_seconds: 0.8,
            ..Moved::default()
        }
    }

    #[test]
    fn the_headline_is_each_counter_over_its_divisor() {
        let headline = Headline::of(&moved(), 20, 18.0);
        assert_eq!(
            headline,
            Headline {
                changes: 20,
                external_refreshes_per_change: Some(1.5),
                flusso_refreshes_per_change: Some(0.9),
                indexed_documents_per_change: Some(2.0),
                merged_documents_per_indexed_document: Some(4.0),
                refresh_and_merge_time_per_indexing_time: Some(5.0),
            }
        );
        assert_eq!(
            headline.row("gap 200 ms"),
            "| gap 200 ms | 20 | 1.50 | 0.90 | 2.00 | 4.00 | 5.00 |"
        );
    }

    #[test]
    fn a_ratio_over_nothing_is_absent_not_infinite() {
        let nothing_indexed = Moved {
            external_refreshes: 3,
            refresh_seconds: 0.2,
            ..Moved::default()
        };
        let headline = Headline::of(&nothing_indexed, 4, 0.0);
        assert_eq!(headline.external_refreshes_per_change, Some(0.75));
        assert_eq!(headline.flusso_refreshes_per_change, Some(0.0));
        assert_eq!(headline.merged_documents_per_indexed_document, None);
        assert_eq!(headline.refresh_and_merge_time_per_indexing_time, None);
        assert_eq!(
            headline.row("clumps"),
            "| clumps | 4 | 0.75 | 0.00 | 0.00 | — | — |"
        );
        assert_eq!(
            Headline::of(&moved(), 0, 0.0).external_refreshes_per_change,
            None
        );
    }

    #[test]
    fn the_report_says_the_probe_was_off_and_lists_every_shape() {
        let shape = |name: &str, changes| {
            let attribution =
                Attribution::between(name, &Scrape::default(), &Scrape::default(), 1.0);
            ShapeResult {
                shape: name.to_owned(),
                gap_ms: None,
                write_seconds: 1.0,
                headline: Headline::of(&moved(), changes, 18.0),
                attribution,
            }
        };
        let report = TrickleReport {
            scenario: "reference".to_owned(),
            scale: serde_json::json!({ "name": "ci" }),
            images: crate::report::Images {
                postgres: "postgres".to_owned(),
                opensearch: "opensearch".to_owned(),
                pg_delay_ms: None,
            },
            pg_round_trip: None,
            probe: PROBE,
            changes_per_index: 20,
            settle_ms: 12_000,
            backfill: Backfill {
                seconds: 3.0,
                documents: 100,
                attribution: Attribution::between(
                    "backfill",
                    &Scrape::default(),
                    &Scrape::default(),
                    3.0,
                ),
            },
            shapes: vec![shape("gap 200 ms", 20), shape("gap 2000 ms", 40)],
        };
        let markdown = report.markdown();
        assert!(
            markdown.starts_with("# Trickle: reference/ci\n"),
            "{markdown}"
        );
        assert!(markdown.contains("no search was sent to the indexes"));
        let first = markdown
            .find("| gap 200 ms | 20 | 1.50 | 0.90 | 2.00 | 4.00 | 5.00 |")
            .unwrap();
        let second = markdown
            .find("| gap 2000 ms | 40 | 0.75 | 0.45 | 1.00 | 4.00 | 5.00 |")
            .unwrap();
        assert!(first < second, "{markdown}");
        assert!(markdown.contains("**backfill** (3.00 s wall)"));
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["probe"], serde_json::json!(PROBE));
        assert_eq!(
            json["shapes"][0]["headline"]["external_refreshes_per_change"],
            serde_json::json!(1.5)
        );
    }
}
