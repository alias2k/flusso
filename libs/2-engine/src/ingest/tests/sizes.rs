//! Indexes of very different sizes backfilling together (issue #666): when
//! each one is seeded, counted in builds, so "how long a small index waits
//! behind a large one" is a number.
//!
//! One build takes [`BUILD`], whatever it holds, a key read [`KEYS`]; time is
//! paused, so a seed's time over [`BUILD`] is how many builds' time it
//! waited. Index `i` owns the ids from `i × SPAN`.

use super::*;

const LIMIT: Duration = Duration::from_secs(3_600);

/// How long one build takes.
const BUILD: Duration = Duration::from_millis(100);

/// How long one key read takes.
const KEYS: Duration = Duration::from_millis(1);

/// The ids one index owns.
const SPAN: i64 = 100_000_000;

/// The documents a build holds, as a deployment's default.
const BATCH: usize = 256;

/// A source of indexes with a given number of rows each.
#[derive(Debug)]
struct Sized {
    sizes: Vec<(IndexName, i64)>,
    /// How many rows the source says each index holds, when it says.
    estimates: bool,
    /// Asking how many rows an index holds fails.
    estimate_fails: bool,
    /// Every index asked how many rows it holds, once per ask.
    estimates_asked: Mutex<Vec<String>>,
    /// Every build: its index and when it started.
    builds: Mutex<Vec<(IndexName, tokio::time::Instant)>>,
}

impl Sized {
    fn new(sizes: &[(&str, i64)]) -> Arc<Self> {
        Arc::new(Self {
            sizes: sizes
                .iter()
                .map(|(name, rows)| (IndexName::try_new(*name).unwrap(), *rows))
                .collect(),
            estimates: true,
            estimate_fails: false,
            estimates_asked: Mutex::default(),
            builds: Mutex::default(),
        })
    }

    /// The same source, unable to say how many rows an index holds.
    fn without_estimates(self: Arc<Self>) -> Arc<Self> {
        let mut source = Arc::into_inner(self).unwrap();
        source.estimates = false;
        Arc::new(source)
    }

    /// The same source, failing whenever it is asked how many rows an index
    /// holds.
    fn with_failing_estimates(self: Arc<Self>) -> Arc<Self> {
        let mut source = Arc::into_inner(self).unwrap();
        source.estimate_fails = true;
        Arc::new(source)
    }

    fn indexes(&self) -> Vec<IndexName> {
        self.sizes.iter().map(|(index, _)| index.clone()).collect()
    }

    /// `index`'s first id and its row count.
    fn rows(&self, index: &IndexName) -> (i64, i64) {
        self.sizes
            .iter()
            .position(|(name, _)| name == index)
            .map_or((0, 0), |at| {
                (
                    at as i64 * SPAN,
                    self.sizes.get(at).map_or(0, |(_, rows)| *rows),
                )
            })
    }

    /// Every document the indexes hold.
    fn documents(&self) -> usize {
        self.sizes.iter().map(|(_, rows)| *rows as usize).sum()
    }

    /// The indexes asked how many rows they hold, sorted, one entry per ask.
    fn asked(&self) -> Vec<String> {
        let mut asked = self.estimates_asked.lock().unwrap().clone();
        asked.sort();
        asked
    }

    /// How many builds of `index` started.
    fn builds_of(&self, index: &str) -> usize {
        self.builds
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name.as_ref() == index)
            .count()
    }
}

#[async_trait]
impl DocumentBuilder for Sized {
    async fn resolve(
        &self,
        _table: &TableName,
        _key: &RowKey,
        _before: Option<&RowImage>,
        _after: Option<&RowImage>,
    ) -> source::Result<Vec<DocumentId>> {
        Ok(Vec::new())
    }

    async fn build(&self, id: &DocumentId) -> source::Result<Document> {
        let mut built = self.build_many(std::slice::from_ref(id)).await?;
        Ok(built.remove(0))
    }

    async fn build_many(&self, ids: &[DocumentId]) -> source::Result<Vec<Document>> {
        if let Some(first) = ids.first() {
            self.builds
                .lock()
                .unwrap()
                .push((first.index.clone(), tokio::time::Instant::now()));
        }
        tokio::time::sleep(BUILD).await;
        Ok(ids
            .iter()
            .map(|id| Document::Upsert {
                id: id.clone(),
                body: GenericValue::Map(BTreeMap::from([(
                    "v".to_owned(),
                    GenericValue::BigInt(0),
                )])),
            })
            .collect())
    }

    fn backfill_indexes(&self) -> Vec<IndexName> {
        self.indexes()
    }

    async fn last_key(&self, index: &IndexName) -> source::Result<Option<RowKey>> {
        tokio::time::sleep(KEYS).await;
        let (first, rows) = self.rows(index);
        Ok((rows > 0).then(|| key(first + rows - 1)))
    }

    async fn estimated_keys(&self, index: &IndexName) -> source::Result<Option<u64>> {
        self.estimates_asked
            .lock()
            .unwrap()
            .push(index.as_ref().to_owned());
        if self.estimate_fails {
            return Err(SourceError::Query("no statistics to read".to_owned()));
        }
        Ok(self.estimates.then(|| self.rows(index).1 as u64))
    }

    async fn resume_after(&self, _: &IndexName, mark: &str) -> source::Result<Option<RowKey>> {
        Ok(mark.parse().ok().map(key))
    }

    async fn compare_keys(
        &self,
        _: &IndexName,
        a: &RowKey,
        b: &RowKey,
    ) -> source::Result<Option<std::cmp::Ordering>> {
        Ok(Some(id_of(a).cmp(&id_of(b))))
    }

    async fn keys(
        &self,
        index: &IndexName,
        after: Option<&RowKey>,
        through: &RowKey,
        limit: usize,
        _scope: source::document::KeyScope,
    ) -> source::Result<source::document::KeyPage> {
        tokio::time::sleep(KEYS).await;
        let (first, rows) = self.rows(index);
        let start = after.map_or(first, |after| id_of(after) + 1);
        let end = (first + rows).min(id_of(through) + 1);
        Ok(source::document::KeyPage::of(
            (start..end).take(limit).map(key).collect(),
            limit,
        ))
    }
}

/// A deployment's shape, scaled down sixteen times: one large index, and
/// twenty others from a few thousand rows down to none.
const MANY: [(&str, i64); 21] = [
    ("large", 65_536),
    ("mid_a", 6_400),
    ("mid_b", 6_400),
    ("mid_c", 6_400),
    ("mid_d", 6_400),
    ("mid_e", 6_400),
    ("mid_f", 6_400),
    ("small_a", 640),
    ("small_b", 640),
    ("small_c", 640),
    ("small_d", 640),
    ("small_e", 640),
    ("small_f", 640),
    ("tiny_a", 50),
    ("tiny_b", 50),
    ("tiny_c", 50),
    ("tiny_d", 50),
    ("empty_a", 0),
    ("empty_b", 0),
    ("empty_c", 0),
    ("empty_d", 0),
];

/// What a run measured of each index's seed.
struct Seeded {
    /// When each index was seeded, in builds' time since the start.
    at: BTreeMap<String, f64>,
    /// How many builds of the first index (the large one) had started when
    /// each index was seeded.
    large_before: BTreeMap<String, usize>,
}

impl Seeded {
    /// The latest seed among the indexes whose name starts with `class`.
    fn last_of(&self, class: &str) -> f64 {
        self.at
            .iter()
            .filter(|(index, _)| index.starts_with(class))
            .map(|(_, at)| *at)
            .fold(0.0, f64::max)
    }

    /// The earliest seed among the indexes whose name starts with `class`.
    fn first_of(&self, class: &str) -> f64 {
        self.at
            .iter()
            .filter(|(index, _)| index.starts_with(class))
            .map(|(_, at)| *at)
            .fold(f64::INFINITY, f64::min)
    }

    /// The mean seed time over every index.
    fn mean(&self) -> f64 {
        self.at.values().sum::<f64>() / self.at.len().max(1) as f64
    }
}

/// How a run is set up beside its indexes.
#[derive(Default)]
struct Setup {
    /// How long each write takes; none: the sink keeps up with any build.
    write: Option<Duration>,
    /// The budget's limit, when it is to bind.
    budget: Option<usize>,
    /// An index whose sink refuses every document until the others are
    /// seeded.
    stuck: Option<&'static str>,
    /// An index whose last backfill durably got through this many of its
    /// rows: its walk resumes after them.
    resumed: Option<(&'static str, i64)>,
}

/// Backfill `source`'s indexes together, four builds and four writes at
/// once, and report when each was seeded.
async fn backfill(source: &Arc<Sized>, setup: Setup) -> Seeded {
    let db = Database::new(0, Vec::new());
    let recorder = Recorder::seeded(false);
    *recorder.write_delay.lock().unwrap() = setup.write;
    if let Some(stuck) = setup.stuck {
        recorder
            .refused_indexes
            .lock()
            .unwrap()
            .insert(stuck.to_owned());
    }
    let mut walked_before = 0;
    if let Some((index, rows)) = setup.resumed {
        let (first, _) = source.rows(&IndexName::try_new(index).unwrap());
        recorder
            .walked
            .lock()
            .unwrap()
            .insert(index.to_owned(), (first + rows - 1).to_string());
        walked_before = rows as usize;
    }
    let stop = Stop::new();
    let mut deployment = Deployment::over(
        Feed::new(&db).open(),
        Arc::clone(source) as Arc<dyn DocumentBuilder>,
        source.indexes(),
        Arc::clone(&recorder),
        1 << 20,
    )
    .ingest(|ingest| {
        ingest
            .with_batch(batch(BATCH))
            .with_builds(4)
            .with_stop(stop.clone())
    })
    .sink_writes(4);
    deployment.sink = deployment.sink.map(|sink| sink.with_write_documents(BATCH));
    if let Some(bytes) = setup.budget {
        deployment = deployment.with_budget_shared_at(bytes, 0.5);
    }
    let started = tokio::time::Instant::now();
    let watcher = {
        let recorder = Arc::clone(&recorder);
        let source = Arc::clone(source);
        let stop = stop.clone();
        tokio::spawn(async move {
            let indexes = source.indexes();
            let first = indexes.first().unwrap().as_ref().to_owned();
            let mut large_before = BTreeMap::new();
            loop {
                let marked: Vec<String> =
                    recorder.marked_at.lock().unwrap().keys().cloned().collect();
                for index in marked {
                    large_before
                        .entry(index)
                        .or_insert_with(|| source.builds_of(&first));
                }
                let others = indexes
                    .iter()
                    .filter(|index| Some(index.as_ref()) != setup.stuck)
                    .count();
                if setup.stuck.is_some()
                    && large_before.len() >= others
                    && !recorder.refused_indexes.lock().unwrap().is_empty()
                {
                    recorder.refused_indexes.lock().unwrap().clear();
                }
                if large_before.len() == indexes.len() {
                    stop.request();
                    return large_before;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
    };
    tokio::time::timeout(LIMIT, deployment.run_to_end(0))
        .await
        .expect("every index is seeded and the run ends at the stop");
    let large_before = watcher.await.unwrap();
    assert_eq!(
        recorder.state().len(),
        source.documents() - walked_before,
        "every document of every index was written"
    );
    let at = recorder
        .marked_at
        .lock()
        .unwrap()
        .iter()
        .map(|(index, at)| {
            (
                index.clone(),
                at.duration_since(started).as_secs_f64() / BUILD.as_secs_f64(),
            )
        })
        .collect();
    Seeded { at, large_before }
}

/// Builds the bottleneck (the sink writes at once), the source saying how
/// many keys each index has. With turns alone the tiny indexes were seeded
/// after 5.2 builds' time, the small after 11.2 to 12.2, every mid one
/// together after 49.2 to 50.2 and the large one after 107.2 (mean 23.7): no
/// index waited for the large one's walk, each waited a round of every other
/// index per batch of its own. Fewest left first: 2.2 to 3.2, 4.2 to 8.2,
/// the mid ones one after another from 20.2 to 49.2, the large one still at
/// 107.2 (mean 17.8).
#[tokio::test(start_paused = true)]
async fn of_many_indexes_backfilling_together_the_ones_with_the_least_left_are_seeded_first() {
    let source = Sized::new(&MANY);
    let seeded = backfill(&source, Setup::default()).await;
    assert!(seeded.last_of("empty") < 1.0, "{:?}", seeded.at);
    assert!(seeded.last_of("tiny") <= 4.0, "{:?}", seeded.at);
    assert!(seeded.last_of("small") <= 9.0, "{:?}", seeded.at);
    assert!(
        seeded.first_of("mid") <= 25.0 && seeded.first_of("mid") * 2.0 <= seeded.last_of("mid"),
        "indexes alike are seeded one after another, not all at the end: {:?}",
        seeded.at
    );
    assert!(seeded.mean() <= 19.0, "{:?}", seeded.at);
    // The large index keeps a share while the others go first, and ends
    // when it did: the work is the same, only its order changed.
    let last_mid = seeded
        .large_before
        .iter()
        .filter(|(index, _)| index.starts_with("mid"))
        .map(|(_, builds)| *builds)
        .max()
        .unwrap_or(0);
    assert!(
        last_mid >= 16,
        "the large index was built beside the others: {:?}",
        seeded.large_before
    );
    assert!(seeded.last_of("large") <= 108.0, "{:?}", seeded.at);
}

/// The same with a source that can't say how many keys an index has: an
/// index is known to be small once its walk read its last page, so the tiny
/// and small ones still go first (2.2 to 3.2 and 4.2 to 8.2 builds' time);
/// the others take turns until then (44.2 to 50.2), as before.
#[tokio::test(start_paused = true)]
async fn without_an_estimate_an_index_goes_first_once_its_walk_read_its_last_page() {
    let source = Sized::new(&MANY).without_estimates();
    let seeded = backfill(&source, Setup::default()).await;
    assert!(seeded.last_of("tiny") <= 4.0, "{:?}", seeded.at);
    assert!(seeded.last_of("small") <= 9.0, "{:?}", seeded.at);
    assert!(seeded.last_of("mid") <= 51.0, "{:?}", seeded.at);
    assert!(seeded.mean() <= 22.0, "{:?}", seeded.at);
    assert!(seeded.last_of("large") <= 108.0, "{:?}", seeded.at);
}

/// Writes the bottleneck (a write takes two builds' time, the budget never
/// binds): every index is built long before it is written, so the sink
/// engine decides. With turns alone: tiny 10.2 to 12.2, small 24.2, mid 98.2
/// to 101.2, large 254.2 (mean 49.7). With a lane whose backfill ends in
/// sight written first: tiny 5.2 to 6.2, small 12.2 to 17.2, the mid ones
/// one after another from 40.2 to 98.2, large 256.2 (mean 37.5).
#[tokio::test(start_paused = true)]
async fn behind_a_slow_sink_the_lane_closest_to_its_seed_is_written_first() {
    let source = Sized::new(&MANY);
    let seeded = backfill(
        &source,
        Setup {
            write: Some(BUILD * 2),
            ..Setup::default()
        },
    )
    .await;
    assert!(seeded.last_of("tiny") <= 8.0, "{:?}", seeded.at);
    assert!(seeded.last_of("small") <= 20.0, "{:?}", seeded.at);
    assert!(
        seeded.first_of("mid") <= 50.0 && seeded.first_of("mid") * 2.0 <= seeded.last_of("mid"),
        "{:?}",
        seeded.at
    );
    assert!(seeded.mean() <= 40.0, "{:?}", seeded.at);
    assert!(seeded.last_of("large") <= 260.0, "{:?}", seeded.at);
}

/// The same with a budget that holds only a few batches: the lanes stay
/// shallow, a release's room goes to the walk that waited for it longest
/// (the gate's G6), and the order is the turns', as before (small 23.2, mid
/// 97.2 to 102.2, large 275.2); only the tiny indexes, built before the
/// budget fills, go ahead (5.2 to 7.2, from 9.2 to 11.2). Nothing is slower
/// than with turns alone.
#[tokio::test(start_paused = true)]
async fn a_budget_of_a_few_batches_keeps_the_turns_and_starves_no_index() {
    let source = Sized::new(&MANY);
    let seeded = backfill(
        &source,
        Setup {
            write: Some(BUILD * 2),
            budget: Some(2048 * KIB),
            ..Setup::default()
        },
    )
    .await;
    assert!(seeded.last_of("tiny") <= 8.0, "{:?}", seeded.at);
    assert!(seeded.last_of("small") <= 26.0, "{:?}", seeded.at);
    assert!(seeded.last_of("mid") <= 104.0, "{:?}", seeded.at);
    assert!(seeded.last_of("large") <= 277.0, "{:?}", seeded.at);
}

/// One index stuck on a parked lane (its sink refuses every document until
/// every other index is seeded): the others are seeded as if it were not
/// there, and it is seeded once its lane is written again.
#[tokio::test(start_paused = true)]
async fn an_index_stuck_on_a_parked_lane_holds_back_no_other_indexs_seed() {
    let source = Sized::new(&MANY);
    let seeded = backfill(
        &source,
        Setup {
            stuck: Some("mid_a"),
            ..Setup::default()
        },
    )
    .await;
    let others = Seeded {
        at: seeded
            .at
            .iter()
            .filter(|(index, _)| index.as_str() != "mid_a")
            .map(|(index, at)| (index.clone(), *at))
            .collect(),
        large_before: BTreeMap::new(),
    };
    assert!(others.last_of("tiny") <= 4.0, "{:?}", seeded.at);
    assert!(others.last_of("small") <= 9.0, "{:?}", seeded.at);
    assert!(others.first_of("mid") <= 30.0, "{:?}", seeded.at);
    assert!(others.last_of("large") <= 109.0, "{:?}", seeded.at);
    let stuck = seeded.at.get("mid_a").copied().unwrap_or(0.0);
    assert!(
        stuck > others.last_of("large"),
        "the stuck index is seeded once its lane is written again: {:?}",
        seeded.at
    );
}

/// A resumed walk is not ranked by its whole table: `large` resumes with
/// ten batches left of its 65,536 rows, beside six fresh indexes of 6,400.
/// The source's estimate is the table's, not what is left of it, so the
/// walk is ranked as one of unknown length and, with the least left, is
/// seeded first, after 4.1 builds' time. Ranked by the table's estimate it
/// went last but for every fourth grant, and was seeded after 22.1, behind
/// two of the fresh indexes.
#[tokio::test(start_paused = true)]
async fn a_resumed_walk_is_not_ranked_by_its_whole_tables_estimate() {
    let source = Sized::new(&[
        ("large", 65_536),
        ("mid_a", 6_400),
        ("mid_b", 6_400),
        ("mid_c", 6_400),
        ("mid_d", 6_400),
        ("mid_e", 6_400),
        ("mid_f", 6_400),
    ]);
    let seeded = backfill(
        &source,
        Setup {
            resumed: Some(("large", 65_536 - 10 * BATCH as i64)),
            ..Setup::default()
        },
    )
    .await;
    assert!(
        seeded.last_of("large") < seeded.first_of("mid"),
        "{:?}",
        seeded.at
    );
    assert!(seeded.last_of("large") <= 6.0, "{:?}", seeded.at);
    assert_eq!(
        source.asked(),
        ["mid_a", "mid_b", "mid_c", "mid_d", "mid_e", "mid_f"],
        "the resumed walk is never asked for an estimate"
    );
}

/// The source is asked for an estimate once per walk that has keys to read,
/// and only when several indexes walk: an index with no row has no walk to
/// rank, and one index alone has nobody to go ahead of.
#[tokio::test(start_paused = true)]
async fn an_estimate_is_asked_once_per_walk_and_never_of_one_index_alone() {
    let source = Sized::new(&MANY);
    backfill(&source, Setup::default()).await;
    let mut walked: Vec<String> = MANY
        .iter()
        .filter(|(_, rows)| *rows > 0)
        .map(|(index, _)| (*index).to_owned())
        .collect();
    walked.sort();
    assert_eq!(source.asked(), walked);

    let alone = Sized::new(&[("alone", 6_400)]);
    let seeded = backfill(&alone, Setup::default()).await;
    assert_eq!(seeded.at.len(), 1, "{:?}", seeded.at);
    assert_eq!(alone.asked(), Vec::<String>::new());
}

/// An estimate the source fails to give fails no walk: every index is
/// backfilled and seeded, ordered as with a source that gives none.
#[tokio::test(start_paused = true)]
async fn an_estimate_that_cannot_be_read_fails_no_walk() {
    let source = Sized::new(&MANY).with_failing_estimates();
    let seeded = backfill(&source, Setup::default()).await;
    assert_eq!(seeded.at.len(), MANY.len(), "{:?}", seeded.at);
    assert!(seeded.last_of("tiny") <= 4.0, "{:?}", seeded.at);
    assert!(seeded.last_of("small") <= 9.0, "{:?}", seeded.at);
    assert!(seeded.last_of("large") <= 108.0, "{:?}", seeded.at);
}
