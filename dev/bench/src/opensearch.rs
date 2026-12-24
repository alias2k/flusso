//! What a phase cost OpenSearch, read from its own counters (issue #668).
//!
//! flusso's `flusso.sink.refreshes` counts the refreshes flusso asked for.
//! It cannot see the refreshes OpenSearch schedules by itself, nor the merges
//! either kind causes. So at each phase boundary the harness reads
//! `GET /<index>/_stats/refresh,merge,indexing,segments` for each of the
//! scenario's indexes (by its alias; `_all.total`, so every shard copy
//! counts) and reports what moved in between:
//!
//! ```text
//! | opensearch | index | external refreshes | refreshes | refresh s | merges | merged docs | merge s | indexed docs | indexing s | segments |
//! | | orders | 12 | 14 | 0.310 | 1 | 40 | 0.052 | 20 | 0.480 | 7 (+3) |
//! ```
//!
//! `external refreshes` is `refresh.external_total`: the refreshes that made
//! documents searchable, flusso's forced ones and OpenSearch's scheduled ones
//! together. `refreshes` (`refresh.total`) also counts internal ones. A stats
//! request is no search: it wakes no idle shard and refreshes nothing.
//!
//! Counters move when the work completes. A merge still running at a
//! boundary lands in the next phase; [`Counters::merges_running`] says
//! whether one was.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Context, Result};
use serde::Serialize;

/// The stats groups one request asks for.
const GROUPS: &str = "refresh,merge,indexing,segments";

/// One index's counters at one moment, summed over its shard copies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Counters {
    /// `refresh.external_total`.
    pub(crate) external_refreshes: u64,
    /// `refresh.total`.
    pub(crate) refreshes: u64,
    /// `refresh.total_time_in_millis`.
    pub(crate) refresh_millis: u64,
    /// `merges.total`.
    pub(crate) merges: u64,
    /// `merges.total_docs`.
    pub(crate) merged_documents: u64,
    /// `merges.total_time_in_millis`.
    pub(crate) merge_millis: u64,
    /// `merges.current`: merges running right now, not a running total.
    pub(crate) merges_running: u64,
    /// `indexing.index_total`.
    pub(crate) indexed_documents: u64,
    /// `indexing.index_time_in_millis`.
    pub(crate) indexing_millis: u64,
    /// `segments.count`: segments right now, not a running total.
    pub(crate) segments: u64,
}

impl Counters {
    /// Read an index's `_stats` answer. A counter the answer lacks is an
    /// error naming it, so a renamed field never reads as zero.
    pub(crate) fn parse(stats: &serde_json::Value) -> Result<Self> {
        let total = stats
            .pointer("/_all/total")
            .context("the stats answer has no `_all.total`")?;
        let counter = |group: &str, field: &str| {
            total
                .get(group)
                .and_then(|group| group.get(field))
                .and_then(serde_json::Value::as_u64)
                .with_context(|| format!("the stats answer has no `{group}.{field}`"))
        };
        Ok(Self {
            external_refreshes: counter("refresh", "external_total")?,
            refreshes: counter("refresh", "total")?,
            refresh_millis: counter("refresh", "total_time_in_millis")?,
            merges: counter("merges", "total")?,
            merged_documents: counter("merges", "total_docs")?,
            merge_millis: counter("merges", "total_time_in_millis")?,
            merges_running: counter("merges", "current")?,
            indexed_documents: counter("indexing", "index_total")?,
            indexing_millis: counter("indexing", "index_time_in_millis")?,
            segments: counter("segments", "count")?,
        })
    }
}

/// Every scenario index's counters at one moment, by logical index name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Snapshot(pub(crate) BTreeMap<String, Counters>);

impl Snapshot {
    /// Read the counters of `indexes`, one request each. An index that does
    /// not exist yet (before the backfill created it) reads as zeros.
    pub(crate) async fn read(
        client: &reqwest::Client,
        os_url: &str,
        indexes: &[&str],
    ) -> Result<Self> {
        let mut counters = BTreeMap::new();
        for index in indexes {
            let url = format!("{os_url}/{index}/_stats/{GROUPS}");
            let response = client
                .get(&url)
                .send()
                .await
                .with_context(|| format!("reading {url}"))?;
            let read = if response.status() == reqwest::StatusCode::NOT_FOUND {
                Counters::default()
            } else {
                let stats: serde_json::Value = response
                    .error_for_status()
                    .with_context(|| format!("reading {url}"))?
                    .json()
                    .await
                    .with_context(|| format!("reading {url}"))?;
                Counters::parse(&stats).with_context(|| format!("reading {url}"))?
            };
            counters.insert((*index).to_owned(), read);
        }
        Ok(Self(counters))
    }

    /// Merges running right now, over every index.
    pub(crate) fn merges_running(&self) -> u64 {
        self.0.values().map(|index| index.merges_running).sum()
    }

    /// What moved since `before`, per index and in all.
    pub(crate) fn since(&self, before: &Self) -> Phase {
        let indexes: BTreeMap<String, Moved> = self
            .0
            .iter()
            .map(|(index, now)| {
                let then = before.0.get(index).copied().unwrap_or_default();
                (index.clone(), Moved::between(&then, now))
            })
            .collect();
        let total = indexes
            .values()
            .fold(Moved::default(), |sum, index| sum.plus(index));
        Phase { indexes, total }
    }
}

/// What one index's counters moved by over a phase.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub(crate) struct Moved {
    pub(crate) external_refreshes: i64,
    pub(crate) refreshes: i64,
    pub(crate) refresh_seconds: f64,
    pub(crate) merges: i64,
    pub(crate) merged_documents: i64,
    pub(crate) merge_seconds: f64,
    pub(crate) indexed_documents: i64,
    pub(crate) indexing_seconds: f64,
    /// Segments at the end of the phase.
    pub(crate) segments: u64,
    /// How many more (or fewer, after a merge) than at its start.
    pub(crate) segments_change: i64,
    /// Merges still running at the end of the phase: their documents and
    /// time are counted when they complete.
    pub(crate) merges_running: u64,
}

/// `now - then`, below zero when a counter went down (an index made anew).
fn moved(then: u64, now: u64) -> i64 {
    let signed = |count: u64| i64::try_from(count).unwrap_or(i64::MAX);
    signed(now) - signed(then)
}

fn seconds(millis: i64) -> f64 {
    millis as f64 / 1_000.0
}

impl Moved {
    fn between(then: &Counters, now: &Counters) -> Self {
        Self {
            external_refreshes: moved(then.external_refreshes, now.external_refreshes),
            refreshes: moved(then.refreshes, now.refreshes),
            refresh_seconds: seconds(moved(then.refresh_millis, now.refresh_millis)),
            merges: moved(then.merges, now.merges),
            merged_documents: moved(then.merged_documents, now.merged_documents),
            merge_seconds: seconds(moved(then.merge_millis, now.merge_millis)),
            indexed_documents: moved(then.indexed_documents, now.indexed_documents),
            indexing_seconds: seconds(moved(then.indexing_millis, now.indexing_millis)),
            segments: now.segments,
            segments_change: moved(then.segments, now.segments),
            merges_running: now.merges_running,
        }
    }

    fn plus(&self, other: &Self) -> Self {
        Self {
            external_refreshes: self.external_refreshes + other.external_refreshes,
            refreshes: self.refreshes + other.refreshes,
            refresh_seconds: self.refresh_seconds + other.refresh_seconds,
            merges: self.merges + other.merges,
            merged_documents: self.merged_documents + other.merged_documents,
            merge_seconds: self.merge_seconds + other.merge_seconds,
            indexed_documents: self.indexed_documents + other.indexed_documents,
            indexing_seconds: self.indexing_seconds + other.indexing_seconds,
            segments: self.segments + other.segments,
            segments_change: self.segments_change + other.segments_change,
            merges_running: self.merges_running + other.merges_running,
        }
    }

    fn row(&self, index: &str) -> String {
        format!(
            "| | {index} | {} | {} | {:.3} | {} | {} | {:.3} | {} | {:.3} | {} ({:+}) |",
            self.external_refreshes,
            self.refreshes,
            self.refresh_seconds,
            self.merges,
            self.merged_documents,
            self.merge_seconds,
            self.indexed_documents,
            self.indexing_seconds,
            self.segments,
            self.segments_change
        )
    }
}

/// What a phase cost OpenSearch: each index, and all of them together.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub(crate) struct Phase {
    pub(crate) indexes: BTreeMap<String, Moved>,
    pub(crate) total: Moved,
}

impl Phase {
    /// The phase's table: a row per index, then `all` when there are several.
    pub(crate) fn markdown(&self) -> String {
        let mut out = String::from(
            "| opensearch | index | external refreshes | refreshes | refresh s | merges | merged docs | merge s | indexed docs | indexing s | segments |\n\
             | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
        );
        for (index, moved) in &self.indexes {
            let _ = writeln!(out, "{}", moved.row(index));
        }
        if self.indexes.len() > 1 {
            let _ = writeln!(out, "{}", self.total.row("all"));
        }
        if self.total.merges_running > 0 {
            let _ = writeln!(
                out,
                "\n{} merge(s) still running at the end: counted when they complete.",
                self.total.merges_running
            );
        }
        out
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The shape OpenSearch 2 answers `_stats/refresh,merge,indexing,segments`
    /// with, fields this module does not read included.
    fn answer(
        external: u64,
        refreshes: u64,
        merged: u64,
        indexed: u64,
        segments: u64,
    ) -> serde_json::Value {
        let groups = json!({
            "indexing": {
                "index_total": indexed,
                "index_time_in_millis": indexed * 2,
                "index_current": 0,
                "delete_total": 0,
            },
            "merges": {
                "current": 1,
                "current_docs": 0,
                "total": merged / 10,
                "total_time_in_millis": merged * 3,
                "total_docs": merged,
                "total_size_in_bytes": 0,
            },
            "refresh": {
                "total": refreshes,
                "total_time_in_millis": refreshes * 5,
                "external_total": external,
                "external_total_time_in_millis": external * 4,
                "listeners": 0,
            },
            "segments": { "count": segments, "memory_in_bytes": 0 },
        });
        json!({
            "_shards": { "total": 2, "successful": 1, "failed": 0 },
            "_all": { "primaries": groups, "total": groups },
            "indices": {},
        })
    }

    fn snapshot(indexes: &[(&str, serde_json::Value)]) -> Snapshot {
        Snapshot(
            indexes
                .iter()
                .map(|(index, stats)| ((*index).to_owned(), Counters::parse(stats).unwrap()))
                .collect(),
        )
    }

    #[test]
    fn the_counters_are_read_from_the_stats_of_every_shard_copy() {
        let counters = Counters::parse(&answer(7, 9, 40, 20, 3)).unwrap();
        assert_eq!(
            counters,
            Counters {
                external_refreshes: 7,
                refreshes: 9,
                refresh_millis: 45,
                merges: 4,
                merged_documents: 40,
                merge_millis: 120,
                merges_running: 1,
                indexed_documents: 20,
                indexing_millis: 40,
                segments: 3,
            }
        );
    }

    #[test]
    fn a_counter_the_answer_lacks_is_named_not_read_as_zero() {
        let mut stats = answer(7, 9, 40, 20, 3);
        stats["_all"]["total"]["refresh"]
            .as_object_mut()
            .unwrap()
            .remove("external_total");
        let error = Counters::parse(&stats).unwrap_err();
        assert!(
            format!("{error:#}").contains("refresh.external_total"),
            "{error:#}"
        );
    }

    #[test]
    fn a_phase_is_what_each_index_moved_by_and_their_sum() {
        let before = snapshot(&[
            ("orders", answer(10, 12, 100, 50, 6)),
            ("users", answer(4, 4, 0, 10, 2)),
        ]);
        let after = snapshot(&[
            ("orders", answer(22, 26, 140, 70, 4)),
            ("users", answer(5, 6, 0, 11, 3)),
        ]);
        let phase = after.since(&before);
        let orders = phase.indexes["orders"];
        assert_eq!(
            (
                orders.external_refreshes,
                orders.refreshes,
                orders.merges,
                orders.merged_documents,
                orders.indexed_documents,
                orders.segments,
                orders.segments_change,
            ),
            (12, 14, 4, 40, 20, 4, -2),
            "counters by their difference; segments as they are, and how they changed"
        );
        assert!((orders.refresh_seconds - 0.070).abs() < 1e-9);
        assert!((orders.merge_seconds - 0.120).abs() < 1e-9);
        assert!((orders.indexing_seconds - 0.040).abs() < 1e-9);
        assert_eq!(
            (
                phase.total.external_refreshes,
                phase.total.refreshes,
                phase.total.merged_documents,
                phase.total.indexed_documents,
                phase.total.segments,
                phase.total.segments_change,
            ),
            (13, 16, 40, 21, 7, -1)
        );
        assert!((phase.total.refresh_seconds - 0.080).abs() < 1e-9);
    }

    #[test]
    fn an_index_that_did_not_exist_before_counts_from_zero() {
        let after = snapshot(&[("users", answer(3, 5, 0, 10, 2))]);
        let phase = after.since(&Snapshot::default());
        assert_eq!(phase.indexes["users"].external_refreshes, 3);
        assert_eq!(phase.indexes["users"].segments_change, 2);
        assert_eq!(phase.total, phase.indexes["users"]);
    }

    #[test]
    fn a_counter_that_went_down_is_a_negative_move_not_a_panic() {
        let before = snapshot(&[("users", answer(30, 50, 100, 80, 9))]);
        let after = snapshot(&[("users", answer(3, 5, 0, 10, 2))]);
        assert_eq!(after.since(&before).indexes["users"].indexed_documents, -70);
    }

    #[test]
    fn the_table_has_a_row_per_index_and_one_for_all_of_several() {
        let before = snapshot(&[
            ("orders", answer(10, 12, 100, 50, 6)),
            ("users", answer(4, 4, 0, 10, 2)),
        ]);
        let after = snapshot(&[
            ("orders", answer(22, 26, 140, 70, 4)),
            ("users", answer(5, 6, 0, 11, 3)),
        ]);
        let table = after.since(&before).markdown();
        assert!(
            table.contains("| | orders | 12 | 14 | 0.070 | 4 | 40 | 0.120 | 20 | 0.040 | 4 (-2) |"),
            "{table}"
        );
        assert!(
            table.contains("| | users | 1 | 2 | 0.010 | 0 | 0 | 0.000 | 1 | 0.002 | 3 (+1) |"),
            "{table}"
        );
        assert!(
            table.contains("| | all | 13 | 16 | 0.080 | 4 | 40 | 0.120 | 21 | 0.042 | 7 (-1) |"),
            "{table}"
        );
        assert!(table.contains("2 merge(s) still running"), "{table}");

        let one = snapshot(&[("users", answer(5, 6, 0, 11, 3))])
            .since(&Snapshot::default())
            .markdown();
        assert!(!one.contains("| all |"), "one index needs no sum:\n{one}");
    }
}
