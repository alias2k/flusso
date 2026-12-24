//! Where a write runs, and what a run that goes away leaves behind.
//!
//! A write of many documents runs on a task of its own, so the sink engine's
//! task goes on choosing, acknowledging and reporting while it renders, sends
//! and reads its answer. A write of a few documents is polled by the run
//! itself and costs no task. Whatever the size: a run that is dropped leaves
//! no write running, and a write that panics unwinds the run.
//!
//! Each test drives one engine over a real channel lane on paused time.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use kernel::{Envelope, GenericValue, IndexMapping, IndexName, Position, SinkName};
use sink::{Sink, WriteReport};
use stream::{Batch, LaneItem, LaneKey, Producer, Stream};
use stream_channel::ChannelStream;
use tokio::sync::mpsc;
use tokio::task::Id;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::registry::{LookupSpan, Registry};

use super::{mapping, sink_name, users};
use crate::sink_engine::Blame;
use crate::{Observer, Progress, Result, SinkControl, SinkEngine, Stage, StageTiming};

/// More documents than a write the run polls itself may hold.
const MANY: usize = 17;
/// The most documents of a write the run polls itself.
const FEW: usize = 16;

/// What a non-empty write saw of the task that ran it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Polls {
    first: Id,
    last: Id,
}

/// A sink that records the task each write was polled on, takes `takes`
/// before it answers, and panics on a document whose id starts with `panic`.
#[derive(Debug, Default)]
struct Watched {
    takes: Duration,
    polls: Mutex<Vec<Polls>>,
    started: AtomicUsize,
    returned: AtomicUsize,
    dropped: AtomicUsize,
    panics_at_once: AtomicBool,
    scopes: Mutex<Vec<Vec<&'static str>>>,
}

/// The spans a log line written here would carry, innermost first; none
/// without a subscriber that keeps spans.
fn span_scope() -> Vec<&'static str> {
    let Some(id) = tracing::Span::current().id() else {
        return Vec::new();
    };
    tracing::dispatcher::get_default(|dispatch| {
        let registry = dispatch.downcast_ref::<Registry>()?;
        let scope = registry.span(&id)?.scope();
        Some(scope.map(|span| span.name()).collect())
    })
    .unwrap_or_default()
}

struct CountsDrop<'a>(&'a AtomicUsize);

impl Drop for CountsDrop<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl Sink for Watched {
    async fn write(&self, envelopes: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        if envelopes.is_empty() {
            return Ok(WriteReport::clean());
        }
        let first = tokio::task::id();
        self.scopes.lock().unwrap().push(span_scope());
        self.started.fetch_add(1, Ordering::SeqCst);
        let _dropped = CountsDrop(&self.dropped);
        let panics = envelopes.iter().any(|e| e.id.starts_with("panic"));
        if panics && self.panics_at_once.load(Ordering::SeqCst) {
            panic!("the sink panicked at its first poll");
        }
        if !self.takes.is_zero() {
            tokio::time::sleep(self.takes).await;
        }
        if panics {
            panic!("the sink panicked on its own task");
        }
        self.polls.lock().unwrap().push(Polls {
            first,
            last: tokio::task::id(),
        });
        self.returned.fetch_add(1, Ordering::SeqCst);
        Ok(WriteReport::clean())
    }

    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }

    async fn mark_seeded(&self, _: &IndexName) -> sink::Result<()> {
        Ok(())
    }
}

/// How long each write was reported to take.
#[derive(Debug, Default)]
struct WriteTimes(Mutex<Vec<Duration>>);

impl Observer for WriteTimes {
    fn on_stage(&self, timing: StageTiming<'_>) {
        if timing.stage == Stage::Write {
            self.0.lock().unwrap().push(timing.elapsed);
        }
    }
}

struct Rig {
    sink: Arc<Watched>,
    times: Arc<WriteTimes>,
    engine: Arc<SinkEngine>,
    stream: Arc<ChannelStream>,
    producer: Box<dyn Producer<LaneItem>>,
    running: Option<tokio::task::JoinHandle<Result<()>>>,
}

impl Rig {
    fn new(sink: Watched) -> Self {
        let name: SinkName = sink_name("primary");
        let stream = Arc::new(ChannelStream::over(64, [users()], [name.clone()]));
        let producer = stream
            .lane(&LaneKey::new(users(), name.clone()))
            .unwrap()
            .producer;
        let sink = Arc::new(sink);
        let times = Arc::new(WriteTimes::default());
        let engine = Arc::new(
            SinkEngine::new(
                name.clone(),
                Arc::clone(&sink) as Arc<dyn Sink>,
                Arc::clone(&stream) as Arc<dyn Stream>,
                vec![IndexMapping {
                    index: users(),
                    ..mapping()
                }],
                Arc::new(Progress::of([users()], [name])),
            )
            .with_writes(4)
            .with_write_documents(1)
            .with_observer(Arc::clone(&times) as Arc<dyn Observer>),
        );
        engine.set_blame(Blame::Nobody);
        Self {
            sink,
            times,
            engine,
            stream,
            producer,
            running: None,
        }
    }

    /// Start the run; the id of its task.
    fn start(&mut self) -> Id {
        let engine = Arc::clone(&self.engine);
        let running = tokio::spawn(async move {
            let (_keep, mut control) = mpsc::channel::<SinkControl>(1);
            engine.run(&mut control).await
        });
        let id = running.id();
        self.running = Some(running);
        id
    }

    /// Publish one live item of `documents` documents named after `prefix`.
    async fn publish(&self, prefix: &str, documents: usize, position: u64) {
        let envelopes: Vec<Envelope> = (0..documents)
            .map(|n| {
                Envelope::upsert(
                    users(),
                    format!("{prefix}-{n}"),
                    GenericValue::Map(BTreeMap::new()),
                    Some(Position::new(position)),
                    chrono::Utc::now(),
                )
            })
            .collect();
        self.producer
            .publish(LaneItem::Batch(Batch {
                key: Some(stream::ItemKey::new(position)),
                position: Some(Position::new(position)),
                envelopes: envelopes.into(),
                ..Default::default()
            }))
            .await
            .unwrap();
    }

    fn polls(&self) -> Vec<Polls> {
        self.sink.polls.lock().unwrap().clone()
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        if let Some(running) = self.running.take() {
            running.abort();
        }
    }
}

fn alive_tasks() -> usize {
    tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks()
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(1)).await;
}

#[tokio::test(start_paused = true)]
async fn a_write_of_many_documents_is_never_polled_on_the_runs_task() {
    let mut rig = Rig::new(Watched::default());
    let run = rig.start();
    rig.publish("a", MANY, 1).await;
    settle().await;
    let polls = rig.polls();
    assert_eq!(polls.len(), 1);
    assert_ne!(polls[0].first, run, "its first poll ran on the run's task");
    assert_eq!(polls[0].first, polls[0].last);
    assert!(rig.stream.is_idle());
}

/// At the default log level the write's own span is off, and what the sink
/// logs is told apart by the run's span alone.
#[tokio::test(start_paused = true)]
async fn a_write_on_its_own_task_logs_under_the_runs_span() {
    let subscriber = tracing_subscriber::registry().with(tracing::level_filters::LevelFilter::INFO);
    let _logging = tracing::subscriber::set_default(subscriber);
    let mut rig = Rig::new(Watched::default());
    rig.start();
    rig.publish("a", MANY, 1).await;
    rig.publish("b", FEW, 2).await;
    settle().await;
    assert_eq!(
        *rig.sink.scopes.lock().unwrap(),
        vec![vec!["sink.run"], vec!["sink.run"]]
    );
}

#[tokio::test(start_paused = true)]
async fn a_small_write_is_polled_by_the_run_and_costs_no_task() {
    let mut rig = Rig::new(Watched {
        takes: Duration::from_millis(50),
        ..Watched::default()
    });
    let run = rig.start();
    settle().await;
    let before = alive_tasks();
    rig.publish("a", FEW, 1).await;
    rig.publish("b", 1, 2).await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(rig.sink.started.load(Ordering::SeqCst), 2);
    assert_eq!(alive_tasks(), before);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        rig.polls(),
        vec![
            Polls {
                first: run,
                last: run
            };
            2
        ]
    );
    assert!(rig.stream.is_idle());
}

/// Small and large writes in flight when the run is dropped: each is dropped
/// unfinished, none returns later, and no task of theirs stays alive.
#[tokio::test(start_paused = true)]
async fn a_dropped_run_leaves_no_write_running() {
    let mut rig = Rig::new(Watched {
        takes: Duration::from_secs(10),
        ..Watched::default()
    });
    settle().await;
    let before = alive_tasks();
    rig.start();
    rig.publish("a", MANY, 1).await;
    rig.publish("b", 1, 2).await;
    rig.publish("c", MANY, 3).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(rig.sink.started.load(Ordering::SeqCst), 3);
    assert_eq!(
        alive_tasks(),
        before + 3,
        "the run and its two large writes"
    );

    let running = rig.running.take().unwrap();
    running.abort();
    assert!(running.await.unwrap_err().is_cancelled());
    tokio::time::sleep(Duration::from_secs(60)).await;

    assert_eq!(rig.sink.dropped.load(Ordering::SeqCst), 3);
    assert_eq!(rig.sink.returned.load(Ordering::SeqCst), 0);
    assert_eq!(alive_tasks(), before);
    assert!(
        !rig.stream.is_idle(),
        "nothing of a dropped write is acknowledged"
    );
}

/// A write that panics on its own task unwinds the run with the same panic,
/// after which no other write of the run stays running.
#[tokio::test(start_paused = true)]
async fn a_write_panicking_on_its_own_task_panics_the_run() {
    let mut rig = Rig::new(Watched {
        takes: Duration::from_millis(50),
        ..Watched::default()
    });
    settle().await;
    let before = alive_tasks();
    rig.start();
    rig.publish("slow", MANY, 1).await;
    rig.publish("panic", MANY, 2).await;
    rig.publish("panic-small", 1, 3).await;
    let error = rig.running.take().unwrap().await.unwrap_err();
    let panic = error.into_panic();
    assert_eq!(
        panic.downcast_ref::<&str>().copied(),
        Some("the sink panicked on its own task")
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(alive_tasks(), before);
    assert!(!rig.stream.is_idle());
}

#[tokio::test(start_paused = true)]
async fn a_small_write_panicking_at_its_first_poll_panics_the_run() {
    let sink = Watched::default();
    sink.panics_at_once.store(true, Ordering::SeqCst);
    let mut rig = Rig::new(sink);
    rig.start();
    rig.publish("panic", 1, 1).await;
    let error = rig.running.take().unwrap().await.unwrap_err();
    assert_eq!(
        error.into_panic().downcast_ref::<&str>().copied(),
        Some("the sink panicked at its first poll")
    );
}

/// Two writes on tasks of their own at once: each is reported once, with
/// the time from its grant to its answer.
#[tokio::test(start_paused = true)]
async fn a_write_on_its_own_task_reports_the_time_it_took() {
    let mut rig = Rig::new(Watched {
        takes: Duration::from_millis(50),
        ..Watched::default()
    });
    rig.start();
    rig.publish("warm", MANY, 1).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    rig.publish("a", MANY, 2).await;
    rig.publish("b", MANY, 3).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(rig.stream.is_idle());
    let times: Vec<Duration> = rig
        .times
        .0
        .lock()
        .unwrap()
        .iter()
        .copied()
        .filter(|took| !took.is_zero())
        .collect();
    assert_eq!(times, vec![Duration::from_millis(50); 3]);
}
