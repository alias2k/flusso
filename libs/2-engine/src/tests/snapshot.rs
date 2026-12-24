//! A snapshot of several related indexes (issue #385): each key a page reads
//! is its own document of the index walked. Nothing is resolved and every
//! document is built once, however the indexes read each other. The walk
//! reads each index's keys in pages, each following the last key read
//! (issue #386 stage 3).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use kernel::{
    ColumnName, ContentHash, Envelope, GenericValue, IndexMapping, IndexName, SinkName, TableName,
};
use sink::{Sink, WriteReport};
use source::cdc::{ChangeCapture, ChangeEvent, Continuity, LiveChange};
use source::document::{Document, DocumentBuilder, DocumentId, KeyPage, KeyScope};
use source::{RowImage, RowKey};
use stream::{LaneItem, LaneKey, Request, Stream, Ticket};
use stream_channel::ChannelStream;

use super::sink_name;
use crate::{BatchPolicy, IngestEngine, KEY_PAGE, SinkControl, SinkEngine};

fn index(name: &str) -> IndexName {
    IndexName::try_new(name).unwrap()
}

fn table(name: &str) -> TableName {
    TableName::try_new(name).unwrap()
}

fn row(table_name: &str, id: i64) -> ChangeEvent {
    ChangeEvent::Upsert {
        table: table(table_name),
        key: RowKey(vec![(
            ColumnName::try_new("id").unwrap(),
            GenericValue::BigInt(id),
        )]),
        before: None,
        after: None,
    }
}

fn id_of(key: &RowKey) -> i64 {
    match key.0.first() {
        Some((_, GenericValue::BigInt(id))) => *id,
        _ => panic!("not an integer key: {key:?}"),
    }
}

fn doc(index_name: &str, id: i64) -> DocumentId {
    DocumentId {
        index: index(index_name),
        key: RowKey(vec![(
            ColumnName::try_new("id").unwrap(),
            GenericValue::BigInt(id),
        )]),
    }
}

/// Three users (1..=3), each with orders `10u + 1` and `10u + 2`.
fn rows() -> Vec<ChangeEvent> {
    let mut rows = Vec::new();
    for user in 1..=3 {
        rows.push(row("users", user));
        rows.push(row("orders", 10 * user + 1));
        rows.push(row("orders", 10 * user + 2));
    }
    rows
}

/// A source with a live stream that never yields.
#[derive(Debug)]
struct QuietSource;

#[async_trait]
impl ChangeCapture for QuietSource {
    async fn continuity(&self) -> source::Result<Continuity> {
        Ok(Continuity::Resumed)
    }

    async fn prepare(&self) -> source::Result<()> {
        Ok(())
    }

    async fn live(&self) -> source::Result<BoxStream<'static, source::Result<LiveChange>>> {
        Ok(Box::pin(futures::stream::pending()))
    }

    fn confirm(&self, _: source::cdc::Landed) {}
}

/// Three indexes over two related tables:
///
/// - `users` (root `users`) embeds its orders,
/// - `accounts` (root `users`, a second index on the same table),
/// - `orders` (root `orders`) embeds its user.
///
/// `resolve` answers as a source must for a live change: a user row reaches
/// its own `users`/`accounts` documents and its orders' `orders` documents, an
/// order row its own document and its user's `users` document. `keys` pages
/// the rows of each index's root table, recording every page asked for.
#[derive(Debug, Default)]
struct RelatedDocuments {
    rows: Mutex<Vec<ChangeEvent>>,
    /// Users added past the greatest key after every page read: a writer
    /// outrunning the walk.
    grow: usize,
    resolved: Mutex<usize>,
    built: Mutex<Vec<DocumentId>>,
    pages: Mutex<Vec<(String, Option<i64>)>>,
    /// Marks this source refuses to resume after.
    refuses: Mutex<BTreeSet<String>>,
    /// Whether this source can't tell how two keys compare.
    unordered: bool,
    /// Only every n-th row is a document, the others left out of the pages.
    keep_every: Option<i64>,
    /// The scope each page was asked with.
    scopes: Mutex<Vec<KeyScope>>,
}

impl RelatedDocuments {
    /// Every key of `index_name`'s root table now, in walk order.
    fn root_keys(&self, index_name: &IndexName) -> Vec<RowKey> {
        let root = match index_name.as_ref() {
            "users" | "accounts" => "users",
            other => other,
        };
        self.rows
            .lock()
            .unwrap()
            .iter()
            .filter(|row| row.table().as_ref() == root)
            .map(|row| row.key().clone())
            .collect()
    }

    fn new(rows: Vec<ChangeEvent>) -> Self {
        Self {
            rows: Mutex::new(rows),
            ..Self::default()
        }
    }

    /// The indexes walked, in order: each first page's index.
    fn walks(&self) -> Vec<String> {
        self.pages
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, after)| after.is_none())
            .map(|(index, _)| index.clone())
            .collect()
    }

    fn build_counts(&self) -> HashMap<DocumentId, usize> {
        let mut counts = HashMap::new();
        for id in self.built.lock().unwrap().iter() {
            *counts.entry(id.clone()).or_insert(0) += 1;
        }
        counts
    }
}

#[async_trait]
impl DocumentBuilder for RelatedDocuments {
    async fn resolve(
        &self,
        table_name: &TableName,
        key: &RowKey,
        _before: Option<&RowImage>,
        _after: Option<&RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        *self.resolved.lock().unwrap() += 1;
        let id = id_of(key);
        Ok(match table_name.as_ref() {
            "users" => vec![
                doc("users", id),
                doc("accounts", id),
                doc("orders", 10 * id + 1),
                doc("orders", 10 * id + 2),
            ],
            "orders" => vec![doc("orders", id), doc("users", id / 10)],
            _ => Vec::new(),
        })
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        self.built.lock().unwrap().push(id.clone());
        Ok(Document::Upsert {
            id: id.clone(),
            body: GenericValue::Map(BTreeMap::new()),
        })
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        ["users", "accounts", "orders"]
            .into_iter()
            .map(index)
            .collect()
    }

    async fn last_key(&self, index_name: &IndexName) -> source::Result<Option<RowKey>> {
        Ok(self.root_keys(index_name).last().cloned())
    }

    async fn keys(
        &self,
        index_name: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        scope: KeyScope,
    ) -> source::Result<KeyPage> {
        self.pages
            .lock()
            .unwrap()
            .push((index_name.to_string(), after.map(id_of)));
        self.scopes.lock().unwrap().push(scope);
        // By value, as a source pages: a key that is gone still bounds.
        let (after, through) = (after.map(id_of), id_of(through));
        let read: Vec<RowKey> = self
            .root_keys(index_name)
            .into_iter()
            .filter(|key| after.is_none_or(|after| id_of(key) > after) && id_of(key) <= through)
            .take(limit)
            .collect();
        let mut rows = self.rows.lock().unwrap();
        let next = rows
            .iter()
            .filter(|row| row.table().as_ref() == "users")
            .map(|row| id_of(row.key()))
            .max()
            .unwrap_or(0);
        for user in 1..=i64::try_from(self.grow).unwrap() {
            rows.push(row("users", next + user));
        }
        // A page reads `limit` rows and hands over the ones that are
        // documents: fewer than `limit`, even none, with more to read.
        let mut page = KeyPage::of(read, limit);
        if let Some(every) = self.keep_every {
            page.keys.retain(|key| id_of(key) % every == 0);
        }
        Ok(page)
    }

    async fn walk_mark(&self, _: &IndexName, key: &RowKey) -> source::Result<Option<String>> {
        Ok(Some(id_of(key).to_string()))
    }

    async fn resume_after(&self, _: &IndexName, mark: &str) -> source::Result<Option<RowKey>> {
        if self.refuses.lock().unwrap().contains(mark) {
            return Ok(None);
        }
        Ok(mark.parse().ok().map(|id| row("users", id).key().clone()))
    }

    async fn compare_keys(
        &self,
        _: &IndexName,
        a: &RowKey,
        b: &RowKey,
    ) -> source::Result<Option<std::cmp::Ordering>> {
        Ok((!self.unordered).then(|| id_of(a).cmp(&id_of(b))))
    }
}

/// Records every applied envelope; seeded for exactly the indexes it is
/// given.
#[derive(Debug, Default)]
struct IndexSink {
    applied: Mutex<Vec<String>>,
    seeded: Mutex<BTreeSet<String>>,
    /// Where each index's last backfill durably got, by index.
    walked: Mutex<BTreeMap<String, String>>,
    /// Whether each index's target is created, empty, the first time it is
    /// ensured; else the sink never says what its targets hold.
    creates: bool,
    created: Mutex<BTreeSet<String>>,
}

impl IndexSink {
    fn seeded(indexes: &[&str]) -> Self {
        Self {
            seeded: Mutex::new(indexes.iter().map(|i| (*i).to_owned()).collect()),
            ..Self::default()
        }
    }

    /// Seeded for `seeded`, and resuming `users` after `point`.
    fn resuming(seeded: &[&str], point: i64) -> Self {
        let sink = Self::seeded(seeded);
        sink.walked
            .lock()
            .unwrap()
            .insert("users".to_owned(), point.to_string());
        sink
    }

    /// The users it was sent, in order.
    fn users(&self) -> Vec<i64> {
        self.applied
            .lock()
            .unwrap()
            .iter()
            .filter_map(|applied| applied.strip_prefix("users ")?.parse().ok())
            .collect()
    }
}

#[async_trait]
impl Sink for IndexSink {
    async fn ensure_index(&self, mapping: &IndexMapping) -> sink::Result<sink::Ensured> {
        let first = self
            .created
            .lock()
            .unwrap()
            .insert(mapping.index.to_string());
        Ok(if self.creates && first {
            sink::Ensured::created(None)
        } else {
            sink::Ensured::existing(None)
        })
    }

    async fn write(&self, envelopes: &[Envelope], _caught_up: bool) -> sink::Result<WriteReport> {
        for envelope in envelopes {
            self.applied.lock().unwrap().push(format!(
                "{} {}",
                envelope.index.as_ref(),
                envelope.id
            ));
        }
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, index: &IndexName) -> sink::Result<bool> {
        Ok(self.seeded.lock().unwrap().contains(index.as_ref()))
    }

    async fn seeding(&self, index: &IndexName) -> sink::Result<sink::Seeding> {
        Ok(if self.seeded.lock().unwrap().contains(index.as_ref()) {
            sink::Seeding::Seeded
        } else {
            sink::Seeding::Unseeded {
                walked: self.walked.lock().unwrap().get(index.as_ref()).cloned(),
            }
        })
    }

    async fn mark_seeded(&self, index: &IndexName) -> sink::Result<()> {
        self.seeded
            .lock()
            .unwrap()
            .insert(index.as_ref().to_owned());
        Ok(())
    }
}

fn mappings() -> Vec<IndexMapping> {
    ["users", "accounts", "orders"]
        .into_iter()
        .map(|name| IndexMapping {
            index: index(name),
            hash: ContentHash::new(1),
            fields: Vec::new(),
        })
        .collect()
}

/// Stage every sink, run the ingest engine and the sink engines until every
/// sink has marked all three indexes seeded, then stop.
async fn backfill(
    documents: &Arc<RelatedDocuments>,
    sinks: &[(SinkName, Arc<IndexSink>)],
    max_changes: usize,
) {
    let names: Vec<SinkName> = sinks.iter().map(|(name, _)| name.clone()).collect();
    let indexes: Vec<IndexName> = mappings().into_iter().map(|m| m.index).collect();
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), names.clone()));
    let progress = Arc::new(crate::Progress::of(indexes, names.clone()));
    let mut tasks = Vec::new();
    let mut controls = Vec::new();
    for (name, sink) in sinks {
        let engine = SinkEngine::new(
            name.clone(),
            Arc::clone(sink) as Arc<dyn Sink>,
            Arc::clone(&stream) as Arc<dyn Stream>,
            mappings(),
            Arc::clone(&progress),
        );
        engine.stage(Continuity::Resumed).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<SinkControl>(1);
        controls.push(tx);
        tasks.push(tokio::spawn(async move { engine.run(&mut rx).await }));
    }
    let ingest = IngestEngine::new(
        Arc::new(QuietSource) as Arc<dyn ChangeCapture>,
        Arc::clone(documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        names,
        Arc::clone(&progress),
    )
    .with_budget(std::sync::Arc::new(crate::Budget::new(usize::MAX / 4)))
    .with_batch(BatchPolicy {
        max_changes,
        max_delay: Duration::from_millis(10),
    });
    tasks.push(tokio::spawn(async move { ingest.run().await }));
    super::wait_for(|| {
        sinks
            .iter()
            .all(|(_, sink)| sink.seeded.lock().unwrap().len() == 3)
    })
    .await;
    for task in tasks {
        task.abort();
    }
    drop(controls);
}

fn sorted(mut applied: Vec<String>) -> Vec<String> {
    applied.sort();
    applied
}

/// Every document of the three indexes, as a sink records it.
fn every_document() -> Vec<String> {
    let mut all = Vec::new();
    for user in 1..=3 {
        all.push(format!("users {user}"));
        all.push(format!("accounts {user}"));
        all.push(format!("orders {}", 10 * user + 1));
        all.push(format!("orders {}", 10 * user + 2));
    }
    all.sort();
    all
}

#[tokio::test]
async fn a_backfill_of_related_indexes_builds_each_document_once() {
    for max_changes in [1, 2, 256] {
        let documents = Arc::new(RelatedDocuments::new(rows()));
        let sinks = [
            (sink_name("a"), Arc::new(IndexSink::default())),
            (sink_name("b"), Arc::new(IndexSink::default())),
        ];
        backfill(&documents, &sinks, max_changes).await;

        let counts = documents.build_counts();
        assert_eq!(counts.len(), 12, "{counts:?}");
        assert!(
            counts.values().all(|n| *n == 1),
            "every document built once (batches of {max_changes}): {counts:?}"
        );
        for (name, sink) in &sinks {
            assert_eq!(
                sorted(sink.applied.lock().unwrap().clone()),
                every_document(),
                "lane {name} gets each document once (batches of {max_changes})"
            );
        }
        assert_eq!(
            *documents.resolved.lock().unwrap(),
            0,
            "a paged key is its own document; nothing is resolved (batches of {max_changes})"
        );
    }
}

#[tokio::test]
async fn a_backfill_beside_seeded_related_indexes_writes_them_nothing() {
    let documents = Arc::new(RelatedDocuments::new(rows()));
    let sinks = [(
        sink_name("a"),
        Arc::new(IndexSink::seeded(&["users", "accounts"])),
    )];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(documents.walks(), ["orders"]);
    let expected: Vec<String> = every_document()
        .into_iter()
        .filter(|doc| doc.starts_with("orders "))
        .collect();
    assert_eq!(sorted(sinks[0].1.applied.lock().unwrap().clone()), expected);
    assert_eq!(*documents.resolved.lock().unwrap(), 0);
}

#[tokio::test]
async fn a_backfill_of_one_of_two_indexes_on_a_table_builds_only_that_one() {
    let documents = Arc::new(RelatedDocuments::new(rows()));
    let sinks = [(
        sink_name("a"),
        Arc::new(IndexSink::seeded(&["users", "orders"])),
    )];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(
        sorted(sinks[0].1.applied.lock().unwrap().clone()),
        vec!["accounts 1", "accounts 2", "accounts 3"]
    );
}

/// Users `1..=n`, no orders.
fn users(n: i64) -> Vec<ChangeEvent> {
    (1..=n).map(|user| row("users", user)).collect()
}

#[tokio::test]
async fn each_page_follows_the_last_key_the_walk_read() {
    let total = i64::try_from(2 * KEY_PAGE + 100).unwrap();
    let page = i64::try_from(KEY_PAGE).unwrap();
    let documents = Arc::new(RelatedDocuments::new(users(total)));
    let sinks = [(
        sink_name("a"),
        Arc::new(IndexSink::seeded(&["accounts", "orders"])),
    )];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(
        *documents.pages.lock().unwrap(),
        [
            ("users".to_owned(), None),
            ("users".to_owned(), Some(page)),
            ("users".to_owned(), Some(2 * page)),
        ],
        "a page shorter than the limit ends the walk"
    );
    let applied = sinks[0].1.applied.lock().unwrap().clone();
    assert_eq!(applied.len(), 2 * KEY_PAGE + 100);
    let expected: Vec<String> = (1..=total).map(|user| format!("users {user}")).collect();
    assert_eq!(sorted(applied), sorted(expected));
}

#[tokio::test]
async fn a_walk_ending_on_a_full_page_reads_one_empty_page_then_ends() {
    let page = i64::try_from(KEY_PAGE).unwrap();
    let documents = Arc::new(RelatedDocuments::new(users(page)));
    let sinks = [(
        sink_name("a"),
        Arc::new(IndexSink::seeded(&["accounts", "orders"])),
    )];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(
        *documents.pages.lock().unwrap(),
        [("users".to_owned(), None), ("users".to_owned(), Some(page))]
    );
    assert_eq!(sinks[0].1.applied.lock().unwrap().len(), KEY_PAGE);
}

#[tokio::test]
async fn indexes_are_walked_one_after_another_each_from_its_start() {
    let documents = Arc::new(RelatedDocuments::new(rows()));
    let sinks = [(sink_name("a"), Arc::new(IndexSink::default()))];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(
        *documents.pages.lock().unwrap(),
        [
            ("accounts".to_owned(), None),
            ("orders".to_owned(), None),
            ("users".to_owned(), None),
        ]
    );
}

#[tokio::test]
async fn a_walk_ends_at_the_greatest_key_its_index_had_when_it_started() {
    let total = i64::try_from(2 * KEY_PAGE + 100).unwrap();
    let page = i64::try_from(KEY_PAGE).unwrap();
    let documents = Arc::new(RelatedDocuments {
        grow: KEY_PAGE,
        ..RelatedDocuments::new(users(total))
    });
    let sinks = [(
        sink_name("a"),
        Arc::new(IndexSink::seeded(&["accounts", "orders"])),
    )];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(
        *documents.pages.lock().unwrap(),
        [
            ("users".to_owned(), None),
            ("users".to_owned(), Some(page)),
            ("users".to_owned(), Some(2 * page)),
        ],
        "a full page of new greatest keys after every page doesn't keep the walk going"
    );
    let applied = sorted(sinks[0].1.applied.lock().unwrap().clone());
    let expected: Vec<String> = (1..=total).map(|user| format!("users {user}")).collect();
    assert_eq!(
        applied,
        sorted(expected),
        "every row there at the start, once; none added during the walk"
    );
}

/// Every user from `from` through `to`.
fn span(from: i64, to: i64) -> Vec<i64> {
    (from..=to).collect()
}

fn sorted_users(mut users: Vec<i64>) -> Vec<i64> {
    users.sort_unstable();
    users
}

/// A lane whose last walk got to user 1500 is sent only the users after it,
/// and the walk's first page follows that point.
#[tokio::test]
async fn a_resumed_walk_starts_after_the_recorded_point() {
    let documents = Arc::new(RelatedDocuments::new(users(3000)));
    let sinks = [(
        sink_name("a"),
        Arc::new(IndexSink::resuming(&["accounts", "orders"], 1500)),
    )];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(sorted_users(sinks[0].1.users()), span(1501, 3000));
    assert_eq!(
        documents.pages.lock().unwrap().first(),
        Some(&("users".to_owned(), Some(1500)))
    );
}

/// Four lanes of one walk: one with no point, two at different points, and
/// one already seeded. One walk serves them all, from the least point, and
/// each lane is sent what it lacks: a lane joining mid-batch may be sent a
/// few users at or before its point, never one fewer than after it.
#[tokio::test]
async fn lanes_at_different_points_each_get_only_what_they_lack() {
    for max_changes in [100, 300] {
        let documents = Arc::new(RelatedDocuments::new(users(3000)));
        let fresh = Arc::new(IndexSink::seeded(&["accounts", "orders"]));
        let at_1000 = Arc::new(IndexSink::resuming(&["accounts", "orders"], 1000));
        let at_2000 = Arc::new(IndexSink::resuming(&["accounts", "orders"], 2000));
        let seeded = Arc::new(IndexSink::seeded(&["users", "accounts", "orders"]));
        let sinks = [
            (sink_name("fresh"), Arc::clone(&fresh)),
            (sink_name("at1000"), Arc::clone(&at_1000)),
            (sink_name("at2000"), Arc::clone(&at_2000)),
            (sink_name("seeded"), Arc::clone(&seeded)),
        ];
        backfill(&documents, &sinks, max_changes).await;

        assert_eq!(sorted_users(fresh.users()), span(1, 3000));
        for (sink, point) in [(&at_1000, 1000), (&at_2000, 2000)] {
            let got = sorted_users(sink.users());
            let (before, after): (Vec<i64>, Vec<i64>) =
                got.iter().partition(|user| **user <= point);
            assert_eq!(
                after,
                span(point + 1, 3000),
                "max_changes {max_changes}, point {point}"
            );
            assert!(
                before.len() < max_changes,
                "max_changes {max_changes}, point {point}: {} users at or before the point",
                before.len()
            );
        }
        assert!(seeded.users().is_empty());
        assert_eq!(
            documents
                .pages
                .lock()
                .unwrap()
                .iter()
                .filter(|(index, _)| index == "users")
                .count(),
            3,
            "one walk, one page per segment: up to 1000, up to 2000, up to 3000"
        );
    }
}

/// A point at, above or between the keys the index has now: the bound is a
/// value, not a row. At or past the greatest key the lane is sent nothing and
/// is still seeded; a point whose row is gone resumes after its value.
#[tokio::test]
async fn a_point_is_a_value_whatever_the_table_holds_now() {
    for (point, expected) in [
        (3000, Vec::new()),
        (5000, Vec::new()),
        (1500, span(1601, 3000)),
    ] {
        let mut rows = users(3000);
        rows.retain(|row| !(1501..=1600).contains(&id_of(row.key())));
        let documents = Arc::new(RelatedDocuments::new(rows));
        let sink = Arc::new(IndexSink::resuming(&["accounts", "orders"], point));
        let sinks = [(sink_name("a"), Arc::clone(&sink))];
        backfill(&documents, &sinks, 256).await;
        assert_eq!(sorted_users(sink.users()), expected, "point {point}");
        assert!(sink.seeded.lock().unwrap().contains("users"));
    }
}

/// A point the source no longer accepts, or two it can't order, start that
/// lane's backfill from the first key: nothing is skipped.
#[tokio::test]
async fn a_point_the_source_cannot_place_starts_from_the_first_key() {
    let refused = RelatedDocuments::new(users(500));
    refused.refuses.lock().unwrap().insert("200".to_owned());
    let unordered = RelatedDocuments {
        unordered: true,
        ..RelatedDocuments::new(users(500))
    };
    for (documents, points, unplaced) in [(refused, vec![200], 0), (unordered, vec![100, 300], 1)] {
        let documents = Arc::new(documents);
        let sinks: Vec<(SinkName, Arc<IndexSink>)> = points
            .iter()
            .enumerate()
            .map(|(at, point)| {
                (
                    sink_name(&format!("s{at}")),
                    Arc::new(IndexSink::resuming(&["accounts", "orders"], *point)),
                )
            })
            .collect();
        backfill(&documents, &sinks, 256).await;
        assert_eq!(
            sorted_users(sinks[unplaced].1.users()),
            span(1, 500),
            "{points:?}: the lane whose point can't be placed starts from the first key"
        );
        for ((_, sink), point) in sinks.iter().zip(&points) {
            let got = sorted_users(sink.users());
            let after: Vec<i64> = got.into_iter().filter(|user| user > point).collect();
            assert_eq!(after, span(point + 1, 500), "{points:?}");
        }
    }
}

/// A page that brings fewer keys than asked, or none, is not the walk's end
/// (issue #667: a source leaves out the rows that are no document and
/// answers after a bounded read). The walk reads on from where the page
/// read to, until a page says it ended.
#[tokio::test]
async fn a_walk_reads_on_past_pages_that_bring_few_keys_or_none() {
    let page = i64::try_from(KEY_PAGE).unwrap();
    let documents = Arc::new(RelatedDocuments {
        keep_every: Some(2 * page),
        ..RelatedDocuments::new(users(5 * page))
    });
    let sinks = [(
        sink_name("a"),
        Arc::new(IndexSink::seeded(&["accounts", "orders"])),
    )];
    backfill(&documents, &sinks, 256).await;

    assert_eq!(sinks[0].1.users(), [2 * page, 4 * page]);
    let read: Vec<Option<i64>> = documents
        .pages
        .lock()
        .unwrap()
        .iter()
        .map(|(_, after)| *after)
        .collect();
    assert_eq!(
        read,
        [
            None,
            Some(page),
            Some(2 * page),
            Some(3 * page),
            Some(4 * page),
            Some(5 * page)
        ],
        "each page follows where the one before read to"
    );
}

/// Forty pages of rows of which only the last is a document. The walk has
/// nothing to build for thirty-nine of them, and still tells its lane how
/// far it read: a batch with no document carries the mark on, so a walk
/// that resumes doesn't read the stretch again.
#[tokio::test]
async fn a_stretch_that_keeps_no_row_still_moves_the_walk_mark() {
    let page = i64::try_from(KEY_PAGE).unwrap();
    let documents = Arc::new(RelatedDocuments {
        keep_every: Some(40 * page),
        ..RelatedDocuments::new(users(40 * page))
    });
    let name = sink_name("a");
    let indexes: Vec<IndexName> = mappings().into_iter().map(|m| m.index).collect();
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [name.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes, [name.clone()]));
    stream
        .requests()
        .unwrap()
        .producer
        .publish(Request::Backfill {
            index: index("users"),
            sink: name.clone(),
            after: None,
            ticket: Ticket::new(1),
            from_empty: true,
        })
        .await
        .unwrap();
    let ingest = IngestEngine::new(
        Arc::new(QuietSource) as Arc<dyn ChangeCapture>,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        vec![name.clone()],
        progress,
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_millis(10),
    });
    let running = tokio::spawn(async move { ingest.run().await });

    let mut lane = stream
        .lane(&LaneKey::new(index("users"), name))
        .unwrap()
        .consumer;
    let mut batches = Vec::new();
    loop {
        let (item, handle) = lane.recv().await.unwrap().unwrap().into_parts();
        handle.ack().await.unwrap();
        match item {
            LaneItem::Batch(batch) => batches.push((
                batch.envelopes.len(),
                batch.walked.map(|mark| mark.as_str().to_owned()),
            )),
            LaneItem::SnapshotComplete { .. } => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    running.abort();
    assert_eq!(
        batches,
        [
            (0, Some((16 * page).to_string())),
            (0, Some((32 * page).to_string())),
            (1, Some((40 * page).to_string())),
        ]
    );
}

/// A walk leaves out the rows that are no document only when every lane it
/// serves asked from a target created empty for it. One lane whose target
/// may hold documents needs every key, for the deletes.
#[tokio::test]
async fn a_walk_reads_every_key_unless_every_lane_started_from_an_empty_target() {
    for (creates, scope) in [
        ([true, true], KeyScope::Documents),
        ([true, false], KeyScope::Every),
        ([false, false], KeyScope::Every),
    ] {
        let documents = Arc::new(RelatedDocuments::new(rows()));
        let sink = |creates| {
            Arc::new(IndexSink {
                creates,
                ..IndexSink::default()
            })
        };
        let sinks = [
            (sink_name("a"), sink(creates[0])),
            (sink_name("b"), sink(creates[1])),
        ];
        backfill(&documents, &sinks, 256).await;
        let scopes = documents.scopes.lock().unwrap().clone();
        assert!(!scopes.is_empty());
        assert!(
            scopes.iter().all(|asked| *asked == scope),
            "{creates:?}: {scopes:?}"
        );
    }
}
