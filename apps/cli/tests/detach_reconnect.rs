//! One `flusso run` across replication reconnects, live (ADR 0012 stage 10,
//! slice 3's checklist): the walsender terminated, the stream reopened, the
//! records read again under the new stream.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-cli --run-ignored all -E 'binary(detach_reconnect)'
//! ```

#![cfg(unix)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    unused_crate_dependencies
)]

mod common;
#[path = "common/live.rs"]
mod live;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use live::{Act, Flusso, OsProxy, Project};

/// How many times the log says a replication stream opened.
fn openings(flusso: &Flusso) -> usize {
    flusso.stderr().matches("opened replication stream").count()
}

/// A reconnect on a quiet database. After the walsender is terminated,
/// `/wait` for an already applied position passes within about a second of
/// the stream reopening (the wake), at both levels.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn after_a_reconnect_on_a_quiet_database_an_applied_position_passes_within_a_second() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let pool = live::pool(&pg_url).await;
    live::insert(&pool, 1..=10, "before").await;
    let project = Project::new("quiet", &pg_url, &os_url, "");
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso.until_seeded().await;
    let applied = live::commit(&pool, "UPDATE t SET name = 'applied' WHERE id = 1").await;
    for level in ["applied", "searchable"] {
        let (code, body) = flusso.wait(&applied, level).await;
        assert_eq!(code, 200, "{level}: {body}");
    }

    for round in 0..3 {
        let opened = openings(&flusso);
        assert!(
            live::terminate_walsender(&pool, "s_quiet").await,
            "round {round}"
        );
        let deadline = Instant::now() + Duration::from_secs(30);
        while openings(&flusso) == opened {
            assert!(
                Instant::now() < deadline,
                "never reopened: {}",
                flusso.stderr()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let reopened = Instant::now();
        for level in ["applied", "searchable"] {
            let (code, body) = live::wait_at(flusso.public, &applied, level, 5_000).await;
            assert_eq!(code, 200, "round {round}, {level}: {body}");
        }
        let took = reopened.elapsed();
        assert!(
            took < Duration::from_millis(1_500),
            "round {round}: passed {took:?} after the reopen"
        );
    }
    assert!(flusso.running(), "{}", flusso.stderr());
    flusso.stop();
}

/// A seed whose record delete fails. The rebuild's seed lands but its
/// forget of the record is refused once: the record is deleted at the seed's
/// read back or the next staging, and a later reconnect stops nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_seed_whose_record_delete_fails_deletes_it_later_and_a_reconnect_stops_nothing() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    live::insert(&pool, 1..=50, "before").await;
    let project = Project::new("forget", &pg_url, &proxy.url, "");
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso.until_seeded().await;
    let alias = live::hash_alias(&os_url).await;
    live::detach_while_running(&mut flusso, &proxy, &os_url, &pool, 1000).await;
    live::commit(&pool, "UPDATE t SET name = 'while detached' WHERE id <= 10").await;

    let refused = Arc::new(AtomicBool::new(false));
    let (target, once) = (
        format!("/flusso_meta/_doc/detach:{alias}"),
        Arc::clone(&refused),
    );
    proxy.rule(move |seen| {
        if seen.path.starts_with(&target)
            && seen.body.contains("\"forgotten\"")
            && !once.swap(true, Ordering::SeqCst)
        {
            Act::Refuse
        } else {
            Act::Pass
        }
    });
    let (ok, out, err) = flusso.admin(&["reindex", "t"]);
    assert!(ok, "reindex: {out} {err}");
    flusso.until_seeded().await;
    flusso.until_lane("open").await;
    live::eventually(
        "the seed's delete is refused once",
        Duration::from_secs(60),
        || {
            let refused = Arc::clone(&refused);
            async move { refused.load(Ordering::SeqCst) }
        },
    )
    .await;
    live::eventually(
        "the record is deleted later",
        Duration::from_secs(60),
        || {
            let os_url = os_url.clone();
            let alias = alias.clone();
            async move { live::record_gone(&os_url, &alias).await }
        },
    )
    .await;

    for _ in 0..2 {
        let opened = openings(&flusso);
        assert!(live::terminate_walsender(&pool, "s_forget").await);
        flusso
            .until_status("reopened", Duration::from_secs(30), |_| true)
            .await;
        let deadline = Instant::now() + Duration::from_secs(30);
        while openings(&flusso) == opened {
            assert!(
                Instant::now() < deadline,
                "never reopened: {}",
                flusso.stderr()
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }
    let after = live::commit(&pool, "UPDATE t SET name = 'after' WHERE id = 50").await;
    let (code, body) = live::wait_at(flusso.public, &after, "searchable", 10_000).await;
    assert_eq!(code, 200, "{body}");
    assert!(
        flusso.running(),
        "a reconnect stops nothing: {}",
        flusso.stderr()
    );
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
    flusso.stop();
}

/// Whether `seen` writes something of the index behind `alias`: anything but
/// a read of it (an `_mget` of its records, a search, a `GET`).
fn writes_of(seen: &live::Seen, alias: &str) -> bool {
    let touches = seen.path.contains(alias) || seen.body.contains(alias);
    let reads = seen.method == "GET"
        || seen.path.contains("_mget")
        || seen.path.contains("_search")
        || seen.path.contains("_refresh")
        || seen.path.contains("_count");
    touches && !reads
}

/// B-1 live. An index restaging (its target deleted) whose restage is in
/// flight across a replication reconnect reads its records again under the
/// new stream before it writes anything of the index; after the reconnect,
/// the healthy index's lane passes `/wait` within a few seconds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_restage_in_flight_across_a_reconnect_reads_its_records_before_it_writes() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    live::commit(&pool, "CREATE TABLE u (id int PRIMARY KEY, name text)").await;
    live::insert(&pool, 1..=10, "before").await;
    live::commit(
        &pool,
        "INSERT INTO u SELECT g, 'before' FROM generate_series(1, 10) g",
    )
    .await;
    let project =
        Project::new("restage", &pg_url, &proxy.url, "").with_u("restage", &pg_url, &proxy.url, "");
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso
        .until_status("both seeded", Duration::from_secs(90), |s| {
            s["sinks"]["primary"]["indexes"]["t"] == "seeded"
                && s["sinks"]["primary"]["indexes"]["u"] == "seeded"
        })
        .await;
    let alias = live::hash_alias(&os_url).await;

    // The target goes; the next write of `t` finds it gone and restages,
    // its first read held until the stream has reopened.
    let ids = format!("\"detach:{alias}\"");
    proxy.rule(move |seen| {
        if seen.path.contains("_mget") && seen.body.contains(&ids) {
            Act::Hold
        } else {
            Act::Pass
        }
    });
    let deleted = reqwest::Client::new()
        .delete(format!("{os_url}/{alias}_1"))
        .send()
        .await
        .unwrap();
    assert!(deleted.status().is_success());
    live::commit(&pool, "UPDATE t SET name = 'after the delete' WHERE id = 1").await;
    flusso.until_lane("restaging").await;
    let opened = openings(&flusso);
    assert!(live::terminate_walsender(&pool, "s_restage").await);
    let deadline = Instant::now() + Duration::from_secs(30);
    while openings(&flusso) == opened {
        assert!(
            Instant::now() < deadline,
            "never reopened: {}",
            flusso.stderr()
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reopened_at = proxy.seen().len();
    let reopened = Instant::now();
    proxy.heal();
    proxy.release();

    let healthy = live::commit(
        &pool,
        "UPDATE u SET name = 'after the reconnect' WHERE id = 1",
    )
    .await;
    let response = reqwest::Client::new()
        .get(format!("http://{}/wait", flusso.public))
        .query(&[
            ("position", healthy.as_str()),
            ("until", "searchable"),
            ("index", "u"),
            ("timeout_ms", "10000"),
        ])
        .send()
        .await
        .unwrap();
    let code = response.status().as_u16();
    assert_eq!(code, 200, "{:?}", response.text().await);
    assert!(
        reopened.elapsed() < Duration::from_secs(5),
        "u passed {:?} after the reopen",
        reopened.elapsed()
    );

    flusso.until_lane("open").await;
    let after: Vec<live::Seen> = proxy.seen().into_iter().skip(reopened_at).collect();
    let first_write = after.iter().position(|seen| writes_of(seen, &alias));
    let first_read = after.iter().position(|seen| {
        seen.path.contains("_mget") && seen.body.contains(&format!("\"detach:{alias}\""))
    });
    assert!(
        matches!((first_read, first_write), (Some(read), Some(write)) if read < write),
        "the records are read again before the first write: read {first_read:?}, write {first_write:?}: {:#?}",
        after.iter().map(live::Seen::line).collect::<Vec<_>>()
    );
    flusso.until_seeded().await;
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
    assert!(flusso.running(), "{}", flusso.stderr());
    flusso.stop();
}
