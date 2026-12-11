use std::time::Duration;

use tokio::time::Instant;

use super::{Drained, Progress, StopSignal, Throttle, unbuilt_indexes, within};

const DEADLINE: Duration = Duration::from_secs(5);

#[tokio::test(start_paused = true)]
async fn a_drain_that_never_ends_is_given_up_at_the_deadline_naming_its_step() {
    let progress = Progress::default();
    let started = Instant::now();

    let drained = within(DEADLINE, &progress, std::future::pending(), async {
        progress.set("closing the HTTP surfaces");
        std::future::pending::<()>().await;
    })
    .await;

    assert_eq!(
        drained,
        Drained::TimedOut {
            step: "closing the HTTP surfaces"
        }
    );
    assert_eq!(started.elapsed(), DEADLINE);
}

#[tokio::test(start_paused = true)]
async fn a_second_signal_ends_the_drain_at_once() {
    let progress = Progress::default();
    let started = Instant::now();

    let drained = within(
        DEADLINE,
        &progress,
        async {
            tokio::time::sleep(Duration::from_secs(1)).await;
            StopSignal::Interrupt
        },
        std::future::pending::<()>(),
    )
    .await;

    assert_eq!(drained, Drained::Forced(StopSignal::Interrupt));
    assert_eq!(started.elapsed(), Duration::from_secs(1));
}

#[tokio::test(start_paused = true)]
async fn a_drain_that_finishes_in_time_returns_its_value() {
    let progress = Progress::default();

    let drained = within(DEADLINE, &progress, std::future::pending(), async {
        tokio::time::sleep(Duration::from_secs(2)).await;
        7
    })
    .await;

    assert_eq!(drained, Drained::Done(7));
}

#[cfg(unix)]
#[tokio::test]
async fn a_parent_that_is_still_there_is_not_reported_gone() {
    let parent = super::parent().unwrap();

    let watched = tokio::time::timeout(
        Duration::from_millis(300),
        super::parent_exited(parent, Duration::from_millis(10)),
    )
    .await;

    assert!(watched.is_err(), "the test runner is still flusso's parent");
}

#[cfg(unix)]
#[tokio::test]
async fn a_parent_that_is_no_longer_ours_is_reported_gone() {
    let gone = u32::MAX;

    let watched = tokio::time::timeout(
        Duration::from_secs(1),
        super::parent_exited(gone, Duration::from_millis(10)),
    )
    .await;

    assert_eq!(watched, Ok(gone));
}

#[tokio::test(start_paused = true)]
async fn a_side_step_ends_before_the_deadline_so_a_finished_drain_still_exits_cleanly() {
    let progress = Progress::default();
    let deadline = Instant::now() + Duration::from_secs(2);

    let drained = within(
        Duration::from_secs(2),
        &progress,
        std::future::pending(),
        async { super::side_step(deadline, std::future::pending()).await },
    )
    .await;

    assert_eq!(drained, Drained::Done(false), "given up on, but in time");
}

#[tokio::test(start_paused = true)]
async fn a_side_step_takes_at_most_its_own_bound() {
    let started = Instant::now();

    let done = super::side_step(started + Duration::from_secs(60), std::future::pending()).await;

    assert!(!done);
    assert_eq!(started.elapsed(), super::SIDE_STEP);
}

#[tokio::test(start_paused = true)]
async fn a_drain_that_is_already_done_wins_over_a_zero_deadline() {
    for _ in 0..100 {
        let drained = within(
            Duration::ZERO,
            &Progress::default(),
            std::future::pending(),
            async {},
        )
        .await;
        assert_eq!(drained, Drained::Done(()));
    }
}

#[test]
fn the_repeat_message_is_rate_limited_to_one_a_second() {
    let start = Instant::now();
    let mut throttle = Throttle::default();
    let shown: Vec<bool> = [0, 100, 900, 1_000, 1_100, 2_500]
        .iter()
        .map(|ms| throttle.allow(start + Duration::from_millis(*ms)))
        .collect();
    assert_eq!(shown, vec![true, false, false, true, false, true]);
}

/// A lane the drain is stuck on is named, with since when and why.
#[test]
fn a_parked_lane_is_named_in_the_deadline_message() {
    let lane = |health| daemon::LaneSnapshot {
        applied_position: None,
        searchable_position: None,
        outstanding: 1,
        stall_seconds: None,
        wal_behind_bytes: None,
        backfill_checkpoints: 0,
        health,
        parked_since: Some("2026-11-19T12:03:11Z".to_owned()),
        next_probe: Some("2026-11-19T12:04:11Z".to_owned()),
        reason: Some("refused: id 42 (mapper_parsing_exception)".to_owned()),
        rebuilding: None,
        attaching: false,
        seed_blocked: false,
        gaps: Vec::new(),
    };
    assert_eq!(
        super::lane_note("users", &lane(daemon::LaneHealthState::Refused)).as_deref(),
        Some(
            "lane users refused since 2026-11-19T12:03:11Z (refused: id 42 (mapper_parsing_exception))"
        )
    );
    let open = daemon::LaneSnapshot {
        parked_since: None,
        next_probe: None,
        reason: None,
        ..lane(daemon::LaneHealthState::Open)
    };
    assert_eq!(super::lane_note("users", &open), None);
}

/// O3 (6b-2): a stop cut short by its deadline names each index with
/// documents read and not built.
#[test]
fn a_stop_cut_short_names_each_index_left_with_documents_read() {
    let index = |name: &str| kernel::IndexName::try_new(name).unwrap();
    assert_eq!(unbuilt_indexes(&[]), "");
    assert_eq!(
        unbuilt_indexes(&[(index("orders"), 1200), (index("users"), 3)]),
        "orders: 1200 documents read and not built; users: 3 documents read and not built"
    );
}
