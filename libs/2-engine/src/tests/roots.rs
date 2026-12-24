//! An index whose root table changed is built ahead of the indexes that only
//! embed the row (issue #547): a writer reads its own row back from the
//! root index, and that read must not wait for the fan-out.
//!
//! `users` is the root index (a test may name more); every other index embeds
//! a root row. Builds of the embedding indexes wait on a semaphore the test
//! feeds, so "the fan-out is still building" is a state the test holds for
//! as long as it likes. Every wait is bounded.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::{IndexName, Position, TableName};
use sink::Sink;
use source::RowKey;
use source::cdc::{ChangeCapture, Landed};
use source::document::{Document, DocumentBuilder, DocumentId, ResolveScope};
use stream::{LaneKey, Stream};
use stream_channel::ChannelStream;
use tokio::sync::{Semaphore, mpsc};

use super::builders::{Gated, change, index_mapping, primary, row, start_observed};
use super::{MockSource, users, wait_for};
use crate::{BatchPolicy, FailurePolicies, IngestEngine, Level, SinkControl, SinkEngine, Stop};

mod schedule;

/// How many documents of each embedding index one `users` row is in.
const FAN: i64 = 3;

fn index(name: &str) -> IndexName {
    IndexName::try_new(name).unwrap()
}

/// A change to row `k` of a root index's table resolves to that index's
/// document `k` and to [`FAN`] documents of every embedding index; one to
/// `only_<index>` to that embedding index's documents alone; one to any
/// other table to every embedding index's. A build of an embedding index
/// waits for one permit of `fan_out`.
///
/// It resolves by scope: the root scope is the document of the index named
/// after the changed table, the rest every other document. A lookup of the
/// rest of a root table's change waits for one permit of `lookups` (plenty
/// unless a test holds them), and fails while `failing` counts down.
#[derive(Debug)]
struct Embedding {
    roots: Vec<IndexName>,
    embedding: Vec<IndexName>,
    fan_out: Semaphore,
    lookups: Semaphore,
    failing: AtomicUsize,
    /// An index whose documents fail to build, for `on_error` to decide.
    unbuildable: Mutex<Option<IndexName>>,
    events: Mutex<Vec<String>>,
}

impl Embedding {
    fn new(embedding: &[&str]) -> Arc<Self> {
        Self::with_roots(&["users"], embedding)
    }

    fn with_roots(roots: &[&str], embedding: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            roots: roots.iter().map(|name| index(name)).collect(),
            embedding: embedding.iter().map(|name| index(name)).collect(),
            fan_out: Semaphore::new(0),
            lookups: Semaphore::new(1 << 20),
            failing: AtomicUsize::new(0),
            unbuildable: Mutex::default(),
            events: Mutex::default(),
        })
    }

    /// Hold every lookup of the rest of a root table's change until the
    /// test adds permits.
    fn holding_lookups(self: Arc<Self>) -> Arc<Self> {
        self.lookups.forget_permits(1 << 20);
        self
    }

    fn indexes(&self) -> Vec<IndexName> {
        let mut indexes = self.embedding.clone();
        indexes.extend(self.roots.iter().cloned());
        indexes.sort();
        indexes
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    /// How many builds of an embedding index started, and how many ended.
    fn fan_out_builds(&self) -> (usize, usize) {
        let events = self.events.lock().unwrap();
        let count = |what: &str| {
            events
                .iter()
                .filter(|event| event.starts_with(what))
                .count()
        };
        (count("start"), count("built"))
    }
}

#[async_trait]
impl DocumentBuilder for Embedding {
    async fn resolve(
        &self,
        table: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        let Some((_, kernel::GenericValue::BigInt(k))) = key.0.first() else {
            return Ok(Vec::new());
        };
        let mut ids = Vec::new();
        if let Some(root) = self
            .roots
            .iter()
            .find(|root| root.as_ref() == table.as_ref())
        {
            ids.push(DocumentId {
                index: root.clone(),
                key: row(*k),
            });
        }
        let only = table.as_ref().strip_prefix("only_");
        for index in &self.embedding {
            if only.is_some_and(|only| only != index.as_ref()) {
                continue;
            }
            ids.extend((0..FAN).map(|i| DocumentId {
                index: index.clone(),
                key: row(k * 100 + i),
            }));
        }
        Ok(ids)
    }

    async fn resolve_scope(
        &self,
        scope: ResolveScope,
        table: &TableName,
        key: &RowKey,
        before: Option<&source::RowImage>,
        after: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        let is_root = |id: &DocumentId| id.index.as_ref() == table.as_ref();
        let mut ids = self.resolve(table, key, before, after).await?;
        match scope {
            ResolveScope::Roots => ids.retain(is_root),
            ResolveScope::Rest => {
                self.lookups
                    .acquire()
                    .await
                    .map_err(|_| source::SourceError::Connection("closed".to_owned()))?
                    .forget();
                let fails = self
                    .failing
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok();
                if fails {
                    return Err(source::SourceError::Query("the lookup failed".to_owned()));
                }
                ids.retain(|id| !is_root(id));
            }
        }
        Ok(ids)
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        if self.unbuildable.lock().unwrap().as_ref() == Some(&id.index) {
            return Ok(Document::Failed {
                id: id.clone(),
                failure: source::document::BuildFailure {
                    field: "label".to_owned(),
                    message: "boom".to_owned(),
                    position: None,
                },
            });
        }
        Ok(Document::Upsert {
            id: id.clone(),
            body: kernel::GenericValue::Null,
        })
    }

    async fn build_many(&self, ids: &[DocumentId]) -> source::Result<Vec<Document>> {
        let embedding = ids.first().filter(|id| self.embedding.contains(&id.index));
        if let Some(id) = embedding {
            self.events
                .lock()
                .unwrap()
                .push(format!("start {}", id.index));
            self.fan_out
                .acquire()
                .await
                .map_err(|_| source::SourceError::Connection("closed".to_owned()))?
                .forget();
            self.events
                .lock()
                .unwrap()
                .push(format!("built {}", id.index));
        }
        let mut documents = Vec::with_capacity(ids.len());
        for id in ids {
            documents.push(self.build(id).await?);
        }
        Ok(documents)
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        Vec::new()
    }

    fn root_tables(&self) -> Vec<(IndexName, TableName)> {
        self.indexes()
            .into_iter()
            .map(|index| {
                let table = TableName::try_new(index.as_ref()).unwrap();
                (index, table)
            })
            .collect()
    }

    async fn last_key(&self, _: &IndexName) -> source::Result<Option<RowKey>> {
        Ok(None)
    }

    async fn keys(
        &self,
        _: &IndexName,
        _: Option<&RowKey>,
        _: &RowKey,
        limit: usize,
        _scope: source::document::KeyScope,
    ) -> source::Result<source::document::KeyPage> {
        let keys: source::Result<Vec<RowKey>> = async { Ok(Vec::new()) }.await;
        Ok(source::document::KeyPage::of(keys?, limit))
    }
}

fn lane(index: IndexName) -> LaneKey {
    LaneKey::new(index, primary())
}

/// One permit, every builder handed its part of the change in the same
/// hand-over: the root index's document is built and written while every
/// build of an embedding index still waits. Until the last of them landed,
/// nothing is confirmed, the change isn't committed, and only a fence on the
/// root index passes it. The root index sits before, between and after the
/// embedding ones in the builders' order.
#[tokio::test(start_paused = true)]
async fn a_root_tables_document_lands_while_the_documents_embedding_it_still_build() {
    for embedding in [
        ["accounts", "orders"],
        ["orders", "zones"],
        ["vendors", "zones"],
    ] {
        let documents = Embedding::new(&embedding);
        let sink = Gated::holding_id("none");
        let stop = Stop::new();
        let running = start_observed(
            documents.indexes(),
            vec![change("users", 1)],
            256,
            Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
            Arc::clone(&sink) as Arc<dyn Sink>,
            &stop,
            Arc::new(crate::NoopObserver),
            1,
        )
        .await;
        tokio::time::timeout(Duration::from_secs(5), async {
            while sink.written("users").is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| {
            panic!(
                "beside {embedding:?}, the users document waits for the embedding indexes' \
                 builds: {:?}",
                documents.events.lock().unwrap()
            )
        });
        assert_eq!(sink.written("users"), ["1"]);
        assert_eq!(documents.fan_out_builds().1, 0, "no embedding build ended");

        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            running.progress.lane(&lane(users()), Level::Applied),
            Some(Landed::Through(Position::new(0))),
            "a fence on the root index passes the change"
        );
        for name in embedding {
            assert!(
                !matches!(
                    running.progress.lane(&lane(index(name)), Level::Applied),
                    Some(Landed::Through(_))
                ),
                "a fence on {name} passes a change it hasn't built"
            );
        }
        assert_eq!(
            running.progress.landed(),
            Landed::Before(Position::new(0)),
            "a fence on every index, and confirmation, wait for the last part"
        );
        assert_eq!(running.progress.committed(&primary()), 0);
        assert_eq!(*running.confirmed.lock().unwrap(), Vec::<Position>::new());

        documents.fan_out.add_permits(16);
        wait_for(|| running.progress.committed(&primary()) == 1).await;
        assert_eq!(running.progress.landed(), Landed::Through(Position::new(0)));
        wait_for(|| running.confirmed.lock().unwrap().last() == Some(&Position::new(0))).await;
        for name in embedding {
            assert_eq!(sink.written(name).len(), FAN as usize, "{name}");
        }
        stop.request();
        tokio::time::timeout(Duration::from_secs(5), running.run)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        running.sink.abort();
    }
}

/// One permit, held by an embedding index's build, with the other embedding
/// index already waiting in the line when a `users` row changes: the freed
/// permit goes to the root index's build, ahead of the older waiter.
#[tokio::test(start_paused = true)]
async fn a_freed_permit_goes_to_the_root_tables_build_ahead_of_older_waiters() {
    let documents = Embedding::new(&["accounts", "orders"]);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let running = start_observed(
        documents.indexes(),
        vec![change("embedded", 1)],
        256,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        1,
    )
    .await;
    wait_for(|| documents.fan_out_builds() == (1, 0)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    running.feed.send(change("users", 2)).await.unwrap();
    wait_for(|| running.progress.changes_read() == 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(sink.written("users").is_empty(), "the one permit is out");

    documents.fan_out.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while sink.written("users").is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the freed permit went to an embedding index's build: {:?}",
            documents.events.lock().unwrap()
        )
    });
    assert_eq!(sink.written("users"), ["2"]);
    assert_eq!(
        documents.fan_out_builds().1,
        1,
        "only the build that held the permit ended"
    );

    documents.fan_out.add_permits(16);
    wait_for(|| running.progress.committed(&primary()) == 2).await;
    assert_eq!(running.progress.landed(), Landed::Through(Position::new(1)));
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink.abort();
}

/// The engine run dies between two parts of a change: the root index's
/// document landed, the embedding indexes' builds never ended. The next run
/// confirms nothing and lets no fence on an embedding index pass until the
/// change is read again; then every part is built and delivered again, the
/// landed one included, and only then is the change confirmed. Every index
/// has a permit, so the parts land apart with or without the root index's
/// priority: this pins what a part landing early must never weaken, and
/// holds on the engine before #547 too.
#[tokio::test(start_paused = true)]
async fn a_run_that_dies_between_two_parts_redelivers_every_part() {
    let documents = Embedding::new(&["accounts", "orders"]);
    let indexes = documents.indexes();
    let primary = primary();
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes.clone(), [primary.clone()]));
    let sink = Gated::holding_id("none");
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        indexes.iter().cloned().map(index_mapping).collect(),
        Arc::clone(&progress),
    )
    .with_writes(4);
    engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let sink_task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    let engine_over = |source: MockSource, stop: &Stop| {
        IngestEngine::new(
            Arc::new(source) as Arc<dyn ChangeCapture>,
            Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
            Arc::clone(&stream) as Arc<dyn Stream>,
            vec![primary.clone()],
            Arc::clone(&progress),
        )
        .with_batch(BatchPolicy {
            max_changes: 256,
            max_delay: Duration::from_millis(10),
        })
        .with_builds(3)
        .with_stop(stop.clone())
    };

    let (first, feed) = MockSource::fed();
    let confirmed = Arc::clone(&first.confirmed);
    feed.send(change("users", 1)).await.unwrap();
    let first = engine_over(first, &Stop::new());
    let run = tokio::spawn(async move { first.run().await });
    wait_for(|| sink.written("users").len() == 1).await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    run.abort();
    assert!(run.await.unwrap_err().is_cancelled());
    assert_eq!(*confirmed.lock().unwrap(), Vec::<Position>::new());

    let (second, replay) = MockSource::fed();
    let confirmed = Arc::clone(&second.confirmed);
    let stop = Stop::new();
    let second = engine_over(second, &stop);
    let run = tokio::spawn(async move { second.run().await });
    documents.fan_out.add_permits(16);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        *confirmed.lock().unwrap(),
        Vec::<Position>::new(),
        "the change was confirmed with the embedding indexes' documents never written"
    );
    for name in ["accounts", "orders"] {
        assert!(sink.written(name).is_empty(), "{name}");
        for level in [Level::Applied, Level::Searchable] {
            assert!(
                !matches!(
                    progress.lane(&lane(index(name)), level),
                    Some(Landed::Through(_))
                ),
                "a {level:?} fence on {name} passes the change before its replay"
            );
        }
    }
    assert!(!matches!(progress.landed(), Landed::Through(_)));

    replay.send(change("users", 1)).await.unwrap();
    wait_for(|| confirmed.lock().unwrap().last() == Some(&Position::new(0))).await;
    assert_eq!(sink.written("users"), ["1", "1"], "delivered again");
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name).len(), FAN as usize, "{name}");
    }
    assert_eq!(progress.landed(), Landed::Through(Position::new(0)));
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    sink_task.abort();
}

/// The priority reaches the root change and no further. `max_changes` caps a
/// build at [`FAN`] documents, so a run holding a change of `orders`' own
/// table and a later change that only fans out is taken in two builds: the
/// first, the root change's documents, goes ahead of `zones`, which waited
/// longer; what it left, the later change's documents, waits behind `zones`.
#[tokio::test(start_paused = true)]
async fn what_a_take_leaves_past_the_root_change_waits_its_turn() {
    let documents = Embedding::new(&["accounts", "orders", "zones"]);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let running = start_observed(
        documents.indexes(),
        vec![change("only_accounts", 1)],
        FAN as usize,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        1,
    )
    .await;
    wait_for(|| documents.fan_out_builds() == (1, 0)).await;
    running.feed.send(change("only_zones", 2)).await.unwrap();
    wait_for(|| running.progress.changes_read() == 2).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    running.feed.send(change("orders", 3)).await.unwrap();
    running.feed.send(change("embedded", 4)).await.unwrap();
    wait_for(|| running.progress.changes_read() == 4).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    documents.fan_out.add_permits(1);
    wait_for(|| documents.fan_out_builds() == (2, 1)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    documents.fan_out.add_permits(1);
    wait_for(|| documents.fan_out_builds() == (3, 2)).await;
    assert_eq!(
        documents.events(),
        [
            "start accounts",
            "built accounts",
            "start orders",
            "built orders",
            "start zones"
        ],
        "orders' root change passes zones; what its build left does not"
    );

    documents.fan_out.add_permits(64);
    wait_for(|| running.progress.committed(&primary()) == 4).await;
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink.abort();
}

/// Four root indexes change while an embedding index's build holds the one
/// permit and the other embedding index waits in the line: three root builds
/// go ahead of it, the fourth permit is the older waiter's, and the last root
/// index's document lands only after that build.
#[tokio::test(start_paused = true)]
async fn the_fourth_permit_past_an_older_waiter_is_the_older_waiters() {
    let roots = ["users", "vendors", "wallets", "zones"];
    let documents = Embedding::with_roots(&roots, &["accounts", "orders"]);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let running = start_observed(
        documents.indexes(),
        vec![change("embedded", 1)],
        256,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        1,
    )
    .await;
    wait_for(|| documents.fan_out_builds() == (1, 0)).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let written = || {
        roots
            .iter()
            .filter(|root| !sink.written(root).is_empty())
            .count()
    };

    for (at, root) in roots.iter().enumerate() {
        running
            .feed
            .send(change(root, 2 + at as i64))
            .await
            .unwrap();
    }
    wait_for(|| running.progress.changes_read() == 5).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(written(), 0, "the one permit is out");

    documents.fan_out.add_permits(1);
    wait_for(|| documents.fan_out_builds() == (2, 1)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        written(),
        3,
        "three root builds passed the older waiter, the fourth permit was its: {:?}",
        documents.events()
    );

    documents.fan_out.add_permits(64);
    wait_for(|| written() == 4).await;
    wait_for(|| running.progress.committed(&primary()) == 5).await;
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink.abort();
}

/// The changed row's own document is written before the indexes that embed
/// the row are even looked up (issue #547): the lookups are held, every
/// build has a permit. Only a fence on the root index passes the change;
/// it is not counted read, not committed, not confirmed, and a fence on
/// every index waits. Once the lookups answer, the rest is built and the
/// change is confirmed.
#[tokio::test(start_paused = true)]
async fn a_root_tables_document_lands_before_the_rest_of_its_change_is_resolved() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(64);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let running = start_observed(
        documents.indexes(),
        vec![change("users", 1)],
        256,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        4,
    )
    .await;
    wait_for(|| sink.written("users").len() == 1).await;
    tokio::time::sleep(Duration::from_secs(3)).await;

    assert_eq!(documents.fan_out_builds().0, 0, "nothing else is known yet");
    assert_eq!(
        running.progress.lane(&lane(users()), Level::Applied),
        Some(Landed::Through(Position::new(0))),
        "a fence on the root index passes the change"
    );
    let embedding = [index("accounts"), index("orders")];
    for index in &embedding {
        assert!(
            !matches!(
                running.progress.lane(&lane(index.clone()), Level::Applied),
                Some(Landed::Through(_))
            ),
            "a fence on {index} passes a change not looked up for it"
        );
    }
    let every: Vec<LaneKey> = documents.indexes().into_iter().map(lane).collect();
    assert!(
        !matches!(
            running.progress.over(&every, Level::Applied),
            Some(Landed::Through(_))
        ),
        "a fence on every index waits for the rest"
    );
    assert!(!matches!(running.progress.landed(), Landed::Through(_)));
    assert_eq!(running.progress.changes_read(), 0);
    assert_eq!(running.progress.committed(&primary()), 0);
    assert_eq!(*running.confirmed.lock().unwrap(), Vec::<Position>::new());

    documents.lookups.add_permits(8);
    wait_for(|| running.progress.committed(&primary()) == 1).await;
    assert_eq!(running.progress.landed(), Landed::Through(Position::new(0)));
    wait_for(|| running.confirmed.lock().unwrap().last() == Some(&Position::new(0))).await;
    assert_eq!(sink.written("users"), ["1"], "built once");
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name).len(), FAN as usize, "{name}");
    }
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink.abort();
}

/// A stop while the rest of a change is still being looked up, its root
/// document already written (#371): the lookup ends, the rest is built and
/// published, every lane is drained, and only then is the change confirmed
/// and the run over. Nothing is confirmed while the lookup is out.
#[tokio::test(start_paused = true)]
async fn a_stop_between_the_two_steps_publishes_the_rest_before_it_confirms() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(64);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let mut running = start_observed(
        documents.indexes(),
        vec![change("users", 1)],
        256,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        4,
    )
    .await;
    wait_for(|| sink.written("users").len() == 1).await;
    stop.request();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        futures::poll!(&mut running.run).is_pending(),
        "the run ends only once the change is whole"
    );
    assert_eq!(*running.confirmed.lock().unwrap(), Vec::<Position>::new());

    documents.lookups.add_permits(8);
    tokio::time::timeout(Duration::from_secs(5), &mut running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name).len(), FAN as usize, "{name}");
    }
    assert_eq!(
        running.confirmed.lock().unwrap().last(),
        Some(&Position::new(0))
    );
    running.sink.abort();
}

/// A stop with several changes owed their lookup costs one lookup, as on
/// `main`: the one in flight ends, and its change lands and is confirmed.
/// The others are given up. Their root documents, handed ahead, are
/// written; nothing of them reaches the embedding indexes and nothing is
/// confirmed past the first change, so the next start replays them.
#[tokio::test(start_paused = true)]
async fn a_stop_gives_up_the_changes_still_owed_a_lookup() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(64);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let mut running = start_observed(
        documents.indexes(),
        vec![change("users", 1), change("users", 2), change("users", 3)],
        256,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        4,
    )
    .await;
    wait_for(|| sink.written("users").len() == 3).await;
    stop.request();
    documents.lookups.add_permits(8);
    tokio::time::timeout(Duration::from_secs(5), &mut running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        documents.lookups.available_permits(),
        7,
        "only the lookup in flight ended"
    );
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name).len(), FAN as usize, "{name}");
    }
    assert_eq!(sink.written("users").len(), 3);
    assert_eq!(
        running.confirmed.lock().unwrap().last(),
        Some(&Position::new(0)),
        "nothing is confirmed past the change resolved whole"
    );
    running.sink.abort();
}

/// The restart after such a stop. The changes given up had their root
/// documents written ahead; nothing is confirmed past the last change
/// resolved whole, no embedding index's lane answers through them while
/// they are unread, and the replay resolves each whole: every index ends holding every row's
/// documents, the root documents written a second time.
#[tokio::test(start_paused = true)]
async fn a_restart_after_a_stop_replays_the_changes_it_gave_up() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(64);
    let indexes = documents.indexes();
    let primary = primary();
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes.clone(), [primary.clone()]));
    let sink = Gated::holding_id("none");
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        indexes.iter().cloned().map(index_mapping).collect(),
        Arc::clone(&progress),
    )
    .with_writes(4);
    engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let sink_task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    let engine_over = |source: MockSource, stop: &Stop| {
        IngestEngine::new(
            Arc::new(source) as Arc<dyn ChangeCapture>,
            Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
            Arc::clone(&stream) as Arc<dyn Stream>,
            vec![primary.clone()],
            Arc::clone(&progress),
        )
        .with_batch(BatchPolicy {
            max_changes: 256,
            max_delay: Duration::from_millis(10),
        })
        .with_builds(3)
        .with_stop(stop.clone())
    };
    let embedded = |rows: &[i64]| -> Vec<String> {
        rows.iter()
            .flat_map(|k| (0..FAN).map(move |i| (k * 100 + i).to_string()))
            .collect()
    };
    let sorted = |mut ids: Vec<String>| {
        ids.sort();
        ids
    };

    let (first, feed) = MockSource::fed();
    let confirmed = Arc::clone(&first.confirmed);
    for k in 1..=3 {
        feed.send(change("users", k)).await.unwrap();
    }
    let stop = Stop::new();
    let first = engine_over(first, &stop);
    let run = tokio::spawn(async move { first.run().await });
    wait_for(|| sink.written("users").len() == 3).await;
    stop.request();
    documents.lookups.add_permits(1 << 10);
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        confirmed.lock().unwrap().last(),
        Some(&Position::new(0)),
        "the stop confirmed the change resolved whole, and nothing past it"
    );
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name), embedded(&[1]), "{name}");
    }

    let (second, replay) = MockSource::fed();
    let confirmed = Arc::clone(&second.confirmed);
    let stop = Stop::new();
    let second = engine_over(second, &stop);
    let run = tokio::spawn(async move { second.run().await });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(
        confirmed
            .lock()
            .unwrap()
            .iter()
            .all(|position| position.seq == 0),
        "a given-up change was confirmed before its replay"
    );
    for name in ["accounts", "orders"] {
        for level in [Level::Applied, Level::Searchable] {
            assert!(
                !matches!(
                    progress.lane(&lane(index(name)), level),
                    Some(Landed::Through(position)) if position.seq > 0
                ),
                "a {level:?} fence on {name} passes a given-up change before its replay"
            );
        }
    }
    assert!(
        !matches!(progress.landed(), Landed::Through(position) if position.seq > 0),
        "the root index's own lane holds its documents; the deployment does not"
    );

    for k in 1..=3 {
        replay.send(change("users", k)).await.unwrap();
    }
    wait_for(|| confirmed.lock().unwrap().last() == Some(&Position::new(2))).await;
    assert_eq!(
        sorted(sink.written("users")),
        ["1", "1", "2", "2", "3", "3"],
        "the root documents that had gone ahead are written again"
    );
    for name in ["accounts", "orders"] {
        let mut expected = embedded(&[1]);
        expected.extend(embedded(&[1, 2, 3]));
        assert_eq!(sorted(sink.written(name)), sorted(expected), "{name}");
    }
    assert_eq!(progress.landed(), Landed::Through(Position::new(2)));
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    sink_task.abort();
}

/// The lookup for the embedding indexes fails after the root document was
/// written. The run ends with the error; nothing was confirmed, and after
/// the restart no fence on an embedding index, no fence on every index and
/// no confirmation passes the change until it is read again. The replay
/// resolves it whole: every part is built, the root document a second time,
/// and only then is the change confirmed.
#[tokio::test(start_paused = true)]
async fn a_lookup_failing_after_the_root_document_landed_replays_the_whole_change() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(64);
    documents.failing.store(1, Ordering::Relaxed);
    let indexes = documents.indexes();
    let primary = primary();
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes.clone(), [primary.clone()]));
    let sink = Gated::holding_id("none");
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        indexes.iter().cloned().map(index_mapping).collect(),
        Arc::clone(&progress),
    )
    .with_writes(4);
    engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let sink_task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    let engine_over = |source: MockSource, stop: &Stop| {
        IngestEngine::new(
            Arc::new(source) as Arc<dyn ChangeCapture>,
            Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
            Arc::clone(&stream) as Arc<dyn Stream>,
            vec![primary.clone()],
            Arc::clone(&progress),
        )
        .with_batch(BatchPolicy {
            max_changes: 256,
            max_delay: Duration::from_millis(10),
        })
        .with_builds(3)
        .with_stop(stop.clone())
    };

    let (first, feed) = MockSource::fed();
    let confirmed = Arc::clone(&first.confirmed);
    feed.send(change("users", 1)).await.unwrap();
    let first = engine_over(first, &Stop::new());
    let run = tokio::spawn(async move { first.run().await });
    wait_for(|| sink.written("users").len() == 1).await;
    documents.lookups.add_permits(1 << 10);
    let failed = tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(failed, Err(crate::EngineError::Source(_))),
        "{failed:?}"
    );
    assert_eq!(*confirmed.lock().unwrap(), Vec::<Position>::new());
    assert_eq!(progress.changes_read(), 1, "read, and never marked whole");
    assert_eq!(progress.committed(&primary), 0);

    let (second, replay) = MockSource::fed();
    let confirmed = Arc::clone(&second.confirmed);
    let stop = Stop::new();
    let second = engine_over(second, &stop);
    let run = tokio::spawn(async move { second.run().await });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        *confirmed.lock().unwrap(),
        Vec::<Position>::new(),
        "the change was confirmed with the embedding indexes' documents never written"
    );
    assert_eq!(progress.committed(&primary), 0);
    for name in ["accounts", "orders"] {
        assert!(sink.written(name).is_empty(), "{name}");
        for level in [Level::Applied, Level::Searchable] {
            assert!(
                !matches!(
                    progress.lane(&lane(index(name)), level),
                    Some(Landed::Through(_))
                ),
                "a {level:?} fence on {name} passes the change before its replay"
            );
        }
    }
    assert!(!matches!(progress.landed(), Landed::Through(_)));

    replay.send(change("users", 1)).await.unwrap();
    wait_for(|| confirmed.lock().unwrap().last() == Some(&Position::new(0))).await;
    assert_eq!(sink.written("users"), ["1", "1"], "delivered again");
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name).len(), FAN as usize, "{name}");
    }
    assert_eq!(progress.landed(), Landed::Through(Position::new(0)));
    wait_for(|| progress.committed(&primary) == 2).await;
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    sink_task.abort();
}

/// A burst on a root table (review of #557): three changes of `users` are
/// ready, one row changed twice, and the lookups for the embedding indexes
/// are held. The root index gets them as one batch: one build and one lane
/// item, each row once.
#[tokio::test(start_paused = true)]
async fn a_burst_on_a_root_table_is_one_build_of_its_index_each_row_once() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(64);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let running = start_observed(
        documents.indexes(),
        vec![change("users", 1), change("users", 2), change("users", 1)],
        256,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        4,
    )
    .await;
    wait_for(|| !sink.written("users").is_empty()).await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(sink.written("users"), ["1", "2"], "each row once");
    assert_eq!(
        running.progress.numbered(&users()),
        1,
        "one build, one lane item for the burst"
    );
    assert_eq!(
        running.progress.lane(&lane(users()), Level::Applied),
        Some(Landed::Through(Position::new(2)))
    );
    assert_eq!(running.progress.changes_read(), 0);
    assert_eq!(*running.confirmed.lock().unwrap(), Vec::<Position>::new());

    documents.lookups.add_permits(8);
    wait_for(|| running.confirmed.lock().unwrap().last() == Some(&Position::new(2))).await;
    assert_eq!(sink.written("users"), ["1", "2"], "nothing written again");
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name).len(), 2 * FAN as usize, "{name}");
    }
    assert_eq!(running.progress.committed(&primary()), 3);
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink.abort();
}

/// The production state (review of #557, B): an earlier change landed on
/// every lane, so the embedding lanes answer `Through` it, not `Idle`.
/// Then root changes arrive with their lookups held. The root lane reaches
/// the new changes; every embedding lane, the deployment and every fence
/// but the root index's stay at the earlier change, at both levels; the
/// count, `committed` and confirmation do not move. Releasing the lookups
/// moves them all.
#[tokio::test(start_paused = true)]
async fn root_changes_after_a_landed_change_move_only_their_own_lane() {
    let documents = Embedding::new(&["accounts", "orders"]);
    documents.fan_out.add_permits(64);
    let sink = Gated::holding_id("none");
    let stop = Stop::new();
    let running = start_observed(
        documents.indexes(),
        vec![change("users", 1)],
        256,
        Arc::clone(&documents) as Arc<dyn DocumentBuilder>,
        Arc::clone(&sink) as Arc<dyn Sink>,
        &stop,
        Arc::new(crate::NoopObserver),
        4,
    )
    .await;
    let first = Position::new(0);
    wait_for(|| running.confirmed.lock().unwrap().last() == Some(&first)).await;
    let every: Vec<LaneKey> = documents.indexes().into_iter().map(lane).collect();
    for level in [Level::Applied, Level::Searchable] {
        wait_for(|| running.progress.over(&every, level) == Some(Landed::Through(first))).await;
    }
    assert_eq!(running.progress.committed(&primary()), 1);

    documents.lookups.forget_permits(1 << 20);
    for row in [2, 3] {
        running.feed.send(change("users", row)).await.unwrap();
    }
    wait_for(|| sink.written("users").len() == 3).await;
    tokio::time::sleep(Duration::from_secs(5)).await;

    for level in [Level::Applied, Level::Searchable] {
        assert_eq!(
            running.progress.lane(&lane(users()), level),
            Some(Landed::Through(Position::new(2))),
            "a {level:?} fence on the root index passes the new changes"
        );
        for name in ["accounts", "orders"] {
            assert_eq!(
                running.progress.lane(&lane(index(name)), level),
                Some(Landed::Through(first)),
                "a {level:?} fence on {name} stays at the change it holds"
            );
        }
        assert_eq!(
            running.progress.over(&every, level),
            Some(Landed::Through(first)),
            "a {level:?} fence on every index stays there too"
        );
    }
    assert_eq!(running.progress.landed(), Landed::Through(first));
    assert_eq!(running.progress.changes_read(), 1);
    assert_eq!(running.progress.committed(&primary()), 1);
    assert_eq!(
        *running.confirmed.lock().unwrap(),
        [first],
        "nothing past the earlier change is confirmed"
    );
    for name in ["accounts", "orders"] {
        assert_eq!(sink.written(name).len(), FAN as usize, "{name}");
    }

    documents.lookups.add_permits(8);
    let last = Position::new(2);
    wait_for(|| running.confirmed.lock().unwrap().last() == Some(&last)).await;
    assert_eq!(running.progress.landed(), Landed::Through(last));
    assert_eq!(running.progress.committed(&primary()), 3);
    assert_eq!(sink.written("users"), ["1", "2", "3"]);
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink.abort();
}

/// One sink engine over `documents`' indexes and an ingest engine fed by
/// the returned sender, deciding failed documents by `policies`.
struct Decided {
    progress: Arc<crate::Progress>,
    sink: Arc<Gated>,
    confirmed: Arc<Mutex<Vec<Position>>>,
    feed: mpsc::Sender<source::cdc::ChangeEvent>,
    run: tokio::task::JoinHandle<crate::Result<()>>,
    sink_task: tokio::task::JoinHandle<crate::Result<()>>,
}

async fn start_deciding(
    documents: &Arc<Embedding>,
    policies: FailurePolicies,
    stop: &Stop,
) -> Decided {
    let indexes = documents.indexes();
    let primary = primary();
    let stream = Arc::new(ChannelStream::over(64, indexes.clone(), [primary.clone()]));
    let progress = Arc::new(crate::Progress::of(indexes.clone(), [primary.clone()]));
    let sink = Gated::holding_id("none");
    let engine = SinkEngine::new(
        primary.clone(),
        Arc::clone(&sink) as Arc<dyn Sink>,
        Arc::clone(&stream) as Arc<dyn Stream>,
        indexes.iter().cloned().map(index_mapping).collect(),
        Arc::clone(&progress),
    )
    .with_writes(4)
    .with_failure_policies(policies.clone());
    engine
        .stage(source::cdc::Continuity::Resumed)
        .await
        .unwrap();
    let sink_task = tokio::spawn(async move {
        let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
        engine.run(&mut control).await
    });
    let (source, feed) = MockSource::fed();
    let confirmed = Arc::clone(&source.confirmed);
    let ingest = IngestEngine::new(
        Arc::new(source) as Arc<dyn ChangeCapture>,
        Arc::clone(documents) as Arc<dyn DocumentBuilder>,
        stream as Arc<dyn Stream>,
        vec![primary],
        Arc::clone(&progress),
    )
    .with_batch(BatchPolicy {
        max_changes: 256,
        max_delay: Duration::from_millis(10),
    })
    .with_builds(4)
    .with_failure_policies(policies)
    .with_stop(stop.clone());
    let run = tokio::spawn(async move { ingest.run().await });
    Decided {
        progress,
        sink,
        confirmed,
        feed,
        run,
        sink_task,
    }
}

/// `on_error = "stop"` on an embedding index whose document fails after the
/// changed row's own document landed: the root index and the other
/// embedding index hold the change, the failing index's builder restarts
/// alone and publishes nothing, and the change stays unconfirmed, with no
/// fence on the failing index or on every index passing it. Once the
/// document builds, its part lands and the change is confirmed; nothing
/// else was built again.
#[tokio::test(start_paused = true)]
async fn under_stop_a_failing_embedding_document_holds_a_change_whose_root_document_landed() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(1 << 10);
    *documents.unbuildable.lock().unwrap() = Some(index("accounts"));
    let policies = FailurePolicies::new(kernel::FailurePolicy::Skip)
        .with_override("accounts", kernel::FailurePolicy::Stop);
    let stop = Stop::new();
    let mut running = start_deciding(&documents, policies, &stop).await;
    running.feed.send(change("users", 1)).await.unwrap();
    wait_for(|| running.sink.written("users").len() == 1).await;
    documents.lookups.add_permits(8);
    wait_for(|| running.sink.written("orders").len() == FAN as usize).await;
    tokio::time::sleep(Duration::from_secs(20)).await;

    assert!(
        futures::poll!(&mut running.run).is_pending(),
        "the failing index restarts alone: the run goes on"
    );
    assert!(running.sink.written("accounts").is_empty());
    assert_eq!(*running.confirmed.lock().unwrap(), Vec::<Position>::new());
    assert_eq!(running.progress.committed(&primary()), 0);
    let first = Position::new(0);
    let every: Vec<LaneKey> = documents.indexes().into_iter().map(lane).collect();
    for level in [Level::Applied, Level::Searchable] {
        for name in ["users", "orders"] {
            assert_eq!(
                running.progress.lane(&lane(index(name)), level),
                Some(Landed::Through(first)),
                "{name} holds its part, {level:?}"
            );
        }
        assert_eq!(
            running.progress.lane(&lane(index("accounts")), level),
            Some(Landed::Before(first)),
            "{level:?}"
        );
        assert_eq!(
            running.progress.over(&every, level),
            Some(Landed::Before(first))
        );
    }

    *documents.unbuildable.lock().unwrap() = None;
    wait_for_long(|| running.confirmed.lock().unwrap().last() == Some(&first)).await;
    assert_eq!(running.sink.written("accounts").len(), FAN as usize);
    assert_eq!(running.sink.written("users"), ["1"], "not built again");
    assert_eq!(running.sink.written("orders").len(), FAN as usize);
    assert_eq!(running.progress.committed(&primary()), 1);
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink_task.abort();
}

/// `on_error = "skip"` on the same index: its failed documents are left
/// out, every other part lands, and the change is confirmed, the root
/// document written once.
#[tokio::test(start_paused = true)]
async fn under_skip_a_failing_embedding_document_is_left_out_and_the_change_confirmed() {
    let documents = Embedding::new(&["accounts", "orders"]).holding_lookups();
    documents.fan_out.add_permits(1 << 10);
    *documents.unbuildable.lock().unwrap() = Some(index("accounts"));
    let policies = FailurePolicies::new(kernel::FailurePolicy::Stop)
        .with_override("accounts", kernel::FailurePolicy::Skip);
    let stop = Stop::new();
    let running = start_deciding(&documents, policies, &stop).await;
    running.feed.send(change("users", 1)).await.unwrap();
    wait_for(|| running.sink.written("users").len() == 1).await;
    assert_eq!(*running.confirmed.lock().unwrap(), Vec::<Position>::new());
    documents.lookups.add_permits(8);

    let first = Position::new(0);
    wait_for(|| running.confirmed.lock().unwrap().last() == Some(&first)).await;
    assert!(running.sink.written("accounts").is_empty(), "left out");
    assert_eq!(running.sink.written("orders").len(), FAN as usize);
    assert_eq!(running.sink.written("users"), ["1"]);
    assert_eq!(running.progress.landed(), Landed::Through(first));
    assert_eq!(running.progress.committed(&primary()), 1);
    stop.request();
    tokio::time::timeout(Duration::from_secs(5), running.run)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    running.sink_task.abort();
}

/// [`wait_for`] across a builder's restart waits.
async fn wait_for_long(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(300), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}
