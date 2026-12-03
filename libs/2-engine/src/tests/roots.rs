//! An index whose root table changed is built ahead of the indexes that only
//! embed the row (issue #547): a writer reads its own row back from the
//! root index, and that read must not wait for the fan-out.
//!
//! `users` is the root index; every other index embeds a `users` row. Builds
//! of the embedding indexes wait on a semaphore the test feeds, so "the
//! fan-out is still building" is a state the test holds for as long as it
//! likes. Every wait is bounded.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::{IndexName, Position, TableName};
use sink::Sink;
use source::RowKey;
use source::cdc::{ChangeCapture, Landed};
use source::document::{Document, DocumentBuilder, DocumentId};
use stream::{LaneKey, Stream};
use stream_channel::ChannelStream;
use tokio::sync::{Semaphore, mpsc};

use super::builders::{Gated, change, index_mapping, primary, row, start_observed};
use super::{MockSource, users, wait_for};
use crate::{BatchPolicy, IngestEngine, Level, SinkControl, SinkEngine, Stop};

/// How many documents of each embedding index one `users` row is in.
const FAN: i64 = 3;

fn index(name: &str) -> IndexName {
    IndexName::try_new(name).unwrap()
}

/// A change to `users` row `k` resolves to the `users` document `k` and to
/// [`FAN`] documents of every embedding index; one to `embedded` to the
/// embedding indexes' documents alone. A build of an embedding index waits
/// for one permit of `fan_out`.
#[derive(Debug)]
struct Embedding {
    embedding: Vec<IndexName>,
    fan_out: Semaphore,
    events: Mutex<Vec<String>>,
}

impl Embedding {
    fn new(embedding: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            embedding: embedding.iter().map(|name| index(name)).collect(),
            fan_out: Semaphore::new(0),
            events: Mutex::default(),
        })
    }

    fn indexes(&self) -> Vec<IndexName> {
        let mut indexes = self.embedding.clone();
        indexes.push(users());
        indexes.sort();
        indexes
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
        if table.as_ref() == "users" {
            ids.push(DocumentId {
                index: users(),
                key: row(*k),
            });
        }
        for index in &self.embedding {
            ids.extend((0..FAN).map(|i| DocumentId {
                index: index.clone(),
                key: row(k * 100 + i),
            }));
        }
        Ok(ids)
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        Ok(Document::Upsert {
            id: id.clone(),
            body: kernel::GenericValue::Null,
        })
    }

    async fn build_many(&self, ids: &[DocumentId]) -> source::Result<Vec<Document>> {
        let embedding = ids.first().filter(|id| id.index != users());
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
        _: usize,
    ) -> source::Result<Vec<RowKey>> {
        Ok(Vec::new())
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
/// landed one included, and only then is the change confirmed.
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
        .with_builds(2)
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
