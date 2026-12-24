//! The reader's rules (R1, R2, R7–R9 of ADR 0012 stage 8a's slice 6a), on
//! paused time, each test bounded so a broken rule fails instead of hanging.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::BoxStream;
use kernel::{ColumnName, GenericValue, IndexName, SinkName, TableName};
use source::RowKey;
use source::cdc::Landed;
use source::document::Document;
use stream::LaneKey;

use super::*;
use crate::Level;
use crate::ingest::together::together;
use crate::observer::ReaderBound;
use crate::observer::{NoopObserver, Observer};

const LIMIT: Duration = Duration::from_secs(5);

fn users() -> IndexName {
    IndexName::try_new("users").unwrap()
}

fn orders() -> IndexName {
    IndexName::try_new("orders").unwrap()
}

fn key(id: i64) -> RowKey {
    RowKey(vec![(
        ColumnName::try_new("id").unwrap(),
        GenericValue::BigInt(id),
    )])
}

fn id_of(key: &RowKey) -> i64 {
    match key.0.first().map(|(_, value)| value) {
        Some(GenericValue::BigInt(id)) => *id,
        _ => -1,
    }
}

fn change(id: i64) -> source::Result<LiveChange> {
    Ok((
        Position::new(id as u64),
        ChangeEvent::Upsert {
            table: TableName::try_new("users").unwrap(),
            key: key(id),
            before: None,
            after: None,
        },
    ))
}

/// Progress over `users` and `orders`, one sink.
fn progress() -> Arc<Progress> {
    let sink = SinkName::try_new("primary").unwrap();
    Arc::new(Progress::new([
        LaneKey::new(users(), sink.clone()),
        LaneKey::new(orders(), sink),
    ]))
}

/// Resolves change `id` to `id`'s document: `users` for even ids, `orders`
/// for odd ones, an index with no lane for ids of 1000 and up. Requests
/// `stop` when resolving `stop_at`, fails on `fail_at`, panics on
/// `panic_at`.
#[derive(Debug, Default)]
struct Resolver {
    stop_at: Option<(i64, Stop)>,
    fail_at: Option<i64>,
    panic_at: Option<i64>,
}

#[async_trait]
impl DocumentBuilder for Resolver {
    async fn resolve(
        &self,
        _: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        let id = id_of(key);
        if let Some((at, stop)) = &self.stop_at
            && *at == id
        {
            stop.request();
        }
        if self.fail_at == Some(id) {
            return Err(source::SourceError::Connection("resolve failed".to_owned()));
        }
        assert!(self.panic_at != Some(id), "resolve panicked");
        let index = if id >= 1000 {
            IndexName::try_new("elsewhere").unwrap()
        } else if id % 2 == 0 {
            users()
        } else {
            orders()
        };
        Ok(vec![DocumentId {
            index,
            key: key.clone(),
        }])
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        Ok(Document::Delete { id: id.clone() })
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        Vec::new()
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

/// A stream of `ids`, every change ready at once, then open (pending) or
/// ended.
fn stream_of(ids: &[i64], open: bool) -> LiveStream {
    let ready = futures::stream::iter(ids.iter().map(|id| change(*id)).collect::<Vec<_>>());
    if open {
        Box::pin(ready.chain(futures::stream::pending()))
    } else {
        Box::pin(ready)
    }
}

/// The reader run as the engine runs it (§3.8, review round 3): its future
/// beside a builder that only waits for its end, the stop watched once
/// ([`together`]), all on a task of its own so a test drives it from outside.
/// Dropped, the task is aborted.
struct ReaderTask(tokio::task::JoinHandle<Result<Ended>>);

impl ReaderTask {
    fn spawn(reader: Reader, live: LiveStream) -> Self {
        let stop = reader.stop.clone();
        let (reading, mut end) = reading(reader, live);
        Self(tokio::spawn(async move {
            together(
                reading,
                async move { end.join().await },
                Vec::<std::future::Pending<()>>::new(),
                async move {
                    stop.requested().await;
                },
            )
            .await
        }))
    }

    /// The reader's end, or its panic resumed here.
    async fn join(&mut self) -> Result<Ended> {
        match (&mut self.0).await {
            Ok(ended) => ended,
            Err(error) => std::panic::resume_unwind(error.into_panic()),
        }
    }
}

impl Drop for ReaderTask {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct Started {
    task: ReaderTask,
    runs: mpsc::UnboundedReceiver<Run>,
    progress: Arc<Progress>,
    lead: Arc<Lead>,
    stop: Stop,
}

fn start(
    live: LiveStream,
    resolver: Resolver,
    max_changes: usize,
    max: MaxWaiting,
    stop: Stop,
    handing: Option<Box<dyn Fn(&Run) + Send + Sync>>,
    progress: Arc<Progress>,
) -> Started {
    let (reader, runs, lead) = reader(resolver, max_changes, max, &stop, handing, &progress);
    let task = ReaderTask::spawn(reader, live);
    Started {
        task,
        runs,
        progress,
        lead,
        stop,
    }
}

/// A reader of `max_changes` per run under `max`, and the receiving end of
/// its runs.
fn reader(
    resolver: Resolver,
    max_changes: usize,
    max: MaxWaiting,
    stop: &Stop,
    handing: Option<Box<dyn Fn(&Run) + Send + Sync>>,
    progress: &Arc<Progress>,
) -> (Reader, mpsc::UnboundedReceiver<Run>, Arc<Lead>) {
    let (sender, runs) = mpsc::unbounded_channel();
    let lead = Lead::new(max, progress.changes_read());
    let reader = Reader {
        resolver: Arc::new(resolver),
        progress: Arc::clone(progress),
        observer: Arc::new(NoopObserver),
        stop: stop.clone(),
        batch: BatchPolicy {
            max_changes,
            max_delay: Duration::from_secs(60),
        },
        lead: Arc::clone(&lead),
        runs: vec![(IndexName::try_new("users").unwrap(), sender)],
        states: None,
        roots: Vec::new(),
        handing,
        checked: None,
    };
    (reader, runs, lead)
}

fn plenty() -> MaxWaiting {
    MaxWaiting {
        per_index: 1000,
        total: 1000,
    }
}

/// Let the reader run until it waits.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(10)).await;
}

fn last(run: &Run) -> Position {
    run.changes.last().unwrap().0
}

fn received(runs: &mut mpsc::UnboundedReceiver<Run>) -> Vec<Run> {
    let mut received = Vec::new();
    while let Ok(run) = runs.try_recv() {
        received.push(run);
    }
    received
}

/// R1: whatever the builder receives of a run is already marked and
/// counted: at the hand-over every document of the run waits and the read
/// count includes it.
#[tokio::test(start_paused = true)]
async fn a_run_is_marked_and_counted_before_it_is_handed_over() {
    let progress = progress();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handing = {
        let progress = Arc::clone(&progress);
        let seen = Arc::clone(&seen);
        Box::new(move |run: &Run| {
            seen.lock()
                .unwrap()
                .push((progress.waiting(), progress.changes_read(), run.read));
        }) as Box<dyn Fn(&Run) + Send + Sync>
    };
    let mut started = start(
        stream_of(&[0, 1, 2], false),
        Resolver::default(),
        10,
        plenty(),
        Stop::new(),
        Some(handing),
        progress,
    );
    let ended = tokio::time::timeout(LIMIT, started.task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(ended.stream_ended);
    assert_eq!(*seen.lock().unwrap(), [(3, 3, 3)]);
    let runs = received(&mut started.runs);
    assert_eq!(runs.len(), 1, "three ready changes are one run");
    assert_eq!(
        (last(&runs[0]), runs[0].changes.len()),
        (Position::new(2), 3)
    );
}

/// R2: one index's waiting documents stop the reading at the per-index
/// bound; a take (the builder's grant) lets it read on, up to the bound
/// again.
#[tokio::test(start_paused = true)]
async fn the_reader_waits_at_the_lead_per_index_and_resumes_after_a_take() {
    let mut started = start(
        stream_of(&[0, 2, 4, 6, 8], true),
        Resolver::default(),
        1,
        MaxWaiting {
            per_index: 2,
            total: 100,
        },
        Stop::new(),
        None,
        progress(),
    );
    settle().await;
    assert_eq!(
        started.progress.changes_read(),
        2,
        "users has two documents waiting"
    );
    let first = received(&mut started.runs);
    started
        .progress
        .take_through(&users(), last(&first[0]), &|_| false)
        .unwrap();
    started.lead.granted(first[0].read);
    settle().await;
    assert_eq!(
        started.progress.changes_read(),
        3,
        "one taken, one more read"
    );
    drop(started.task);
}

/// R2: every index's waiting documents together stop the reading at the
/// total bound, also once the changes read are granted (as a grant that the
/// budget left deferring everything would).
#[tokio::test(start_paused = true)]
async fn the_reader_waits_at_the_lead_over_every_index() {
    let mut started = start(
        stream_of(&[0, 1, 2, 3, 4, 5], true),
        Resolver::default(),
        1,
        MaxWaiting {
            per_index: 100,
            total: 3,
        },
        Stop::new(),
        None,
        progress(),
    );
    settle().await;
    assert_eq!(started.progress.changes_read(), 3);
    assert_eq!(started.progress.waiting(), 3);
    let runs = received(&mut started.runs);
    started.lead.granted(runs[2].read);
    settle().await;
    assert_eq!(
        started.progress.changes_read(),
        3,
        "three documents still wait: the reading stays stopped"
    );
}

/// R2 for changes that build nothing: documents of an index with no lane
/// never wait and pin nothing, but the changes read ahead of the grants
/// still stop the reading at the total bound, until a grant moves past them.
/// Routed, they need nothing more to be confirmed (stage 8a slice 6b-1a).
#[tokio::test(start_paused = true)]
async fn changes_that_build_nothing_still_count_toward_the_lead() {
    let mut started = start(
        stream_of(&[1000, 1001, 1002, 1003], true),
        Resolver::default(),
        1,
        MaxWaiting {
            per_index: 100,
            total: 2,
        },
        Stop::new(),
        None,
        progress(),
    );
    settle().await;
    assert_eq!(started.progress.changes_read(), 2);
    assert_eq!(started.progress.waiting(), 0, "no lane, nothing waits");
    assert_eq!(
        started.progress.landed(),
        source::cdc::Landed::Through(Position::new(1001)),
        "routed, and nothing to build"
    );
    let runs = received(&mut started.runs);
    started.lead.granted(runs[1].read);
    settle().await;
    assert_eq!(started.progress.changes_read(), 4);
}

/// R7: a stop while the reader waits at its lead ends it at once, with the
/// stream handed back.
#[tokio::test(start_paused = true)]
async fn a_stop_while_the_reader_waits_at_its_lead_ends_it() {
    let mut started = start(
        stream_of(&[0, 2, 4], true),
        Resolver::default(),
        1,
        MaxWaiting {
            per_index: 1,
            total: 100,
        },
        Stop::new(),
        None,
        progress(),
    );
    settle().await;
    started.stop.request();
    let ended = tokio::time::timeout(LIMIT, started.task.join())
        .await
        .expect("the stop ends the wait")
        .unwrap();
    assert!(!ended.stream_ended);
    assert_eq!(started.progress.changes_read(), 1);
}

/// R7: a stop in the middle of a run cuts it there; what was read is marked,
/// counted and handed over before the reader ends, and nothing more is read.
#[tokio::test(start_paused = true)]
async fn a_stop_mid_run_hands_over_what_the_reader_read() {
    let stop = Stop::new();
    let mut started = start(
        stream_of(&[0, 2, 4, 6, 8], true),
        Resolver {
            stop_at: Some((4, stop.clone())),
            ..Resolver::default()
        },
        100,
        plenty(),
        stop,
        None,
        progress(),
    );
    let ended = tokio::time::timeout(LIMIT, started.task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(!ended.stream_ended);
    let runs = received(&mut started.runs);
    assert_eq!(runs.len(), 1);
    assert_eq!(
        (last(&runs[0]), runs[0].changes.len()),
        (Position::new(4), 3)
    );
    assert_eq!(started.progress.waiting(), 3);
    assert!(
        started.runs.recv().await.is_none(),
        "the channel closed with the reader"
    );
}

/// R9: a resolve error ends the reader with it; the run it was reading is
/// not handed over (the replay reads it again).
#[tokio::test(start_paused = true)]
async fn a_resolve_error_ends_the_reader_with_it() {
    let mut started = start(
        stream_of(&[0, 2, 4], true),
        Resolver {
            fail_at: Some(2),
            ..Resolver::default()
        },
        100,
        plenty(),
        Stop::new(),
        None,
        progress(),
    );
    let ended = tokio::time::timeout(LIMIT, started.task.join())
        .await
        .unwrap();
    assert!(matches!(ended, Err(EngineError::Source(_))));
    assert!(received(&mut started.runs).is_empty());
}

/// R9: a panic in the reader unwinds the task polling it (the engine run's,
/// in production).
#[tokio::test(start_paused = true)]
#[should_panic(expected = "resolve panicked")]
async fn a_reader_panic_unwinds_the_task_that_polls_it() {
    let mut started = start(
        stream_of(&[0, 2], true),
        Resolver {
            panic_at: Some(2),
            ..Resolver::default()
        },
        100,
        plenty(),
        Stop::new(),
        None,
        progress(),
    );
    let _ = tokio::time::timeout(LIMIT, started.task.join()).await;
}

/// A stream that records when it is dropped.
struct Watched(Arc<AtomicBool>);

impl Drop for Watched {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// R9: the reader is a future of the engine run, nothing spawned for it:
/// dropping the run's future drops the reader and its stream at once, with
/// nothing left to wait for.
#[tokio::test(start_paused = true)]
async fn dropping_the_run_drops_the_reader_and_its_stream_at_once() {
    let dropped = Arc::new(AtomicBool::new(false));
    let polled = Arc::new(AtomicUsize::new(0));
    let watched = Watched(Arc::clone(&dropped));
    let counter = Arc::clone(&polled);
    let live: BoxStream<'static, source::Result<LiveChange>> =
        Box::pin(futures::stream::poll_fn(move |_| {
            let _ = &watched;
            counter.fetch_add(1, Ordering::SeqCst);
            std::task::Poll::Pending
        }));
    let stop = Stop::new();
    let (reader, _runs, _lead) = reader(Resolver::default(), 1, plenty(), &stop, None, &progress());
    let (reading, mut end) = reading(reader, live);
    let mut run = Box::pin(together(
        reading,
        async move {
            let _ = end.join().await;
        },
        Vec::<std::future::Pending<()>>::new(),
        std::future::pending::<()>(),
    ));
    assert!(futures::poll!(run.as_mut()).is_pending());
    assert!(polled.load(Ordering::SeqCst) > 0, "the reader read");
    assert!(!dropped.load(Ordering::SeqCst));
    drop(run);
    assert!(
        dropped.load(Ordering::SeqCst),
        "the stream went with the run's future"
    );
}

/// R2 without a lost wake-up: a take landing between the reader finding its
/// lead reached and its wait still wakes it.
#[tokio::test(start_paused = true)]
async fn a_take_between_the_check_and_the_wait_still_wakes_the_reader() {
    a_take_at(Check::BeforeWaiting).await;
}

/// R2 without a lost wake-up on the fast path: a take landing after the
/// first check found the lead reached, before the wake-up is registered, is
/// seen by the check made once it is.
#[tokio::test(start_paused = true)]
async fn a_take_before_the_wake_up_is_registered_is_seen_by_the_check_after_it() {
    a_take_at(Check::BeforeRegistering).await;
}

/// Records each wait of the reader at its lead.
#[derive(Debug, Default)]
struct Waits(Mutex<Vec<ReaderBound>>);

impl Observer for Waits {
    fn on_reader_wait(&self, bound: ReaderBound, _: Option<&IndexName>, _: Duration) {
        self.0.lock().unwrap().push(bound);
    }
}

/// Review of #454, item 8: a wait the lead's first poll already ends (a take
/// before the wake-up is registered) stopped nothing and is not reported; one
/// that pended is.
#[tokio::test(start_paused = true)]
async fn only_a_wait_that_pended_is_reported() {
    assert_eq!(a_take_at(Check::BeforeRegistering).await, Vec::new());
    assert_eq!(
        a_take_at(Check::BeforeWaiting).await,
        vec![ReaderBound::PerIndex]
    );
}

/// One take, at `point`, then the stream's end: the reader must read on.
/// Returns the waits the reader reported.
async fn a_take_at(point: Check) -> Vec<ReaderBound> {
    let progress = progress();
    let (sender, mut runs) = mpsc::unbounded_channel();
    let lead = Lead::new(
        MaxWaiting {
            per_index: 1,
            total: 100,
        },
        0,
    );
    let checked = {
        let progress = Arc::clone(&progress);
        let lead = Arc::clone(&lead);
        let once = AtomicBool::new(false);
        Box::new(move |at: Check| {
            if at == point && !once.swap(true, Ordering::SeqCst) {
                let taken = progress
                    .take_through(&users(), Position::new(0), &|_| false)
                    .unwrap();
                assert_eq!(taken.ids.len(), 1);
                lead.granted(1);
            }
        }) as Box<dyn Fn(Check) + Send + Sync>
    };
    let waits = Arc::new(Waits::default());
    let mut task = ReaderTask::spawn(
        Reader {
            resolver: Arc::new(Resolver::default()),
            progress: Arc::clone(&progress),
            observer: Arc::clone(&waits) as Arc<dyn Observer>,
            stop: Stop::new(),
            batch: BatchPolicy {
                max_changes: 1,
                max_delay: Duration::from_secs(60),
            },
            lead,
            runs: vec![(IndexName::try_new("users").unwrap(), sender)],
            states: None,
            roots: Vec::new(),
            handing: None,
            checked: Some(checked),
        },
        stream_of(&[0], false),
    );
    let ended = tokio::time::timeout(LIMIT, task.join())
        .await
        .expect("the take woke the reader")
        .unwrap();
    assert!(ended.stream_ended, "it read on to the stream's end");
    assert_eq!(received(&mut runs).len(), 1);
    let waits = waits.0.lock().unwrap().clone();
    waits
}

/// R9 and `changes_captured`: a run an error cuts is not handed over, but
/// its changes still count as read, the failing one included, as `main`
/// counted each change as it read it.
#[tokio::test(start_paused = true)]
async fn a_run_cut_by_an_error_still_counts_its_changes_read() {
    let mut started = start(
        stream_of(&[0, 2, 4], true),
        Resolver {
            fail_at: Some(4),
            ..Resolver::default()
        },
        100,
        plenty(),
        Stop::new(),
        None,
        progress(),
    );
    let ended = tokio::time::timeout(LIMIT, started.task.join())
        .await
        .unwrap();
    assert!(ended.is_err());
    assert_eq!(started.progress.changes_read(), 3);
    assert_eq!(started.progress.waiting(), 0, "nothing marked");
}

/// D1 (stage 8a slice 6b-1a): the reader raises what it routed only after
/// the run's marks and its count, so a lane that answers through a routed
/// change never misses one of its documents. A listener runs as `routed`
/// moves; each time it sees the run's three documents waiting and counted.
#[tokio::test(start_paused = true)]
async fn routed_moves_only_after_the_runs_marks() {
    let progress = progress();
    let seen = Arc::new(Mutex::new(Vec::new()));
    {
        let watched = Arc::clone(&progress);
        let seen = Arc::clone(&seen);
        progress.on_registered(Arc::new(move || {
            let orders = LaneKey::new(orders(), SinkName::try_new("primary").unwrap());
            seen.lock().unwrap().push((
                watched.waiting(),
                watched.changes_read(),
                watched.lane(&orders, crate::Level::Applied),
            ));
        }));
    }
    let mut started = start(
        stream_of(&[0, 2, 4], false),
        Resolver::default(),
        10,
        plenty(),
        Stop::new(),
        None,
        Arc::clone(&progress),
    );
    let ended = tokio::time::timeout(LIMIT, started.task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(ended.stream_ended);
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty(), "routed moved");
    for (waiting, read, orders) in seen.iter() {
        assert_eq!((*waiting, *read), (3, 3), "{seen:?}");
        assert_eq!(*orders, Some(Landed::Through(Position::new(4))));
    }
}

/// D2 (stage 8a slice 6b-1a): a run cut by an error before its marks is
/// counted as read and never marked, so no sink counts it before the next
/// run's first live grant: not while the engine waits to restart, nor after.
#[tokio::test(start_paused = true)]
async fn a_run_cut_before_its_marks_counts_no_sooner_than_the_first_grant() {
    let progress = progress();
    let mut started = start(
        stream_of(&[0, 2, 4], true),
        Resolver {
            fail_at: Some(4),
            ..Resolver::default()
        },
        100,
        plenty(),
        Stop::new(),
        None,
        Arc::clone(&progress),
    );
    let ended = tokio::time::timeout(LIMIT, started.task.join())
        .await
        .unwrap();
    assert!(ended.is_err());
    assert_eq!(progress.changes_read(), 3);
    let sink = SinkName::try_new("primary").unwrap();
    assert_eq!(
        progress.committed(&sink),
        0,
        "the engine restarts after a backoff: none of the three counts meanwhile"
    );
    progress.forget_all();
    assert_eq!(progress.committed(&sink), 0, "none of the three was built");
}

/// I2 (6b-1c): with a builder per index each is handed only the changes
/// that touched its index, each change with its read number, and a change
/// touching no index with a builder (`elsewhere`) goes to no builder. A
/// builder whose index a run left untouched is handed nothing for it.
#[tokio::test(start_paused = true)]
async fn an_untouched_index_is_handed_nothing() {
    let progress = progress();
    let (to_users, mut users_runs) = mpsc::unbounded_channel();
    let (to_orders, mut orders_runs) = mpsc::unbounded_channel();
    let mut task = ReaderTask::spawn(
        Reader {
            resolver: Arc::new(Resolver::default()),
            progress: Arc::clone(&progress),
            observer: Arc::new(NoopObserver),
            stop: Stop::new(),
            batch: BatchPolicy {
                max_changes: 10,
                max_delay: Duration::from_secs(60),
            },
            lead: Lead::over(plenty(), 0, 2),
            runs: vec![(users(), to_users), (orders(), to_orders)],
            states: None,
            roots: Vec::new(),
            handing: None,
            checked: None,
        },
        stream_of(&[0, 2, 1000, 4], false),
    );
    let ended = tokio::time::timeout(LIMIT, task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(ended.stream_ended);
    let users_got: Vec<(u64, u64)> = received(&mut users_runs)
        .iter()
        .flat_map(|run| run.changes.iter().map(|(at, _, read)| (at.seq, *read)))
        .collect();
    assert_eq!(users_got, [(0, 1), (2, 2), (4, 4)]);
    assert!(
        received(&mut orders_runs).is_empty(),
        "no change touched orders"
    );
    assert_eq!(progress.changes_read(), 4, "every change counts read");
}

/// 6b-2's lead over `orders` (queue 0) and `users` (queue 1): two documents
/// per index, a hundred in all, `pending` for exempt indexes.
fn exempting(pending: usize) -> Arc<Lead> {
    Lead::exempting(
        MaxWaiting {
            per_index: 2,
            total: 100,
        },
        0,
        vec![orders(), users()],
        pending,
        Arc::new(crate::ingest::outstanding::Outstanding::new([
            orders(),
            users(),
        ])),
        Arc::new(ExemptionLog::new([orders(), users()])),
        Arc::new(crate::IndexStates::new([orders(), users()])),
    )
}

/// `count` documents of `index` waiting, from `from`.
fn mark_docs(progress: &Progress, index: IndexName, from: i64, count: i64) {
    progress.mark_reads((from..from + count).map(|n| {
        (
            DocumentId {
                index: index.clone(),
                key: key(n),
            },
            Position::new(n as u64),
            1,
        )
    }));
}

/// I8 (6b-2): an index at its cap stops the reading unless its builder is
/// held; held, it is exempt, and the other index still counts.
#[test]
fn an_index_at_its_cap_is_exempt_only_while_its_builder_is_held() {
    let progress = progress();
    let lead = exempting(1000);
    mark_docs(&progress, orders(), 0, 2);
    assert!(lead.reached(&progress), "orders at its cap, not held");
    lead.hold(0, true);
    assert!(!lead.reached(&progress), "orders held at its cap: exempt");
    mark_docs(&progress, orders(), 10, 5);
    assert!(
        !lead.reached(&progress),
        "an exempt index has no per-index cap"
    );
    mark_docs(&progress, users(), 100, 2);
    assert!(lead.reached(&progress), "users is not exempt");
}

/// I8: the latch clears when fewer than `max_waiting_per_index` wait; until
/// then an index no longer held may drain but not grow, and once cleared it
/// paces the reading at its cap again.
#[test]
fn an_exemption_ends_below_max_waiting_per_index() {
    let progress = progress();
    let lead = exempting(1000);
    mark_docs(&progress, orders(), 0, 3);
    lead.hold(0, true);
    assert!(!lead.reached(&progress));
    lead.hold(0, false);
    assert!(
        lead.reached(&progress),
        "released with three waiting: still latched, but it may not grow past three"
    );
    progress.take(&orders(), 2, &|_| false).unwrap();
    assert!(!lead.reached(&progress), "one waits: below the cap");
    mark_docs(&progress, orders(), 10, 1);
    assert!(
        lead.reached(&progress),
        "the latch cleared below the cap: two waiting and not held stop the reading"
    );
}

/// I6 (6b-2): the exempt indexes together stop the reading for every index
/// at `max_pending_documents`.
#[test]
fn exempt_documents_stop_the_reading_only_at_max_pending_documents() {
    let progress = progress();
    let lead = exempting(5);
    lead.hold(0, true);
    mark_docs(&progress, orders(), 0, 4);
    assert!(!lead.reached(&progress), "four exempt documents of five");
    mark_docs(&progress, orders(), 10, 1);
    assert!(lead.reached(&progress), "five: every index stops");
}

/// I6: an exempt index's documents count toward no other bound: `users`
/// alone decides the total.
#[test]
fn exempt_documents_count_toward_no_other_bound() {
    let progress = progress();
    let lead = Lead::exempting(
        MaxWaiting {
            per_index: 2,
            total: 3,
        },
        0,
        vec![orders(), users()],
        1000,
        Arc::new(crate::ingest::outstanding::Outstanding::new([
            orders(),
            users(),
        ])),
        Arc::new(ExemptionLog::new([orders(), users()])),
        Arc::new(crate::IndexStates::new([orders(), users()])),
    );
    lead.hold(0, true);
    mark_docs(&progress, orders(), 0, 20);
    mark_docs(&progress, users(), 100, 1);
    assert!(!lead.reached(&progress), "users' one document of three");
}

/// D4: holding a builder wakes a reader waiting at its index's cap, which
/// latches it and reads on with nothing else in flight.
#[test]
fn holding_a_builder_wakes_a_reader_waiting_at_its_cap() {
    let lead = exempting(1000);
    let woken = Arc::new(AtomicBool::new(false));
    let waker = futures::task::waker(Arc::new(Flag(Arc::clone(&woken))));
    lead.taken.register(&waker);
    lead.waiting.store(true, Ordering::Relaxed);
    lead.hold(0, true);
    assert!(woken.load(Ordering::SeqCst), "the reader was woken");
}

struct Flag(Arc<AtomicBool>);

impl futures::task::ArcWake for Flag {
    fn wake_by_ref(arc_self: &Arc<Self>) {
        arc_self.0.store(true, Ordering::SeqCst);
    }
}

/// I8 (review of #452): an exempt index whose hold ended may drain but not
/// grow: frozen at the count it had when it stopped growing, it stops the
/// reading at that count, lets it go on below it, and paces it at its cap
/// once it drains there.
#[test]
fn an_exempt_index_whose_hold_ends_may_drain_but_not_grow() {
    let progress = progress();
    let lead = exempting(1000);
    mark_docs(&progress, orders(), 0, 5);
    lead.hold(0, true);
    assert!(!lead.reached(&progress), "held with five: exempt");
    lead.hold(0, false);
    assert!(
        lead.reached(&progress),
        "not held: five is as far as it may go"
    );
    progress.take(&orders(), 1, &|_| false).unwrap();
    assert!(
        !lead.reached(&progress),
        "four: below where it stopped growing"
    );
    mark_docs(&progress, orders(), 10, 1);
    assert!(lead.reached(&progress), "five again: no further");
}

/// I8 (review of #452): the exemption is there so other indexes keep going.
/// With every index held (a whole sink down) no index becomes exempt, and an
/// exempt one stops growing; once another index is let go, it grows again.
#[test]
fn no_index_grows_exempt_while_every_index_is_held() {
    let progress = progress();
    let lead = exempting(1000);
    lead.hold(0, true);
    lead.hold(1, true);
    mark_docs(&progress, orders(), 0, 2);
    assert!(
        lead.reached(&progress),
        "every index held: orders at its cap stops the reading"
    );
    lead.hold(1, false);
    assert!(
        !lead.reached(&progress),
        "users is let go: orders is exempt"
    );
    mark_docs(&progress, orders(), 10, 3);
    lead.hold(1, true);
    assert!(
        lead.reached(&progress),
        "users held again: orders stops growing at five"
    );
    lead.hold(1, false);
    assert!(
        !lead.reached(&progress),
        "and grows again once users is let go"
    );
}

/// A hold ending wakes a reader waiting at a cap: with every index held it
/// may be the moment the exemption applies again.
#[test]
fn a_hold_ending_wakes_a_reader_waiting_at_a_cap() {
    let lead = exempting(1000);
    lead.hold(1, true);
    let woken = Arc::new(AtomicBool::new(false));
    let waker = futures::task::waker(Arc::new(Flag(Arc::clone(&woken))));
    lead.taken.register(&waker);
    lead.waiting.store(true, Ordering::Relaxed);
    lead.hold(1, false);
    assert!(woken.load(Ordering::SeqCst), "the reader was woken");
}

/// What a test's subscriber writes, kept.
#[derive(Clone, Default)]
struct Lines(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    /// The last line logged that holds one of `lines`.
    fn last_of(&self, lines: &[&str]) -> Option<String> {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .rev()
            .find(|logged| lines.iter().any(|line| logged.contains(line)))
            .map(str::to_owned)
    }

    fn count(&self, line: &str) -> usize {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .matches(line)
            .count()
    }
}

/// Review of #452, corrected in round 2: an index hovering at its cap
/// latches and clears again and again; the pair of lines is logged at most
/// once a minute, the first always, and once the minute is over the current
/// state is logged at the next check if it differs from the last line.
#[tokio::test(start_paused = true)]
async fn an_index_hovering_at_its_cap_logs_each_kind_of_line_at_most_once_a_minute() {
    let lines = Lines::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer({
            let lines = lines.clone();
            move || lines.clone()
        })
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let progress = progress();
    let lead = exempting(1000);
    lead.hold(0, true);
    let flap = |from: usize, times: usize| {
        for n in from..from + times {
            mark_docs(&progress, orders(), 100 * n as i64, 2);
            assert!(!lead.reached(&progress), "held at its cap: exempt");
            lead.tick(&progress);
            progress.take(&orders(), 2, &|_| false).unwrap();
            assert!(!lead.reached(&progress), "below its cap: cleared");
            lead.tick(&progress);
        }
    };
    let (exempt, cleared) = ("exempt, so reading goes on", "no longer exempt");
    flap(0, 10);
    assert_eq!(
        (lines.count(exempt), lines.count(cleared)),
        (1, 0),
        "ten flaps in a minute: the first line only"
    );
    tokio::time::advance(Duration::from_secs(61)).await;
    lead.tick(&progress);
    assert_eq!(
        lines.count(cleared),
        1,
        "the minute over, the next tick logs the current state"
    );
    flap(10, 1);
    assert_eq!(
        (lines.count(exempt), lines.count(cleared)),
        (1, 1),
        "within the next minute"
    );
}

/// Review round 2 of #452: an index latched, cleared, then latched again
/// within the minute, and exempt for an hour: the last line logged must name
/// its current state (exempt), not the line before (no longer exempt).
#[tokio::test(start_paused = true)]
async fn the_last_line_logged_names_the_current_state_within_a_minute_of_a_change() {
    let lines = Lines::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer({
            let lines = lines.clone();
            move || lines.clone()
        })
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let progress = progress();
    let lead = exempting(1000);
    lead.hold(0, true);
    mark_docs(&progress, orders(), 0, 2);
    assert!(!lead.reached(&progress), "held at its cap: exempt");
    lead.tick(&progress);
    progress.take(&orders(), 2, &|_| false).unwrap();
    assert!(!lead.reached(&progress), "below its cap: cleared");
    lead.tick(&progress);
    tokio::time::advance(Duration::from_secs(5)).await;
    mark_docs(&progress, orders(), 100, 2);
    assert!(!lead.reached(&progress), "exempt again");
    for _ in 0..60 {
        tokio::time::advance(Duration::from_secs(1)).await;
        lead.tick(&progress);
        tokio::time::advance(Duration::from_secs(59)).await;
        assert!(!lead.reached(&progress), "still exempt");
    }
    let last = lines.last_of(&["exempt, so reading goes on", "no longer exempt"]);
    assert!(
        last.as_deref()
            .is_some_and(|line| line.contains("exempt, so reading goes on")),
        "exempt for an hour, the last line logged names it: {last:?}"
    );
}

/// Review round 3 of #452, cause (c): the reader stops at the first index
/// over its bound and decides nothing after it. The tick checks every line
/// anyway: `users` (after `orders` in queue order) drained below its cap
/// while `orders` holds the reading, and its last line names that.
#[tokio::test(start_paused = true)]
async fn an_index_after_one_over_its_bound_still_logs_its_state() {
    let lines = Lines::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer({
            let lines = lines.clone();
            move || lines.clone()
        })
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let progress = progress();
    let lead = exempting(1000);
    lead.hold(1, true);
    mark_docs(&progress, users(), 0, 2);
    assert!(!lead.reached(&progress), "users held at its cap: exempt");
    lead.tick(&progress);
    progress.take(&users(), 2, &|_| false).unwrap();
    mark_docs(&progress, orders(), 100, 2);
    assert!(lead.reached(&progress), "orders, not held, at its cap");
    tokio::time::advance(Duration::from_secs(61)).await;
    assert!(lead.reached(&progress), "orders still holds the reading");
    lead.tick(&progress);
    let last = lines.last_of(&["exempt, so reading goes on", "no longer exempt"]);
    assert!(
        last.as_deref()
            .is_some_and(|line| line.contains("no longer exempt") && line.contains("users")),
        "users drained a minute ago, its last line names it: {last:?}"
    );
}

/// The frozen state has its own line: an exempt index whose hold ends may
/// drain but not grow, and the line says so, not that reading goes on.
#[tokio::test(start_paused = true)]
async fn an_exempt_index_whose_hold_ends_logs_that_it_is_frozen() {
    let lines = Lines::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer({
            let lines = lines.clone();
            move || lines.clone()
        })
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    let progress = progress();
    let lead = exempting(1000);
    lead.hold(0, true);
    mark_docs(&progress, orders(), 0, 3);
    assert!(!lead.reached(&progress), "held at its cap: exempt");
    lead.tick(&progress);
    lead.hold(0, false);
    assert!(lead.reached(&progress), "its hold ended: frozen at 3");
    tokio::time::advance(Duration::from_secs(61)).await;
    lead.tick(&progress);
    let last = lines.last_of(&[
        "exempt, so reading goes on",
        "exempt index frozen",
        "no longer exempt",
    ]);
    assert!(
        last.as_deref()
            .is_some_and(|line| line.contains("exempt index frozen")),
        "frozen, the last line names it: {last:?}"
    );
}

/// Slice 7: the lead names the bound it is at, for
/// `flusso.reader.waits{bound}`. One builder: one index at its cap is
/// `per_index`; the indexes together at `max_waiting`, `total`; changes read
/// ahead of the oldest one queued, `changes`.
#[test]
fn the_lead_names_the_bound_it_is_at_with_one_builder() {
    let max = MaxWaiting {
        per_index: 3,
        total: 4,
    };
    let progress = progress();
    let lead = Lead::new(max, 0);
    assert_eq!(lead.reached_by(&progress).map(|(bound, _)| bound), None);
    mark_docs(&progress, users(), 0, 3);
    assert_eq!(
        lead.reached_by(&progress).map(|(bound, _)| bound),
        Some(ReaderBound::PerIndex)
    );
    progress.take(&users(), 1, &|_| false).unwrap();
    mark_docs(&progress, orders(), 100, 2);
    assert_eq!(progress.waiting(), 4);
    assert_eq!(
        lead.reached_by(&progress).map(|(bound, _)| bound),
        Some(ReaderBound::Total)
    );

    let progress = self::progress();
    let lead = Lead::new(max, 0);
    progress.read_changes(4);
    lead.routed(0, 1, 4);
    assert_eq!(
        lead.reached_by(&progress).map(|(bound, _)| bound),
        Some(ReaderBound::Changes)
    );
}

/// With the exemption: an index at its cap and not exempt is `per_index`;
/// exempt ones together at `max_pending_documents`, `pending`.
#[test]
fn the_lead_names_the_pending_cap_and_a_cap_per_index() {
    let progress = progress();
    let lead = exempting(4);
    mark_docs(&progress, orders(), 0, 2);
    assert_eq!(
        lead.reached_by(&progress).map(|(bound, _)| bound),
        Some(ReaderBound::PerIndex),
        "not held: not exempt"
    );
    lead.hold(0, true);
    assert_eq!(
        lead.reached_by(&progress).map(|(bound, _)| bound),
        None,
        "held: exempt"
    );
    mark_docs(&progress, orders(), 100, 2);
    assert_eq!(
        lead.reached_by(&progress).map(|(bound, _)| bound),
        Some(ReaderBound::Pending),
        "four exempt documents: the pending cap"
    );
}

/// Resolves every change to one `orders` and one `users` document.
#[derive(Debug)]
struct Both;

#[async_trait]
impl DocumentBuilder for Both {
    async fn resolve(
        &self,
        _: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        Ok([orders(), users()]
            .into_iter()
            .map(|index| DocumentId {
                index,
                key: key.clone(),
            })
            .collect())
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        Ok(Document::Delete { id: id.clone() })
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        Vec::new()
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

/// A reader over `orders` (queue 0) and `users` (queue 1), every change (to
/// the `users` table) touching both, with each index's root table `roots`.
#[allow(clippy::type_complexity)]
fn reader_of_both(
    roots: Vec<Option<TableName>>,
) -> (
    Reader,
    mpsc::UnboundedReceiver<Run>,
    mpsc::UnboundedReceiver<Run>,
) {
    let (to_orders, orders_runs) = mpsc::unbounded_channel();
    let (to_users, users_runs) = mpsc::unbounded_channel();
    let reader = Reader {
        resolver: Arc::new(Both),
        progress: progress(),
        observer: Arc::new(NoopObserver),
        stop: Stop::new(),
        batch: BatchPolicy {
            max_changes: 10,
            max_delay: Duration::from_secs(60),
        },
        lead: Lead::over(plenty(), 0, 2),
        runs: vec![(orders(), to_orders), (users(), to_users)],
        states: None,
        roots,
        handing: None,
        checked: None,
    };
    (reader, orders_runs, users_runs)
}

/// Issue #547: the slice of the index whose own root table changed is
/// handed over first, marked `own`, and the other index's only once the
/// task's woken futures were polled: its builder asks the gate first. Every
/// document of the run is marked before either.
#[tokio::test(start_paused = true)]
async fn the_index_whose_root_table_changed_is_handed_its_slice_a_poll_ahead() {
    let table = |name: &str| Some(TableName::try_new(name).unwrap());
    let (reader, mut orders_runs, mut users_runs) =
        reader_of_both(vec![table("orders"), table("users")]);
    let progress = Arc::clone(&reader.progress);
    let mut reading = std::pin::pin!(reader.run(stream_of(&[0, 1], true)));

    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_users = received(&mut users_runs);
    assert_eq!(to_users.len(), 1);
    assert!(to_users.iter().all(|run| run.own == Some(2)));
    assert!(
        received(&mut orders_runs).is_empty(),
        "orders only embeds the row: its slice waits a poll"
    );
    assert_eq!(progress.waiting_on(&orders()), 2, "marked all the same");
    assert_eq!(progress.changes_read(), 2);

    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_orders = received(&mut orders_runs);
    assert_eq!(to_orders.len(), 1);
    assert!(to_orders.iter().all(|run| run.own.is_none()));
    assert!(received(&mut users_runs).is_empty());
}

/// A run that changed no index's own root table (none known here) is handed
/// over in one poll, as before.
#[tokio::test(start_paused = true)]
async fn a_run_touching_no_root_table_is_handed_over_at_once() {
    let (reader, mut orders_runs, mut users_runs) = reader_of_both(Vec::new());
    let mut reading = std::pin::pin!(reader.run(stream_of(&[0], true)));
    assert!(futures::poll!(reading.as_mut()).is_pending());
    let handed: Vec<Run> = received(&mut orders_runs)
        .into_iter()
        .chain(received(&mut users_runs))
        .collect();
    assert_eq!(handed.len(), 2);
    assert!(handed.iter().all(|run| run.own.is_none()));
}

/// The yield before the other slices lets a folding builder run: it takes
/// its backlog, the run's documents (marked before the yield) with it, and
/// leaves the fold. Its slice is then not handed: every document of it is
/// taken, and a slice would only queue changes with nothing left to build.
#[tokio::test(start_paused = true)]
async fn a_builder_that_folded_during_the_yield_is_handed_no_slice() {
    let table = |name: &str| Some(TableName::try_new(name).unwrap());
    for stays in [false, true] {
        let (reader, mut orders_runs, mut users_runs) =
            reader_of_both(vec![table("orders"), table("users")]);
        let lead = Arc::clone(&reader.lead);
        let mut reading = std::pin::pin!(reader.run(stream_of(&[0, 1], true)));

        assert!(futures::poll!(reading.as_mut()).is_pending());
        assert_eq!(received(&mut users_runs).len(), 1);
        lead.fold(0, true);
        if !stays {
            lead.fold(0, false);
        }

        assert!(futures::poll!(reading.as_mut()).is_pending());
        assert!(
            received(&mut orders_runs).is_empty(),
            "orders folded since the marks (still folding: {stays}): its backlog holds them"
        );
    }
}

/// A source that splits a resolve by scope (issue #547): a change touches
/// its key's document in `orders` and in `users`; the root scope is the
/// index named after the changed table, the rest is the other. Each `Rest`
/// lookup waits for a permit of `rest`; the one for `fail_at` fails.
#[derive(Debug)]
struct Split {
    rest: Arc<tokio::sync::Semaphore>,
    fail_at: Option<i64>,
    /// How long a lookup of the rest takes once it has its permit.
    takes: Duration,
    /// How long a lookup of the root scope takes.
    roots_take: Duration,
    scoped: AtomicUsize,
    whole: AtomicUsize,
}

impl Split {
    fn new(permits: usize) -> Arc<Self> {
        Arc::new(Self {
            rest: Arc::new(tokio::sync::Semaphore::new(permits)),
            fail_at: None,
            takes: Duration::ZERO,
            roots_take: Duration::ZERO,
            scoped: AtomicUsize::new(0),
            whole: AtomicUsize::new(0),
        })
    }

    fn document(index: IndexName, key: &RowKey) -> DocumentId {
        DocumentId {
            index,
            key: key.clone(),
        }
    }
}

#[async_trait]
impl DocumentBuilder for Split {
    async fn resolve(
        &self,
        _: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        self.whole.fetch_add(1, Ordering::Relaxed);
        Ok(vec![
            Self::document(orders(), key),
            Self::document(users(), key),
        ])
    }

    async fn resolve_scope(
        &self,
        scope: ResolveScope,
        table: &TableName,
        key: &RowKey,
        _: Option<&source::RowImage>,
        _: Option<&source::RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        self.scoped.fetch_add(1, Ordering::Relaxed);
        let root = IndexName::try_new(table.as_ref()).unwrap();
        let other = if root == users() { orders() } else { users() };
        match scope {
            ResolveScope::Roots => {
                if !self.roots_take.is_zero() {
                    tokio::time::sleep(self.roots_take).await;
                }
                Ok(vec![Self::document(root, key)])
            }
            ResolveScope::Rest => {
                self.rest.acquire().await.unwrap().forget();
                if !self.takes.is_zero() {
                    tokio::time::sleep(self.takes).await;
                }
                if self.fail_at == Some(id_of(key)) {
                    return Err(source::SourceError::Query("the lookup failed".into()));
                }
                Ok(vec![Self::document(other, key)])
            }
        }
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        Ok(Document::Delete { id: id.clone() })
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        Vec::new()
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

fn change_on(table: &str, id: i64) -> source::Result<LiveChange> {
    Ok((
        Position::new(id as u64),
        ChangeEvent::Upsert {
            table: TableName::try_new(table).unwrap(),
            key: key(id),
            before: None,
            after: None,
        },
    ))
}

/// A change to row `id` of `table` at `position`.
fn change_at(table: &str, position: u64, id: i64) -> source::Result<LiveChange> {
    Ok((
        Position::new(position),
        ChangeEvent::Upsert {
            table: TableName::try_new(table).unwrap(),
            key: key(id),
            before: None,
            after: None,
        },
    ))
}

/// A stream a test feeds as it goes; dropping the sender ends it.
fn fed_stream() -> (
    mpsc::UnboundedSender<source::Result<LiveChange>>,
    LiveStream,
) {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let stream = futures::stream::poll_fn(move |cx| receiver.poll_recv(cx));
    (sender, Box::pin(stream))
}

fn reads(runs: &[Run]) -> Vec<Vec<u64>> {
    runs.iter()
        .map(|run| run.changes.iter().map(|(_, _, read)| *read).collect())
        .collect()
}

fn open_stream(changes: Vec<source::Result<LiveChange>>) -> LiveStream {
    Box::pin(futures::stream::iter(changes).chain(futures::stream::pending()))
}

/// A reader over `orders` (queue 0) and `users` (queue 1), each index
/// rooted at the table of its name, resolving through `split`.
#[allow(clippy::type_complexity)]
fn reader_of_split(
    split: &Arc<Split>,
    max: MaxWaiting,
) -> (
    Reader,
    mpsc::UnboundedReceiver<Run>,
    mpsc::UnboundedReceiver<Run>,
) {
    let table = |name: &str| Some(TableName::try_new(name).unwrap());
    let (mut reader, orders_runs, users_runs) =
        reader_of_both(vec![table("orders"), table("users")]);
    reader.resolver = Arc::clone(split) as Arc<dyn DocumentBuilder>;
    reader.lead = Lead::over(max, 0, 2);
    (reader, orders_runs, users_runs)
}

fn primary() -> SinkName {
    SinkName::try_new("primary").unwrap()
}

/// Issue #547: the changed row's own document is marked and its slice
/// handed over before the lookups for the indexes that embed the row have
/// answered. Nothing else of the run exists yet: the other index's
/// documents are not marked, the change is not counted and not routed, so
/// no frontier and no quiet lane answers for it.
#[tokio::test(start_paused = true)]
async fn a_root_tables_document_is_handed_over_before_the_rest_is_resolved() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let mut reading = std::pin::pin!(reader.run(open_stream(vec![change_on("users", 5)])));

    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_users = received(&mut users_runs);
    assert_eq!(to_users.len(), 1, "the row's own index has its slice");
    assert_eq!(to_users[0].own, Some(1));
    assert_eq!(to_users[0].changes.len(), 1);
    assert_eq!(progress.waiting_on(&users()), 1);
    assert!(received(&mut orders_runs).is_empty());
    assert_eq!(progress.waiting_on(&orders()), 0, "not looked up yet");
    assert_eq!(
        progress.changes_read(),
        0,
        "counted with the run's last mark"
    );
    assert_eq!(progress.frontier(&users()), 0);
    assert_eq!(progress.frontier(&orders()), 0);
    assert_eq!(progress.committed(&primary()), 0);
    assert_eq!(
        progress.lane(&LaneKey::new(orders(), primary()), Level::Applied),
        Some(Landed::Idle),
        "nothing routed: the embedding index's lane answers for no change"
    );

    split.rest.add_permits(1);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(progress.waiting_on(&orders()), 1);
    assert_eq!(progress.changes_read(), 1);
    assert!(
        received(&mut orders_runs).is_empty(),
        "the embedding index's slice waits a poll, as before"
    );
    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_orders = received(&mut orders_runs);
    assert_eq!(to_orders.len(), 1);
    assert_eq!(to_orders[0].own, None);
    assert!(received(&mut users_runs).is_empty(), "handed once");
    assert_eq!(split.whole.load(Ordering::Relaxed), 0);
    assert_eq!(split.scoped.load(Ordering::Relaxed), 2);
}

/// A table that is the root of one index and a relation of the other. An
/// earlier change of the run reached `users` through a relation; when a
/// later change is to the `users` table itself, the earlier document is
/// marked with, and handed in the same slice as, the root document: an
/// index's documents are marked in read order, so its lane's newest
/// position and its frontier never name a change before one still unmarked.
#[tokio::test(start_paused = true)]
async fn an_earlier_change_of_the_index_is_marked_with_its_root_document() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let (feed, stream) = fed_stream();
    feed.send(change_on("orders", 1)).unwrap();
    let mut reading = std::pin::pin!(reader.run(stream));

    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_orders = received(&mut orders_runs);
    assert_eq!(to_orders.len(), 1);
    assert_eq!(to_orders[0].own, Some(1));
    assert!(received(&mut users_runs).is_empty());
    assert_eq!(progress.waiting_on(&users()), 0);

    feed.send(change_on("users", 2)).unwrap();
    split.rest.add_permits(1);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_users = received(&mut users_runs);
    assert_eq!(to_users.len(), 1);
    assert_eq!(to_users[0].own, Some(2));
    assert_eq!(
        reads(&to_users),
        [vec![1, 2]],
        "the earlier change that reached users rides the root change's slice"
    );
    assert_eq!(
        progress.waiting_on(&users()),
        2,
        "both marked, oldest first"
    );
    assert_eq!(
        progress.oldest_unbuilt(&users()),
        Some(1),
        "the earlier change's document is not left behind the root document"
    );
    assert_eq!(progress.changes_read(), 0);

    feed.send(change_on("orders", 3)).unwrap();
    split.rest.add_permits(1);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_orders = received(&mut orders_runs);
    assert_eq!(
        reads(&to_orders),
        [vec![2, 3]],
        "what users' change touched of orders rides orders' own next change, in read order"
    );
    assert_eq!(to_orders[0].own, Some(3));
    assert_eq!(progress.changes_read(), 0);

    split.rest.add_permits(1);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(progress.changes_read(), 3);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(reads(&received(&mut users_runs)), [vec![3]]);
    assert_eq!(progress.waiting_on(&orders()), 3);
    assert_eq!(progress.waiting_on(&users()), 3);
}

/// A run cut between the two steps: the root document is marked and its
/// slice handed, then the lookup for the embedding index fails. The change
/// counts read and never marked, so no frontier and no catch-up passes it
/// (`read_unmarked`), and the next run's `forget_all` caps every lane below
/// it until the replay registers a step: nothing is committed past it.
#[tokio::test(start_paused = true)]
async fn a_run_cut_between_the_two_steps_counts_its_change_unmarked() {
    let split = Arc::new(Split {
        rest: Arc::new(tokio::sync::Semaphore::new(8)),
        fail_at: Some(2),
        takes: Duration::ZERO,
        roots_take: Duration::ZERO,
        scoped: AtomicUsize::new(0),
        whole: AtomicUsize::new(0),
    });
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let outcome = tokio::time::timeout(
        LIMIT,
        reader.run(open_stream(vec![
            change_on("orders", 1),
            change_on("users", 2),
            change_on("users", 3),
        ])),
    )
    .await
    .unwrap();
    assert!(matches!(outcome, Err(EngineError::Source(_))));

    assert_eq!(
        reads(&received(&mut users_runs)),
        [vec![1, 2, 3]],
        "the root slice went out once nothing more was ready"
    );
    assert!(
        received(&mut orders_runs).is_empty(),
        "orders' own change had more ready behind it: it waited for the run, which was cut"
    );
    assert_eq!(
        progress.waiting_on(&users()),
        3,
        "the group's root documents, and the earlier change's"
    );
    assert_eq!(progress.waiting_on(&orders()), 0, "never marked");
    assert_eq!(
        progress.changes_read(),
        3,
        "every change read counts as read, the one behind the failed lookup too"
    );
    assert_eq!(progress.frontier(&users()), 0);
    assert_eq!(progress.frontier(&orders()), 0);

    // The root documents are built and land all the same.
    for index in [users()] {
        let lane = LaneKey::new(index.clone(), primary());
        let taken = progress
            .take_through(&index, Position::new(2), &|_| false)
            .unwrap();
        let steps = progress.close_steps([(index.clone(), taken.frontier)]);
        let key = progress.next_key(&index).unwrap();
        progress.published_build(
            &lane,
            key,
            taken.oldest,
            Position::new(2),
            taken.token,
            steps[&index],
        );
        progress.release(&index, taken.token);
        progress.applied(&lane, key);
    }
    assert_eq!(
        progress.committed(&primary()),
        0,
        "the cut change is unbuilt for the index whose lookup failed"
    );

    progress.forget_all();
    assert_eq!(progress.committed(&primary()), 0);
    assert_eq!(progress.waiting(), 0, "the replay marks them again");
}

/// The lead counts a half-marked run as what it is: the root document
/// waits, so its index reaches its cap; the change is not counted yet, and
/// a queue whose oldest change is past the count is ahead by none.
#[tokio::test(start_paused = true)]
async fn the_lead_counts_a_root_document_marked_ahead_of_its_run() {
    let split = Split::new(0);
    let max = MaxWaiting {
        per_index: 1,
        total: 1000,
    };
    let (reader, _orders_runs, _users_runs) = reader_of_split(&split, max);
    let progress = Arc::clone(&reader.progress);
    let lead = Arc::clone(&reader.lead);
    let mut reading = std::pin::pin!(reader.run(open_stream(vec![change_on("users", 5)])));
    assert!(futures::poll!(reading.as_mut()).is_pending());

    assert_eq!(
        lead.reached_by(&progress),
        Some((ReaderBound::PerIndex, None)),
        "users has a document waiting, at its cap of one"
    );
    let roomy = Lead::over(
        MaxWaiting {
            per_index: 1000,
            total: 1,
        },
        0,
        2,
    );
    roomy.routed(1, 1, 1);
    assert_eq!(
        roomy.reached_by(&progress).map(|(bound, _)| bound),
        Some(ReaderBound::Total),
        "one document waits in all"
    );
    let changes = Lead::over(
        MaxWaiting {
            per_index: 1000,
            total: 1000,
        },
        0,
        2,
    );
    changes.routed(1, 1, 1);
    assert_eq!(
        changes.reached_by(&progress),
        None,
        "a slice past the read count is no change read ahead"
    );
}

/// A stop costs at most the lookup in flight, as on `main` (#371): the
/// changes still owed theirs, and the one read past the group, are given
/// up. They count read and never marked, so nothing is confirmed past them
/// and the next start replays them; their root documents already handed
/// over are built all the same.
#[tokio::test(start_paused = true)]
async fn a_stop_finishes_the_lookup_in_flight_and_gives_up_the_owed_changes() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let stop = reader.stop.clone();
    let (feed, stream) = fed_stream();
    for id in [5, 6, 7] {
        feed.send(change_on("users", id)).unwrap();
    }
    let mut task = ReaderTask::spawn(reader, stream);
    settle().await;
    assert_eq!(reads(&received(&mut users_runs)), [vec![1, 2, 3]]);
    assert_eq!(progress.changes_read(), 0);

    feed.send(change_on("orders", 8)).unwrap();
    feed.send(change_on("users", 9)).unwrap();
    split.rest.add_permits(1);
    settle().await;
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        5,
        "the second lookup is out"
    );
    stop.request();
    settle().await;
    assert_eq!(
        progress.changes_read(),
        0,
        "the lookup in flight is not cut by the stop"
    );
    split.rest.add_permits(8);
    let ended = tokio::time::timeout(LIMIT, task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(!ended.stream_ended);
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        5,
        "no lookup is started once the stop is requested"
    );
    assert_eq!(split.whole.load(Ordering::Relaxed), 0);
    assert_eq!(
        reads(&received(&mut orders_runs)),
        [vec![1, 2]],
        "the two changes resolved whole"
    );
    assert!(received(&mut users_runs).is_empty());
    assert_eq!(progress.waiting_on(&users()), 3);
    assert_eq!(progress.waiting_on(&orders()), 2);
    assert_eq!(
        progress.changes_read(),
        3,
        "the change given up counts read; the one past the group was never captured"
    );
    assert_eq!(
        progress.frontier(&users()),
        0,
        "no frontier passes a change read and never marked"
    );
    for index in [users(), orders()] {
        assert_eq!(
            progress.lane(&LaneKey::new(index, primary()), Level::Applied),
            Some(Landed::Before(Position::new(5)))
        );
    }
}

/// A stop that arrives while a root scope is being looked up for a change
/// just taken into the group starts no lookup after it: the lookup in
/// flight is the last one.
#[tokio::test(start_paused = true)]
async fn a_stop_during_a_root_lookup_starts_no_lookup_after_it() {
    let split = Arc::new(Split {
        rest: Arc::new(tokio::sync::Semaphore::new(0)),
        fail_at: None,
        takes: Duration::ZERO,
        roots_take: Duration::from_millis(30),
        scoped: AtomicUsize::new(0),
        whole: AtomicUsize::new(0),
    });
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let stop = reader.stop.clone();
    let (feed, stream) = fed_stream();
    feed.send(change_on("users", 5)).unwrap();
    feed.send(change_on("users", 6)).unwrap();
    let mut task = ReaderTask::spawn(reader, stream);
    tokio::time::sleep(Duration::from_millis(70)).await;
    assert_eq!(reads(&received(&mut users_runs)), [vec![1, 2]]);
    assert_eq!(split.scoped.load(Ordering::Relaxed), 3);

    feed.send(change_on("users", 7)).unwrap();
    split.rest.add_permits(1);
    settle().await;
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        4,
        "the third change's root scope is being looked up, the second still owed its rest"
    );
    stop.request();
    split.rest.add_permits(8);
    let ended = tokio::time::timeout(LIMIT, task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(!ended.stream_ended);
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        4,
        "no lookup is started once the stop is requested"
    );
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1]]);
    assert!(
        received(&mut users_runs).is_empty(),
        "the given-up change's root document is neither marked nor handed over"
    );
    assert_eq!(progress.waiting_on(&users()), 2);
    assert_eq!(progress.waiting_on(&orders()), 1);
    assert_eq!(
        progress.changes_read(),
        3,
        "the changes given up count read"
    );
    assert_eq!(progress.frontier(&users()), 0);
}

/// A stop that finds the reader between two runs, holding a change to a
/// root table it took past a group: the change is given up with no lookup,
/// not looked up and then abandoned.
#[tokio::test(start_paused = true)]
async fn a_stop_between_runs_looks_nothing_up_for_the_change_taken_past_a_group() {
    let split = Arc::new(Split {
        rest: Arc::new(tokio::sync::Semaphore::new(64)),
        fail_at: None,
        takes: Duration::from_millis(30),
        roots_take: Duration::ZERO,
        scoped: AtomicUsize::new(0),
        whole: AtomicUsize::new(0),
    });
    let at_the_lead = MaxWaiting {
        per_index: 1,
        total: 1000,
    };
    let (mut reader, mut orders_runs, mut users_runs) = reader_of_split(&split, at_the_lead);
    reader.batch.max_delay = Duration::from_millis(20);
    let progress = Arc::clone(&reader.progress);
    let stop = reader.stop.clone();
    let (feed, stream) = fed_stream();
    feed.send(change_on("users", 5)).unwrap();
    feed.send(change_on("orders", 8)).unwrap();
    let mut task = ReaderTask::spawn(reader, stream);
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(
        progress.changes_read(),
        1,
        "the run was cut after its one lookup, and the reader waits at the lead"
    );
    assert_eq!(split.scoped.load(Ordering::Relaxed), 2);

    stop.request();
    let ended = tokio::time::timeout(LIMIT, task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(!ended.stream_ended);
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        2,
        "no lookup is started once the stop is requested"
    );
    assert_eq!(split.whole.load(Ordering::Relaxed), 0);
    assert_eq!(reads(&received(&mut users_runs)), [vec![1]]);
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1]]);
    assert_eq!(
        progress.changes_read(),
        1,
        "the change taken past the group was never captured"
    );
    assert_eq!(progress.waiting(), 2);
}

/// A stop while the reader is behind: the changes given up had nothing
/// handed ahead, and nothing of them is marked or handed over, their own
/// index's documents included.
#[tokio::test(start_paused = true)]
async fn a_stop_while_behind_marks_nothing_of_the_changes_it_gives_up() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let stop = reader.stop.clone();
    let mut task = ReaderTask::spawn(
        reader,
        open_stream(vec![
            change_on("users", 1),
            change_on("users", 2),
            change_on("orders", 3),
        ]),
    );
    settle().await;
    assert!(
        received(&mut users_runs).is_empty(),
        "behind: nothing ahead"
    );
    assert_eq!(split.scoped.load(Ordering::Relaxed), 3);

    stop.request();
    split.rest.add_permits(8);
    let ended = tokio::time::timeout(LIMIT, task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(!ended.stream_ended);
    assert_eq!(split.scoped.load(Ordering::Relaxed), 3);
    assert_eq!(reads(&received(&mut users_runs)), [vec![1]]);
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1]]);
    assert_eq!(progress.waiting_on(&users()), 1);
    assert_eq!(progress.waiting_on(&orders()), 1);
    assert_eq!(
        progress.changes_read(),
        2,
        "the second change counts read and never marked; the third was never captured"
    );
}

/// A run cut while the reader is behind hands over, with the changes
/// resolved whole, the root documents of the changes still owed their
/// lookup: `hand_over` marks every document the run holds. So a root slice
/// can run past the read count without the reader having caught up. It is
/// safe for the same reasons as a slice handed ahead: the documents are
/// marked in read order, and the count and `routed` stop at the last change
/// resolved whole.
#[tokio::test(start_paused = true)]
async fn a_run_cut_while_behind_hands_its_owed_root_documents_with_the_run() {
    let split = Arc::new(Split {
        rest: Arc::new(tokio::sync::Semaphore::new(64)),
        fail_at: None,
        takes: Duration::from_millis(30),
        roots_take: Duration::ZERO,
        scoped: AtomicUsize::new(0),
        whole: AtomicUsize::new(0),
    });
    let (mut reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    reader.batch.max_delay = Duration::from_millis(20);
    let progress = Arc::clone(&reader.progress);
    let _task = ReaderTask::spawn(
        reader,
        open_stream(vec![
            change_on("users", 1),
            change_on("users", 2),
            change_on("orders", 3),
        ]),
    );
    settle().await;
    assert!(
        received(&mut users_runs).is_empty(),
        "a change to another table is ready behind the group: nothing goes ahead"
    );
    assert_eq!(progress.waiting(), 0);

    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        reads(&received(&mut users_runs)),
        [vec![1, 2]],
        "the run was cut one lookup in, and the second change's root document left with it"
    );
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1]]);
    assert_eq!(progress.changes_read(), 1);
    assert_eq!(progress.waiting_on(&users()), 2);
    assert_eq!(progress.waiting_on(&orders()), 1);
    for index in [users(), orders()] {
        assert_eq!(
            progress.lane(&LaneKey::new(index, primary()), Level::Applied),
            Some(Landed::Before(Position::new(1)))
        );
    }
    assert_eq!(progress.landed(), Landed::Before(Position::new(1)));

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(progress.changes_read(), 3);
    assert_eq!(reads(&received(&mut users_runs)), [vec![3]]);
    assert_eq!(reads(&received(&mut orders_runs)), [vec![2], vec![3]]);
}

/// One builder is handed every change and resolves each in one call: the
/// split is never asked for.
#[tokio::test(start_paused = true)]
async fn one_builder_resolves_each_change_in_one_call() {
    let split = Split::new(0);
    let stop = Stop::new();
    let progress = progress();
    let (sender, mut runs) = mpsc::unbounded_channel();
    let reader = Reader {
        resolver: Arc::clone(&split) as Arc<dyn DocumentBuilder>,
        progress: Arc::clone(&progress),
        observer: Arc::new(NoopObserver),
        stop,
        batch: BatchPolicy {
            max_changes: 10,
            max_delay: Duration::from_secs(60),
        },
        lead: Lead::new(plenty(), 0),
        runs: vec![(users(), sender)],
        states: None,
        roots: vec![Some(TableName::try_new("users").unwrap())],
        handing: None,
        checked: None,
    };
    let mut reading = std::pin::pin!(reader.run(open_stream(vec![change_on("users", 5)])));
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(received(&mut runs).len(), 1);
    assert_eq!(split.whole.load(Ordering::Relaxed), 1);
    assert_eq!(split.scoped.load(Ordering::Relaxed), 0);
}

/// A burst on a root table (review of #557): every change the stream has
/// ready on that table is resolved for its own index before the first
/// lookup for the embedding indexes, and the index is handed them in one
/// slice, so its builder takes them in one batch and builds a row changed
/// twice once. Nothing else of them exists yet.
#[tokio::test(start_paused = true)]
async fn a_burst_on_a_root_table_reaches_its_index_in_one_slice() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let mut reading = std::pin::pin!(reader.run(open_stream(vec![
        change_at("users", 1, 7),
        change_at("users", 2, 8),
        change_at("users", 3, 7),
    ])));

    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_users = received(&mut users_runs);
    assert_eq!(reads(&to_users), [vec![1, 2, 3]], "one slice for the burst");
    assert_eq!(to_users[0].own, Some(3));
    assert_eq!(to_users[0].read, 3);
    assert_eq!(
        progress.waiting_on(&users()),
        2,
        "the row changed twice waits once"
    );
    assert_eq!(progress.oldest_unbuilt(&users()), Some(1));
    assert!(received(&mut orders_runs).is_empty());
    assert_eq!(progress.waiting_on(&orders()), 0);
    assert_eq!(progress.changes_read(), 0);
    assert_eq!(progress.frontier(&users()), 0);
    assert_eq!(
        progress.lane(&LaneKey::new(orders(), primary()), Level::Applied),
        Some(Landed::Idle)
    );
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        4,
        "three roots, one rest out"
    );

    split.rest.add_permits(3);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(progress.changes_read(), 3);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1, 2, 3]]);
    assert!(received(&mut users_runs).is_empty(), "handed once");
    assert_eq!(progress.waiting_on(&orders()), 2);
}

/// A reader that is behind hands nothing ahead (the reference scenario's
/// burst: one slice per root change was one build, lane item and write per
/// change). With a change to another table ready behind a root change, the
/// root documents wait for the run like every other one, and each index
/// gets one slice. Only the last change, with nothing ready behind it, goes
/// ahead, and it takes its index's earlier changes of the run with it.
#[tokio::test(start_paused = true)]
async fn a_backlog_of_changes_to_several_tables_is_handed_over_as_a_run() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let mut reading = std::pin::pin!(reader.run(open_stream(vec![
        change_on("users", 1),
        change_on("users", 2),
        change_on("orders", 3),
        change_on("users", 4),
    ])));

    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert!(
        received(&mut users_runs).is_empty(),
        "orders' change is ready behind them: nothing goes ahead"
    );
    assert!(received(&mut orders_runs).is_empty());
    assert_eq!(progress.waiting(), 0, "nothing is marked ahead either");
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        3,
        "the group's root scopes, and the first lookup out"
    );

    split.rest.add_permits(3);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(
        reads(&received(&mut users_runs)),
        [vec![1, 2, 3, 4]],
        "the last change has nothing behind it: users' slice of the run goes ahead"
    );
    assert_eq!(progress.oldest_unbuilt(&users()), Some(1));
    assert!(received(&mut orders_runs).is_empty());
    assert_eq!(progress.waiting_on(&orders()), 0);
    assert_eq!(progress.changes_read(), 0);

    split.rest.add_permits(1);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(progress.changes_read(), 4);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_orders = received(&mut orders_runs);
    assert_eq!(
        reads(&to_orders),
        [vec![1, 2, 3, 4]],
        "one slice for the run"
    );
    assert_eq!(to_orders[0].own, Some(3));
    assert!(received(&mut users_runs).is_empty());
}

/// Only changes to the same table are resolved ahead: the rest of an
/// earlier change may name any other index, so a change to another table
/// waits for it, unresolved, or that index's documents would be marked out
/// of read order.
#[tokio::test(start_paused = true)]
async fn a_change_to_another_table_waits_for_the_lookups_before_it() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let (feed, stream) = fed_stream();
    feed.send(change_on("users", 1)).unwrap();
    let mut reading = std::pin::pin!(reader.run(stream));
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(reads(&received(&mut users_runs)), [vec![1]]);

    feed.send(change_on("orders", 2)).unwrap();
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert!(received(&mut orders_runs).is_empty());
    assert_eq!(
        progress.waiting_on(&orders()),
        0,
        "orders' own change waits for the lookup before it"
    );
    assert_eq!(split.scoped.load(Ordering::Relaxed), 2);

    split.rest.add_permits(1);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_orders = received(&mut orders_runs);
    assert_eq!(
        reads(&to_orders),
        [vec![1, 2]],
        "what users' change touched of orders is marked with orders' own, in read order"
    );
    assert_eq!(progress.oldest_unbuilt(&orders()), Some(1));
}

/// A run is still cut at its deadline while a group's lookups go on: the
/// changes resolved whole are marked, counted, routed and handed over, so
/// what is resolved waits for no more than a run to be handed over, and the
/// changes whose lookups are still to come stay uncounted, their root
/// documents out. A change owed its lookup can wait several runs for it.
#[tokio::test(start_paused = true)]
async fn a_run_cut_inside_a_group_counts_what_is_resolved_whole() {
    let split = Arc::new(Split {
        rest: Arc::new(tokio::sync::Semaphore::new(64)),
        fail_at: None,
        takes: Duration::from_millis(30),
        roots_take: Duration::ZERO,
        scoped: AtomicUsize::new(0),
        whole: AtomicUsize::new(0),
    });
    let (mut reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    reader.batch.max_delay = Duration::from_millis(50);
    let progress = Arc::clone(&reader.progress);
    let _task = ReaderTask::spawn(
        reader,
        open_stream((1..=5).map(|id| change_on("users", id)).collect()),
    );
    settle().await;
    assert_eq!(reads(&received(&mut users_runs)), [vec![1, 2, 3, 4, 5]]);
    assert_eq!(progress.changes_read(), 0);

    tokio::time::sleep(Duration::from_millis(70)).await;
    assert_eq!(
        progress.changes_read(),
        2,
        "the run was cut at its deadline, two lookups in"
    );
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1, 2]]);
    assert_eq!(progress.waiting_on(&orders()), 2);
    assert_eq!(progress.frontier(&orders()), 0);
    assert_eq!(
        progress.lane(&LaneKey::new(orders(), primary()), Level::Applied),
        Some(Landed::Before(Position::new(1)))
    );
    assert_eq!(progress.frontier(&users()), 0, "nothing of users is built");

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(progress.changes_read(), 5);
    assert_eq!(reads(&received(&mut orders_runs)), [vec![3, 4], vec![5]]);
    assert!(received(&mut users_runs).is_empty());
}

/// A run cut before it resolved any change whole hands over nothing and
/// reports nothing: the time it spent goes with the next run's `Resolve`,
/// less what already went out with the slice handed ahead.
#[tokio::test(start_paused = true)]
async fn a_run_that_resolved_no_change_whole_keeps_its_time_for_the_next() {
    let split = Arc::new(Split {
        rest: Arc::new(tokio::sync::Semaphore::new(64)),
        fail_at: None,
        takes: Duration::from_millis(30),
        roots_take: Duration::from_millis(30),
        scoped: AtomicUsize::new(0),
        whole: AtomicUsize::new(0),
    });
    let (mut reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    reader.batch.max_delay = Duration::from_millis(20);
    let progress = Arc::clone(&reader.progress);
    let _task = ReaderTask::spawn(reader, open_stream(vec![change_on("users", 1)]));
    tokio::time::sleep(Duration::from_millis(45)).await;
    let ahead = received(&mut users_runs);
    assert_eq!(reads(&ahead), [vec![1]]);
    assert_eq!(ahead[0].resolved, Duration::from_millis(30));
    assert_eq!(
        progress.changes_read(),
        0,
        "the first run ended at its deadline with its change owed a lookup"
    );

    tokio::time::sleep(Duration::from_millis(45)).await;
    assert_eq!(progress.changes_read(), 1);
    let rest = received(&mut orders_runs);
    assert_eq!(reads(&rest), [vec![1]]);
    assert_eq!(
        rest[0].resolved,
        Duration::from_millis(30),
        "the lookup's own time, counted from the first run's start"
    );
}

/// A run that resolved no change whole keeps its start for the next one,
/// but not the reader's wait at the lead in between: waiting for room is
/// no time spent resolving.
#[tokio::test(start_paused = true)]
async fn a_wait_at_the_lead_between_two_runs_of_one_change_is_no_resolve_time() {
    let split = Arc::new(Split {
        rest: Arc::new(tokio::sync::Semaphore::new(64)),
        fail_at: None,
        takes: Duration::from_millis(30),
        roots_take: Duration::from_millis(30),
        scoped: AtomicUsize::new(0),
        whole: AtomicUsize::new(0),
    });
    let at_the_lead = MaxWaiting {
        per_index: 1,
        total: 1000,
    };
    let (mut reader, mut orders_runs, mut users_runs) = reader_of_split(&split, at_the_lead);
    reader.batch.max_delay = Duration::from_millis(20);
    let progress = Arc::clone(&reader.progress);
    let lead = Arc::clone(&reader.lead);
    let _task = ReaderTask::spawn(reader, open_stream(vec![change_on("users", 1)]));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let ahead = received(&mut users_runs);
    assert_eq!(reads(&ahead), [vec![1]]);
    assert_eq!(
        split.scoped.load(Ordering::Relaxed),
        1,
        "the reader waits at the lead with the change owed its lookup"
    );

    progress
        .take_through(&users(), last(&ahead[0]), &|_| false)
        .unwrap();
    lead.wake();
    tokio::time::sleep(Duration::from_millis(45)).await;
    assert_eq!(progress.changes_read(), 1);
    let rest = received(&mut orders_runs);
    assert_eq!(reads(&rest), [vec![1]]);
    assert_eq!(
        rest[0].resolved,
        Duration::from_millis(30),
        "the lookup's own time, without the 70 ms at the lead"
    );
}

/// Changes that arrive while a group's lookups run join their own index
/// before the group's next lookup, not after its last.
#[tokio::test(start_paused = true)]
async fn changes_arriving_during_a_groups_lookups_reach_their_index_before_the_next_lookup() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let (feed, stream) = fed_stream();
    feed.send(change_on("users", 1)).unwrap();
    feed.send(change_on("users", 2)).unwrap();
    let mut reading = std::pin::pin!(reader.run(stream));
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(reads(&received(&mut users_runs)), [vec![1, 2]]);

    feed.send(change_on("users", 3)).unwrap();
    feed.send(change_on("users", 4)).unwrap();
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert!(
        received(&mut users_runs).is_empty(),
        "a lookup is out: nothing is read beside it"
    );
    split.rest.add_permits(1);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(
        reads(&received(&mut users_runs)),
        [vec![3, 4]],
        "handed before the second change's lookup answered"
    );
    assert_eq!(progress.changes_read(), 0);
    assert!(received(&mut orders_runs).is_empty());

    split.rest.add_permits(3);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(progress.changes_read(), 4);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1, 2, 3, 4]]);
}

/// A group is no larger than a run: with the lookups out, the reader holds
/// at most `max_changes` changes.
#[tokio::test(start_paused = true)]
async fn a_group_is_no_larger_than_a_run() {
    let split = Split::new(0);
    let (reader, _orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let mut reading = std::pin::pin!(reader.run(open_stream(
        (1..=25).map(|id| change_on("users", id)).collect()
    )));
    assert!(futures::poll!(reading.as_mut()).is_pending());
    let to_users = received(&mut users_runs);
    assert_eq!(to_users.len(), 1);
    assert_eq!(to_users[0].changes.len(), 10, "max_changes");
    assert_eq!(progress.waiting_on(&users()), 10);
}

/// The stream ending inside a group: the group's lookups are finished and
/// counted before the reader ends.
#[tokio::test(start_paused = true)]
async fn a_stream_ending_inside_a_group_finishes_the_group() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let stream: LiveStream = Box::pin(futures::stream::iter(vec![
        change_on("users", 1),
        change_on("users", 2),
    ]));
    let mut task = ReaderTask::spawn(reader, stream);
    settle().await;
    assert_eq!(reads(&received(&mut users_runs)), [vec![1, 2]]);
    assert_eq!(progress.changes_read(), 0);
    split.rest.add_permits(2);
    let ended = tokio::time::timeout(LIMIT, task.join())
        .await
        .unwrap()
        .unwrap();
    assert!(ended.stream_ended);
    assert_eq!(progress.changes_read(), 2);
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1, 2]]);
}

/// A root index whose builder folds when its root slice would go ahead: the
/// documents are marked all the same, for its backlog take, and it is
/// handed no slice, then or at the run's end. The other index is served as
/// before.
#[tokio::test(start_paused = true)]
async fn a_folding_root_builder_has_its_documents_marked_and_no_slice() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    reader.lead.fold(1, true);
    let mut reading = std::pin::pin!(reader.run(open_stream(vec![
        change_on("users", 1),
        change_on("users", 2),
    ])));

    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert!(received(&mut users_runs).is_empty(), "it folds");
    assert_eq!(
        progress.waiting_on(&users()),
        2,
        "marked before the lookups, for the backlog take"
    );
    assert_eq!(progress.oldest_unbuilt(&users()), Some(1));
    assert_eq!(progress.changes_read(), 0);
    assert_eq!(progress.frontier(&users()), 0);

    split.rest.add_permits(2);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(progress.changes_read(), 2);
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1, 2]]);
    assert!(received(&mut users_runs).is_empty());
}

/// A root builder that enters the fold after its root slice went ahead:
/// what the rest of the run touches of its index is marked at the run's
/// end and not handed over, since its backlog takes it.
#[tokio::test(start_paused = true)]
async fn a_root_builder_folding_after_its_slice_went_ahead_is_handed_nothing_more() {
    let split = Split::new(0);
    let (reader, mut orders_runs, mut users_runs) = reader_of_split(&split, plenty());
    let progress = Arc::clone(&reader.progress);
    let lead = Arc::clone(&reader.lead);
    let (feed, stream) = fed_stream();
    feed.send(change_on("users", 1)).unwrap();
    let mut reading = std::pin::pin!(reader.run(stream));

    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(reads(&received(&mut users_runs)), [vec![1]]);
    lead.fold(1, true);
    feed.send(change_on("orders", 2)).unwrap();

    split.rest.add_permits(2);
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert!(futures::poll!(reading.as_mut()).is_pending());
    assert_eq!(progress.changes_read(), 2);
    assert_eq!(
        progress.waiting_on(&users()),
        2,
        "the document orders' change touched of users is marked"
    );
    assert!(
        received(&mut users_runs).is_empty(),
        "a folding builder is handed nothing"
    );
    assert_eq!(reads(&received(&mut orders_runs)), [vec![1, 2]]);
}
