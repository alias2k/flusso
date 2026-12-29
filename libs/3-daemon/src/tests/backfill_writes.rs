//! How many backfill writes each sink runs at once and how large one may be
//! (issue #665): the judges of `[concurrency] backfill_writes` and
//! `backfill_write_mib`, a start each refuses, and what `/status` shows per
//! sink once its engine staged.

use std::num::NonZeroUsize;
use std::sync::Arc;

use async_trait::async_trait;
use kernel::{Envelope, IndexMapping, IndexName, SinkName};
use sink::{Sink, WriteReport};

use super::committed::{backends_over, scripted, two_indexes};
use super::{primary, wait_until};
use crate::{
    BackfillWriteSnapshot, BackfillWritesSnapshot, Daemon, backfill_write_mib, backfill_writes,
};

fn set(count: u64, origin: config::Origin) -> Option<config::CountValue> {
    Some(config::CountValue { count, origin })
}

#[test]
fn backfill_writes_are_automatic_unless_set() {
    let mut config = two_indexes();
    assert_eq!(backfill_writes(&config).unwrap(), None);
    config.concurrency.backfill_writes = set(4, config::Origin::File);
    assert_eq!(
        backfill_writes(&config).unwrap(),
        Some(4),
        "as many as the default writes is the least"
    );
    config.concurrency.backfill_writes = set(64, config::Origin::File);
    assert_eq!(backfill_writes(&config).unwrap(), Some(64));
    config.concurrency.writes = NonZeroUsize::new(1);
    config.concurrency.backfill_writes = set(1, config::Origin::File);
    assert_eq!(backfill_writes(&config).unwrap(), Some(1));
}

#[test]
fn backfill_writes_are_refused_at_zero_below_writes_and_past_the_cap() {
    let mut config = two_indexes();
    for (count, origin, said) in [
        (
            0,
            config::Origin::File,
            "backfill_writes = 0 (set in flusso.toml's [concurrency] backfill_writes) would write \
             no backfill page",
        ),
        (
            3,
            config::Origin::Env,
            "backfill_writes = 3 (set by FLUSSO_BACKFILL_WRITES) is below the 4 writes at once \
             live changes take (the default of [concurrency] writes)",
        ),
        (
            65,
            config::Origin::Flag,
            "backfill_writes = 65 (set by --backfill-writes) is past the cap of 64 writes per sink",
        ),
    ] {
        config.concurrency.backfill_writes = set(count, origin);
        let refused = backfill_writes(&config).unwrap_err().to_string();
        assert!(refused.contains(said), "{refused}");
        assert!(
            refused.contains(
                "Set 4 to 64 with flusso.toml's [concurrency] backfill_writes, --backfill-writes \
                 or FLUSSO_BACKFILL_WRITES, or leave it unset"
            ),
            "{refused}"
        );
    }
    config.concurrency.writes = NonZeroUsize::new(8);
    config.concurrency.backfill_writes = set(6, config::Origin::File);
    let refused = backfill_writes(&config).unwrap_err().to_string();
    assert!(
        refused.contains(
            "is below the 8 writes at once live changes take ([concurrency] writes, --writes or \
             FLUSSO_WRITES)"
        ),
        "{refused}"
    );
}

/// A seeded sink that suggests a number of backfill writes, and 16 MiB in
/// flight beside them.
#[derive(Debug)]
struct Suggests(Option<usize>);

#[async_trait]
impl Sink for Suggests {
    async fn ensure_index(&self, _: &IndexMapping) -> sink::Result<sink::Ensured> {
        Ok(sink::Ensured::default())
    }
    async fn write(&self, _: &[Envelope], _: bool) -> sink::Result<WriteReport> {
        Ok(WriteReport::clean())
    }
    async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
        Ok(true)
    }
    async fn mark_seeded(&self, _: &IndexName) -> sink::Result<()> {
        Ok(())
    }
    async fn reindex(&self, _: &IndexMapping) -> sink::Result<()> {
        Ok(())
    }
    async fn backfill_capacity(&self) -> Option<sink::BackfillCapacity> {
        self.0
            .and_then(NonZeroUsize::new)
            .map(sink::BackfillCapacity::of)
            .map(|capacity| capacity.with_bytes_in_flight(std::num::NonZeroU64::new(16 << 20)))
    }
}

fn audit() -> SinkName {
    SinkName::try_new("audit").unwrap()
}

/// What `/status` shows of each sink's backfill writes once the daemon ran
/// with `config`, over one sink suggesting 8 and one with no opinion.
async fn shown(config: config::Config) -> Vec<Option<BackfillWritesSnapshot>> {
    shown_of(config)
        .await
        .into_iter()
        .map(|(writes, _)| writes)
        .collect()
}

/// As [`shown`], with how large each sink's backfill write may be.
async fn shown_of(
    config: config::Config,
) -> Vec<(
    Option<BackfillWritesSnapshot>,
    Option<BackfillWriteSnapshot>,
)> {
    let (source, _end) = scripted(vec![]);
    let sinks: Vec<(SinkName, Arc<dyn Sink>)> = vec![
        (primary(), Arc::new(Suggests(Some(8)))),
        (audit(), Arc::new(Suggests(None))),
    ];
    let running = Daemon::new(config, backends_over(Arc::new(source), sinks))
        .start()
        .await
        .unwrap();
    let status = running.status();
    assert!(
        status
            .snapshot()
            .sinks
            .values()
            .all(|sink| sink.backfill_writes.is_none() && sink.backfill_write.is_none()),
        "nothing is shown before a sink staged"
    );
    let run = tokio::spawn(running.run(std::future::pending::<()>()));
    wait_until("both sinks to stage", || {
        status
            .snapshot()
            .sinks
            .values()
            .all(|sink| sink.backfill_writes.is_some() && sink.backfill_write.is_some())
    })
    .await;
    run.abort();
    let snapshot = status.snapshot();
    ["primary", "audit"]
        .map(|sink| {
            let sink = &snapshot.sinks[sink];
            (sink.backfill_writes.clone(), sink.backfill_write.clone())
        })
        .to_vec()
}

fn snapshot(limit: usize, source: &'static str) -> Option<BackfillWritesSnapshot> {
    Some(BackfillWritesSnapshot {
        limit,
        source,
        in_use: limit,
    })
}

fn sized(bytes: Option<usize>, source: &'static str) -> Option<BackfillWriteSnapshot> {
    Some(BackfillWriteSnapshot { bytes, source })
}

#[test]
fn the_backfill_write_size_is_automatic_unless_set_and_refused_past_its_cap() {
    let mut config = two_indexes();
    assert_eq!(backfill_write_mib(&config).unwrap(), None);
    for mib in [0, 1, 1024] {
        config.concurrency.backfill_write_mib = set(mib, config::Origin::File);
        assert_eq!(
            backfill_write_mib(&config).unwrap(),
            Some(usize::try_from(mib).unwrap())
        );
    }
    for (origin, said) in [
        (
            config::Origin::File,
            "backfill_write_mib = 1025 (set in flusso.toml's [concurrency] backfill_write_mib) \
             is past the cap of 1024 MiB a write",
        ),
        (
            config::Origin::Env,
            "backfill_write_mib = 1025 (set by FLUSSO_BACKFILL_WRITE_MIB) is past the cap",
        ),
        (
            config::Origin::Flag,
            "backfill_write_mib = 1025 (set by --backfill-write-mib) is past the cap",
        ),
    ] {
        config.concurrency.backfill_write_mib = set(1025, origin);
        let refused = backfill_write_mib(&config).unwrap_err().to_string();
        assert!(refused.contains(said), "{refused}");
        assert!(
            refused.contains(
                "Set 0 to 1024 with flusso.toml's [concurrency] backfill_write_mib, \
                 --backfill-write-mib or FLUSSO_BACKFILL_WRITE_MIB (0 sizes it as a live write), or \
                 leave it unset"
            ),
            "{refused}"
        );
    }
}

#[tokio::test]
async fn the_status_shows_how_large_each_sinks_backfill_write_may_be() {
    const MIB: usize = 1 << 20;
    let sizes = |shown: Vec<(_, Option<BackfillWriteSnapshot>)>| -> Vec<_> {
        shown.into_iter().map(|(_, size)| size).collect()
    };
    assert_eq!(
        sizes(shown_of(two_indexes()).await),
        [sized(Some(2 * MIB), "suggested"), sized(None, "batch")],
        "unset: 16 MiB in flight over the sink's 8 writes, and no size for a sink with no opinion"
    );

    let mut config = two_indexes();
    config.concurrency.writes = NonZeroUsize::new(2);
    assert_eq!(
        sizes(shown_of(config).await),
        [sized(Some(8 * MIB), "suggested"), sized(None, "batch")],
        "`writes` set: the sink is still asked how large a write may be"
    );

    let mut config = two_indexes();
    config.concurrency.backfill_write_mib = set(3, config::Origin::Flag);
    assert_eq!(
        sizes(shown_of(config).await),
        [sized(Some(3 * MIB), "set"), sized(Some(3 * MIB), "set")],
        "a set size goes for every sink"
    );

    let mut config = two_indexes();
    config.concurrency.backfill_write_mib = set(0, config::Origin::File);
    assert_eq!(
        sizes(shown_of(config).await),
        [sized(None, "set"), sized(None, "set")],
        "0: a backfill write is sized as a live one"
    );
}

#[tokio::test]
async fn a_backfill_write_size_past_its_cap_stops_the_start() {
    let mut config = two_indexes();
    config.concurrency.backfill_write_mib = set(2048, config::Origin::Env);
    let (source, _end) = scripted(vec![]);
    let sink: Arc<dyn Sink> = Arc::new(Suggests(None));
    let error = Daemon::new(
        config,
        backends_over(Arc::new(source), vec![(primary(), sink)]),
    )
    .start()
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("backfill_write_mib = 2048 (set by FLUSSO_BACKFILL_WRITE_MIB) is past"),
        "{error}"
    );
}

#[tokio::test]
async fn the_status_shows_each_sinks_backfill_writes_and_where_they_came_from() {
    assert_eq!(
        shown(two_indexes()).await,
        [snapshot(8, "suggested"), snapshot(4, "writes")],
        "unset: each sink's own suggestion, else the live writes"
    );

    let mut config = two_indexes();
    config.concurrency.backfill_writes = set(12, config::Origin::Flag);
    assert_eq!(
        shown(config).await,
        [snapshot(12, "set"), snapshot(12, "set")],
        "a set number goes for every sink"
    );

    for writes in [1, 4, 6] {
        let mut config = two_indexes();
        config.concurrency.writes = NonZeroUsize::new(writes);
        assert_eq!(
            shown(config).await,
            [
                snapshot(writes, "writes_set"),
                snapshot(writes, "writes_set")
            ],
            "`writes` set and `backfill_writes` not: no sink's suggestion is taken"
        );
    }

    let mut config = two_indexes();
    config.concurrency.writes = NonZeroUsize::new(2);
    config.concurrency.backfill_writes = set(12, config::Origin::File);
    assert_eq!(
        shown(config).await,
        [snapshot(12, "set"), snapshot(12, "set")],
        "both set: the backfill number"
    );
}

#[tokio::test]
async fn backfill_writes_below_writes_stop_the_start() {
    let mut config = two_indexes();
    config.concurrency.backfill_writes = set(2, config::Origin::Flag);
    let (source, _end) = scripted(vec![]);
    let sink: Arc<dyn Sink> = Arc::new(Suggests(None));
    let error = Daemon::new(
        config,
        backends_over(Arc::new(source), vec![(primary(), sink)]),
    )
    .start()
    .await
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("backfill_writes = 2 (set by --backfill-writes) is below the 4 writes"),
        "{error}"
    );
}
