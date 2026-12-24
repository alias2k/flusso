//! A detached index rebuilt, live (ADR 0012 stage 10, slice 3's checklist):
//! the real `flusso run` over Postgres and OpenSearch, a detach started from
//! a record written by hand (nothing else detaches in this slice), then a
//! `reindex`.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-cli --run-ignored all -E 'binary(detach_rebuild)'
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

use std::time::Duration;

use live::{Act, Flusso, OsProxy, Project};

/// Rebuild to seed. A lane detached by its records is rebuilt by `reindex`:
/// while the new generation fills, `/wait` answers `rebuilding` past the
/// freeze and vouches up to it; after the seed, reads see every change made
/// while detached, and the record is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_detached_index_is_rebuilt_to_its_seed_and_reads_then_see_every_change() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    live::insert(&pool, 1..=50, "before").await;
    let project = Project::new("rebuild", &pg_url, &proxy.url, "");

    let mut flusso = Flusso::start(&project, &[]).await;
    let status = flusso.until_seeded().await;
    assert_eq!(
        status["sinks"]["primary"]["backfill_writes"]["source"], "suggested",
        "with neither `writes` nor `backfill_writes` set, the cluster's suggestion is taken: {}",
        status["sinks"]["primary"]["backfill_writes"]
    );
    let alias = live::hash_alias(&os_url).await;
    assert_eq!(
        live::generations(&os_url, &alias).await,
        vec![format!("{alias}_1")]
    );
    let applied = live::commit(&pool, "UPDATE t SET name = 'applied' WHERE id = 1").await;
    let (code, body) = flusso.wait(&applied, "searchable").await;
    assert_eq!(code, 200, "{body}");

    let detaching = live::detach_while_running(&mut flusso, &proxy, &os_url, &pool, 1000).await;
    let record = live::meta_doc(&os_url, &format!("detach:{alias}"))
        .await
        .unwrap();
    assert_eq!(record["state"], "detached", "{record}");
    assert!(
        record["stamp"]["writer"].is_string(),
        "the process wrote it: {record}"
    );

    live::commit(&pool, "UPDATE t SET name = 'while detached' WHERE id <= 10").await;
    live::commit(&pool, "DELETE FROM t WHERE id BETWEEN 11 AND 15").await;
    let after = live::commit(
        &pool,
        "INSERT INTO t SELECT g, 'new' FROM generate_series(51, 60) g",
    )
    .await;
    for position in [&detaching, &after] {
        let (code, body) = flusso.wait(position, "applied").await;
        assert_eq!(code, 503, "nothing past the freeze is vouched for: {body}");
        assert_eq!(body["reason"], "detached", "{body}");
    }
    let (code, body) = flusso.wait(&applied, "searchable").await;
    assert_eq!(
        code, 200,
        "the freeze is vouched for while detached: {body}"
    );
    // Read and confirmed past by the process, the changes still reach no
    // document.
    live::eventually("the slot confirms past the changes", Duration::from_secs(30), || {
        let pool = pool.clone();
        let after = after.clone();
        async move { live::confirmed_flush(&pool, "s_rebuild").await >= live::lsn_value(&after) }
    })
    .await;
    let read = live::documents(&os_url, &alias).await;
    assert_eq!(
        read.len(),
        50,
        "nothing of the lane is written while detached"
    );
    assert_eq!(read[&1].as_deref(), Some("applied"));

    // Hold the rebuild's writes to its new generation, so it is caught
    // filling.
    let building = format!("{alias}_2");
    let held = building.clone();
    proxy.rule(move |seen| {
        if seen.bulk_to(&held) {
            Act::Hold
        } else {
            Act::Pass
        }
    });
    let (ok, out, err) = flusso.admin(&["reindex", "t"]);
    assert!(ok, "reindex: {out} {err}");
    flusso
        .until_status("rebuilding", Duration::from_secs(60), |s| {
            s["sinks"]["primary"]["lanes"]["t"]["rebuilding"].is_u64()
        })
        .await;
    live::eventually(
        "the rebuild writes its generation",
        Duration::from_secs(60),
        || {
            let proxy = proxy.clone();
            let building = building.clone();
            async move { proxy.count(|seen| seen.bulk_to(&building)) > 0 }
        },
    )
    .await;
    flusso
        .until_status("backfilling", Duration::from_secs(30), |s| {
            s["sinks"]["primary"]["indexes"]["t"] == "backfilling"
        })
        .await;
    let (code, body) = flusso.wait(&after, "applied").await;
    assert_eq!(code, 503, "{body}");
    assert_eq!(body["reason"], "rebuilding", "{body}");
    let (code, body) = flusso.wait(&applied, "searchable").await;
    assert_eq!(
        code, 200,
        "the freeze is vouched for while rebuilding: {body}"
    );
    assert_eq!(
        live::documents(&os_url, &alias).await.len(),
        50,
        "reads stay on the old generation while the new one fills"
    );

    proxy.heal();
    proxy.release();
    flusso.until_seeded().await;
    flusso.until_lane("open").await;
    let (code, body) = flusso.wait(&after, "searchable").await;
    assert_eq!(code, 200, "{body}");
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
    assert!(
        live::record_gone(&os_url, &alias).await,
        "the record is gone"
    );
    assert_eq!(live::generations(&os_url, &alias).await, vec![building]);
    flusso.stop();
}

/// Rebuild resumed at a restart. A rebuild killed mid-walk, with writes
/// after the kill, is found `rebuilding` by the next start, which resumes the
/// walk from its checkpoint (it writes fewer documents than the table holds),
/// seeds, and the index equals the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_rebuild_killed_mid_walk_resumes_from_its_checkpoint_at_the_next_start() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    live::insert(&pool, 1..=20_000, "before").await;
    let project = Project::new("resume", &pg_url, &proxy.url, "");

    let mut flusso = Flusso::start(&project, live::PACED).await;
    flusso.until_seeded().await;
    let alias = live::hash_alias(&os_url).await;
    live::detach_while_running(&mut flusso, &proxy, &os_url, &pool, 50_000).await;
    live::commit(
        &pool,
        "UPDATE t SET name = 'while detached' WHERE id <= 100",
    )
    .await;

    // Each page of the rebuild lands a second late: the walk outlasts a
    // checkpoint (one every ten seconds).
    let building = format!("{alias}_2");
    let slowed = building.clone();
    proxy.rule(move |seen| {
        if seen.bulk_to(&slowed) {
            Act::Delay(1_000)
        } else {
            Act::Pass
        }
    });
    let (ok, out, err) = flusso.admin(&["reindex", "t"]);
    assert!(ok, "reindex: {out} {err}");
    flusso
        .until_status("a checkpoint", Duration::from_secs(90), |s| {
            s["sinks"]["primary"]["lanes"]["t"]["backfill_checkpoints"]
                .as_u64()
                .is_some_and(|n| n >= 1)
        })
        .await;
    flusso.kill();
    let written_before: usize = proxy.seen().iter().map(|s| s.indexed_into(&building)).sum();
    assert!(
        written_before < 20_000,
        "killed mid-walk: {written_before} written"
    );
    let record = live::meta_doc(&os_url, &format!("detach:{alias}"))
        .await
        .unwrap();
    assert_eq!(record["state"], "rebuilding", "{record}");

    live::commit(
        &pool,
        "UPDATE t SET name = 'after the kill' WHERE id BETWEEN 19900 AND 20000",
    )
    .await;
    live::commit(&pool, "DELETE FROM t WHERE id BETWEEN 1 AND 20").await;
    live::commit(
        &pool,
        "INSERT INTO t SELECT g, 'new' FROM generate_series(20001, 20050) g",
    )
    .await;

    proxy.heal();
    let seen_before_restart = proxy.seen().len();
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso
        .until_status("rebuilding again", Duration::from_secs(60), |s| {
            s["sinks"]["primary"]["lanes"]["t"]["rebuilding"].is_u64()
        })
        .await;
    let log = flusso.stderr();
    assert!(
        log.contains("a rebuild under way: the lane is attached and its walk resumes")
            && log.contains("requesting a resumed backfill"),
        "{log}"
    );
    flusso.until_seeded().await;
    flusso.until_lane("open").await;
    let written_after: usize = proxy
        .seen()
        .iter()
        .skip(seen_before_restart)
        .map(|s| s.indexed_into(&building))
        .sum();
    let rows = live::table(&pool).await.len();
    assert!(
        written_after < rows,
        "the walk resumed from its checkpoint: {written_after} written of {rows} rows"
    );
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
    assert!(
        live::record_gone(&os_url, &alias).await,
        "the record is gone"
    );
    assert_eq!(live::generations(&os_url, &alias).await, vec![building]);
    flusso.stop();
}

/// Issue #515, live: a rebuild's seed dies past its alias move, a start
/// with `--skip-backfill` demotes the rebuild and drops a delete, a reindex
/// begins another rebuild, and a start with `backfill = false` dies inside
/// its live-only demotion after it put the marker back on the generation
/// reads see. That generation still holds the deleted row's document. The
/// next start, with `backfill` on, must not seed it in place: the lane is
/// detached, nothing past the drop is vouched for, and a `reindex` rebuilds
/// it into a new generation that equals the table.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_rebuild_over_a_killed_seed_and_a_killed_demotion_never_seeds_what_reads_see() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    live::insert(&pool, 1..=50, "before").await;
    let project = Project::new("killed_seed", &pg_url, &proxy.url, "");

    // One: seeded on 1, detached, rebuilt into 2; the seed's marker write
    // (seeded, with no `detaching_from`: the rebuild's own marker carries
    // one) never answers, after its alias move dropped 1, and the process
    // dies.
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso.until_seeded().await;
    let alias = live::hash_alias(&os_url).await;
    let record_id = format!("detach:{alias}");
    live::detach_while_running(&mut flusso, &proxy, &os_url, &pool, 1000).await;
    let seeded_marker = format!("/flusso_meta/_doc/{alias}");
    proxy.rule(move |seen| {
        if seen.method == "PUT"
            && seen.path.split('?').next() == Some(seeded_marker.as_str())
            && seen.body.contains("\"seeded\":true")
            && !seen.body.contains("detaching_from")
        {
            Act::Hang
        } else {
            Act::Pass
        }
    });
    let (ok, out, err) = flusso.admin(&["reindex", "t"]);
    assert!(ok, "reindex: {out} {err}");
    let rebuilt = format!("{alias}_2");
    live::eventually("the seed moved the alias", Duration::from_secs(90), || {
        let os_url = os_url.clone();
        let alias = alias.clone();
        let rebuilt = rebuilt.clone();
        async move { live::generations(&os_url, &alias).await == vec![rebuilt] }
    })
    .await;
    flusso.kill();
    proxy.cut();
    proxy.heal();
    let record = live::meta_doc(&os_url, &record_id).await.unwrap();
    assert_eq!(record["state"], "rebuilding", "{record}");
    assert_eq!(
        record["serving"], 1,
        "the generation the seed dropped: {record}"
    );

    // Two, under `--skip-backfill`: the rebuild is demoted, naming what
    // reads see; a delete is dropped while the lane is detached; a reindex
    // begins another rebuild, whose writes never land.
    let mut flusso = Flusso::start(&project, &["--skip-backfill"]).await;
    flusso.until_lane("detached").await;
    // The demotion waits for the slot: decided by the read once it is held.
    live::eventually("the rebuild is demoted", Duration::from_secs(60), || {
        let os_url = os_url.clone();
        let record_id = record_id.clone();
        async move {
            live::meta_doc(&os_url, &record_id)
                .await
                .is_some_and(|record| record["state"] == "detached")
        }
    })
    .await;
    let record = live::meta_doc(&os_url, &record_id).await.unwrap();
    assert_eq!(record["state"], "detached", "{record}");
    assert_eq!(record["serving"], 2, "what reads see: {record}");
    let deleted = live::commit(&pool, "DELETE FROM t WHERE id = 1").await;
    live::eventually(
        "the slot confirms past the delete",
        Duration::from_secs(30),
        || {
            let pool = pool.clone();
            let deleted = deleted.clone();
            async move {
                live::confirmed_flush(&pool, "s_killed_seed").await >= live::lsn_value(&deleted)
            }
        },
    )
    .await;
    let next = format!("{alias}_3");
    let held = next.clone();
    proxy.rule(move |seen| {
        if seen.bulk_to(&held) {
            Act::Hang
        } else {
            Act::Pass
        }
    });
    let (ok, out, err) = flusso.admin(&["reindex", "t"]);
    assert!(ok, "reindex: {out} {err}");
    live::eventually("the rebuild began", Duration::from_secs(60), || {
        let os_url = os_url.clone();
        let record_id = record_id.clone();
        async move {
            live::meta_doc(&os_url, &record_id)
                .await
                .is_some_and(|record| record["state"] == "rebuilding")
        }
    })
    .await;
    flusso.kill();
    proxy.cut();
    proxy.heal();

    // Three, with `backfill = false`: the live-only demotion puts the
    // marker back on 2 and dies before its record.
    project.write("killed_seed", &pg_url, &proxy.url, "backfill = false");
    let record_path = format!("/flusso_meta/_doc/{record_id}");
    proxy.rule(move |seen| {
        if seen.method == "PUT" && seen.path.split('?').next() == Some(record_path.as_str()) {
            Act::Hang
        } else {
            Act::Pass
        }
    });
    let mut flusso = Flusso::spawn(&project, &[]);
    live::eventually(
        "the marker is put back on 2",
        Duration::from_secs(90),
        || {
            let os_url = os_url.clone();
            let alias = alias.clone();
            async move {
                live::meta_doc(&os_url, &alias)
                    .await
                    .is_some_and(|marker| marker["active_generation"] == 2)
            }
        },
    )
    .await;
    flusso.kill();
    proxy.cut();
    proxy.heal();
    let record = live::meta_doc(&os_url, &record_id).await.unwrap();
    assert_eq!(record["state"], "rebuilding", "{record}");
    let marker = live::meta_doc(&os_url, &alias).await.unwrap();
    assert_eq!(marker["seeded"], false, "{marker}");
    assert_eq!(
        live::documents(&os_url, &alias).await.get(&1).cloned(),
        Some(Some("before".to_owned())),
        "reads still see the deleted row"
    );

    // Four, with `backfill` on: detached again, never seeded in place.
    project.write("killed_seed", &pg_url, &proxy.url, "");
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso.until_lane("detached").await;
    let (code, body) = flusso.wait(&deleted, "applied").await;
    assert_ne!(code, 200, "the drop is never vouched for: {body}");
    assert_eq!(
        live::generations(&os_url, &alias).await,
        vec![rebuilt],
        "nothing was seeded"
    );
    let (ok, out, err) = flusso.admin(&["reindex", "t"]);
    assert!(ok, "reindex: {out} {err}");
    flusso.until_seeded().await;
    flusso.until_lane("open").await;
    let (code, body) = flusso.wait(&deleted, "searchable").await;
    assert_eq!(code, 200, "{body}");
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
    assert!(
        live::record_gone(&os_url, &alias).await,
        "the record is gone"
    );
    assert_eq!(
        live::generations(&os_url, &alias).await,
        vec![format!("{alias}_3")]
    );
    flusso.stop();
}
