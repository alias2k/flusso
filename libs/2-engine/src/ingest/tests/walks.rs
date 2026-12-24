//! Walks at once (ADR 0012 stage 8a, slice 6b-3) against the harness of the
//! engine's own tests: a stuck index's walk holds no healthy index's walk,
//! and walking indexes share the backfill grants, fewest left first. `users` is the even
//! ids, `orders` the odd. Every wait is bounded.

use super::*;
use crate::ingest::snapshot::KEY_PAGE;

const LIMIT: Duration = Duration::from_secs(120);

/// How many of `users`' rows below `rows` the sink holds.
fn users_landed(recorder: &Recorder, rows: i64) -> usize {
    recorder
        .state()
        .keys()
        .filter(|id| **id % 2 == 0 && **id < rows)
        .count()
}

/// Rule 4 per index (6b-3): `orders`' sink refuses every document, so its
/// lane parks and its backfill batches stay charged, filling backfill's half
/// of the budget (two batches) for as long as it is stuck. `users` holds no
/// backfill bytes each time its batch is acknowledged, so it gets one more
/// and walks to the end beside it; with rule 4 for every index together
/// (backfill holding nothing) it would be refused until `orders` recovers.
#[tokio::test(start_paused = true)]
async fn a_stuck_index_walking_does_not_hold_a_healthy_indexs_walk() {
    let rows: i64 = 400;
    let db = Database::new(rows, Vec::new());
    let builder = Builder::two(
        &db,
        Behaviour {
            padding: 8 * KIB,
            ..Behaviour::default()
        },
    );
    let recorder = Recorder::seeded(false);
    recorder
        .refused_indexes
        .lock()
        .unwrap()
        .insert("orders".to_owned());
    let stop = Stop::new();
    let mut deployment = Deployment::with_lanes(
        Feed::new(&db).open(),
        Arc::clone(&builder),
        Arc::clone(&recorder),
        1 << 20,
    )
    .ingest(|ingest| {
        ingest
            .with_batch(batch(4))
            .with_builds(2)
            .with_stop(stop.clone())
    })
    .with_budget_shared_at(128 * KIB, 0.5);
    let watcher = {
        let recorder = Arc::clone(&recorder);
        let stop = stop.clone();
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            while users_landed(&recorder, rows) < (rows / 2) as usize
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let landed = users_landed(&recorder, rows);
            recorder.refused_indexes.lock().unwrap().clear();
            while recorder.state() != db.expected() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            stop.request();
            landed
        })
    };
    tokio::time::timeout(LIMIT * 4, deployment.run_to_end(0))
        .await
        .expect("the run ends at the stop");
    let landed = watcher.await.unwrap();
    assert_eq!(
        landed,
        (rows / 2) as usize,
        "users' walk lands beside orders stuck mid-walk"
    );
}

/// The same with each batch larger than half the budget (rule 2 never
/// admits one): `orders` holds one batch, the whole at the limit, and
/// `users` still gets its one batch past the limit each time its last was
/// let go. Rule 4 passes the limit too, as rule 5 does for live.
#[tokio::test(start_paused = true)]
async fn a_stuck_walk_at_the_limit_holds_no_healthy_walk_whose_batches_pass_half() {
    let rows: i64 = 400;
    let db = Database::new(rows, Vec::new());
    let builder = Builder::two(
        &db,
        Behaviour {
            padding: 8 * KIB,
            ..Behaviour::default()
        },
    );
    let recorder = Recorder::seeded(false);
    recorder
        .refused_indexes
        .lock()
        .unwrap()
        .insert("orders".to_owned());
    let stop = Stop::new();
    let mut deployment = Deployment::with_lanes(
        Feed::new(&db).open(),
        Arc::clone(&builder),
        Arc::clone(&recorder),
        1 << 20,
    )
    .ingest(|ingest| {
        ingest
            .with_batch(batch(4))
            .with_builds(2)
            .with_stop(stop.clone())
    })
    .with_budget_shared_at(32 * KIB, 0.5);
    let watcher = {
        let recorder = Arc::clone(&recorder);
        let stop = stop.clone();
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            while users_landed(&recorder, rows) < (rows / 2) as usize
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let landed = users_landed(&recorder, rows);
            recorder.refused_indexes.lock().unwrap().clear();
            while recorder.state() != db.expected() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            stop.request();
            landed
        })
    };
    tokio::time::timeout(LIMIT * 4, deployment.run_to_end(0))
        .await
        .expect("the run ends at the stop");
    let landed = watcher.await.unwrap();
    assert_eq!(
        landed,
        (rows / 2) as usize,
        "users' walk lands beside orders stuck mid-walk"
    );
}

/// Fairness (§3.9 §7, and the gate's G4″): two indexes walking at once, one
/// build at a time. The walk with fewer documents left goes first, so one of
/// two alike finishes before the other, and the other still gets every
/// fourth grant: neither waits for the other's whole walk.
#[tokio::test(start_paused = true)]
async fn two_backfilling_indexes_share_the_backfill_grants() {
    let rows: i64 = 64;
    let db = Database::new(rows, Vec::new());
    let builder = Builder::two(
        &db,
        Behaviour {
            delay: Some(Duration::from_millis(10)),
            ..Behaviour::default()
        },
    );
    let recorder = Recorder::seeded(false);
    let mut deployment =
        Deployment::new(Feed::new(&db), Arc::clone(&builder), Arc::clone(&recorder))
            .ingest(|ingest| ingest.with_batch(batch(4)).with_builds(1));
    tokio::time::timeout(LIMIT, deployment.run_to_end(0))
        .await
        .expect("the run ends with both walks");
    assert_eq!(recorder.state(), db.expected());
    let order: Vec<i64> = builder
        .grants
        .lock()
        .unwrap()
        .iter()
        .filter_map(|ids| ids.first().map(|id| id % 2))
        .collect();
    // While both walk: from the first grant of the walk that starts last to
    // the last grant of the walk that ends first.
    let starts_last = [0, 1]
        .into_iter()
        .filter_map(|kind| order.iter().position(|of| *of == kind))
        .max()
        .unwrap_or(0);
    let ends_first = [0, 1]
        .into_iter()
        .filter_map(|kind| order.iter().rposition(|of| *of == kind))
        .min()
        .unwrap_or(0);
    let both = order.get(starts_last..=ends_first).unwrap_or_default();
    assert!(
        both.len() >= 4,
        "the walks overlap for more than a round: {order:?}"
    );
    let longest = both
        .chunk_by(|a, b| a == b)
        .map(<[i64]>::len)
        .max()
        .unwrap_or(0);
    assert!(
        longest <= 3,
        "while both walk, neither is passed more than three times in a row: {order:?}"
    );
    assert!(
        both.windows(2).any(|pair| pair[0] == pair[1]),
        "the walk with less left takes grants in a row: {order:?}"
    );
}

/// K1 with several walks (6b-3), through the engine: `orders`' sink refuses
/// every document and its lane holds two items, so its builder blocks in its
/// third publish, right after its walk started its third page read (key reads
/// take 50 ms, builds 1 ms, two batches a page). Read inline, that read would
/// keep the one key-read permit and stop `users`' walk (five pages) at its
/// next page; on its own task it finishes, gives the permit back, and
/// `users` walks every page.
#[tokio::test(start_paused = true)]
async fn a_walk_blocked_on_a_full_lane_holds_no_other_walks_key_reads() {
    let rows: i64 = 2 * 5 * KEY_PAGE as i64;
    let db = Database::new(rows, Vec::new());
    let builder = Builder::two(
        &db,
        Behaviour {
            delay: Some(Duration::from_millis(1)),
            keys_delay: Some(Duration::from_millis(50)),
            ..Behaviour::default()
        },
    );
    let recorder = Recorder::seeded(false);
    recorder
        .refused_indexes
        .lock()
        .unwrap()
        .insert("orders".to_owned());
    let stop = Stop::new();
    let mut deployment = Deployment::with_lanes(
        Feed::new(&db).open(),
        Arc::clone(&builder),
        Arc::clone(&recorder),
        2,
    )
    .ingest(|ingest| {
        ingest
            .with_batch(batch(KEY_PAGE / 2))
            .with_builds(2)
            .with_stop(stop.clone())
    });
    let watcher = {
        let recorder = Arc::clone(&recorder);
        let stop = stop.clone();
        let db = Arc::clone(&db);
        tokio::spawn(async move {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
            while users_landed(&recorder, rows) < (rows / 2) as usize
                && tokio::time::Instant::now() < deadline
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            let landed = users_landed(&recorder, rows);
            recorder.refused_indexes.lock().unwrap().clear();
            while recorder.state() != db.expected() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            stop.request();
            landed
        })
    };
    tokio::time::timeout(LIMIT * 4, deployment.run_to_end(0))
        .await
        .expect("the run ends at the stop");
    let landed = watcher.await.unwrap();
    assert_eq!(
        landed,
        (rows / 2) as usize,
        "users walks every page beside orders blocked on its lane"
    );
}
