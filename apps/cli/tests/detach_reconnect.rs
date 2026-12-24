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

/// B-1 live. An index restaging (its target answered as gone) whose
/// restage is in flight across a replication reconnect reads its records
/// again under the new stream before it writes anything of the index. The
/// restage's read is answered "no record"; before that answer comes back,
/// the record changes (a detach of this process's own, as one whose answer
/// was lost leaves it) and the stream reopens. The restage acts on the read
/// made under the new stream: the lane is detached and nothing of the index
/// is written. Meanwhile the healthy index's lane passes `/wait` within a
/// few seconds of the reopen.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_restage_in_flight_across_a_reconnect_acts_on_the_records_read_under_the_new_stream() {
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
    let writer = live::meta_doc(&os_url, &alias).await.unwrap()["stamp"]["writer"]
        .as_str()
        .unwrap()
        .to_owned();

    // The next write of `t` finds its target gone and restages; the
    // restage's read is answered "no record", that answer held.
    let ids = format!("\"detach:{alias}\"");
    let target = alias.clone();
    let gone = Arc::new(AtomicBool::new(false));
    let once = Arc::clone(&gone);
    proxy.rule(move |seen| {
        if seen.path.starts_with("/_bulk")
            && seen.body.contains(&target)
            && !once.swap(true, Ordering::SeqCst)
        {
            Act::Missing
        } else if seen.path.contains("_mget") && seen.body.contains(&ids) {
            Act::HoldAnswer
        } else {
            Act::Pass
        }
    });
    live::commit(
        &pool,
        "UPDATE t SET name = 'after the restage' WHERE id = 1",
    )
    .await;
    flusso.until_lane("restaging").await;
    live::eventually(
        "the restage's read is answered and held",
        Duration::from_secs(30),
        || {
            let proxy = proxy.clone();
            let alias = alias.clone();
            async move {
                proxy.count(|seen| {
                    seen.path.contains("_mget")
                        && seen.body.contains(&format!("\"detach:{alias}\""))
                }) > 0
            }
        },
    )
    .await;

    // The record changes, then the stream reopens; only then does the held
    // answer come back.
    let mut record = live::hand_record(1, false);
    record["stamp"] = serde_json::json!({ "writer": writer, "seq": 1000 });
    live::put_meta(&os_url, &format!("detach:{alias}"), &record).await;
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

    // `t` acted on the fresh read: detached, nothing of it written.
    flusso.until_lane("detached").await;
    let after = live::commit(&pool, "UPDATE t SET name = 'while detached' WHERE id = 2").await;
    live::eventually("the slot confirms past the change", Duration::from_secs(30), || {
        let pool = pool.clone();
        let after = after.clone();
        async move { live::confirmed_flush(&pool, "s_restage").await >= live::lsn_value(&after) }
    })
    .await;
    let written: Vec<String> = proxy
        .seen()
        .into_iter()
        .skip(reopened_at)
        .filter(|seen| seen.bulk_to(&alias) || seen.bulk_to(&format!("{alias}_1")))
        .map(|seen| seen.line())
        .collect();
    assert!(
        written.is_empty(),
        "nothing of `t` written after the reopen: {written:?}"
    );
    let held = live::documents(&os_url, &alias).await;
    assert_eq!(held.get(&1), Some(&Some("before".to_owned())), "{held:?}");
    assert!(flusso.running(), "{}", flusso.stderr());
    flusso.stop();
}

/// No seed without the slot. A first backfill whose stream ends after the
/// walk was read but before the sink reached its end (its writes slowed)
/// writes no seed until the slot is held again; then the owed seed lands
/// with no second walk. With a gap written meanwhile by someone else, that
/// gap survives and the process stops at its read; its restart backfills.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_seed_owed_while_the_slot_is_lost_lands_once_it_is_held_again_with_no_second_walk() {
    for someone_else in [false, true] {
        let (_pg, pg_url) = live::postgres(&[]).await;
        let (_os, os_url) = common::start_opensearch().await;
        let proxy = OsProxy::start(&os_url).await;
        let admin = live::pool(&pg_url).await;
        live::insert(&admin, 1..=3000, "before").await;
        live::role(&admin, "fa").await;
        live::publish(&admin, "owed").await;
        let project = Project::new("owed", &live::as_role(&pg_url, "fa"), &proxy.url, "");
        proxy.rule(|seen| {
            if seen.path.starts_with("/_bulk") {
                Act::Delay(700)
            } else {
                Act::Pass
            }
        });

        let mut flusso = Flusso::start(&project, live::PACED).await;
        flusso
            .until_log("snapshot complete", Duration::from_secs(60))
            .await;
        live::deny_replication(&admin, "fa").await;
        live::eventually("the walsender is gone", Duration::from_secs(10), || {
            let admin = admin.clone();
            async move { live::walsender(&admin, "s_owed").await.is_none() }
        })
        .await;
        let alias = live::hash_alias(&os_url).await;
        // Every page lands; the seed waits for the slot.
        live::eventually("every page landed", Duration::from_secs(90), || {
            let os_url = os_url.clone();
            let alias = alias.clone();
            async move { live::documents(&os_url, &format!("{alias}_1")).await.len() == 3000 }
        })
        .await;
        proxy.heal();
        tokio::time::sleep(Duration::from_secs(3)).await;
        let marker = live::meta_doc(&os_url, &alias).await.unwrap();
        assert_eq!(
            marker["seeded"], false,
            "no seed without the slot: {marker}"
        );
        if someone_else {
            reqwest::Client::new()
                .post(format!("{os_url}/flusso_meta/_update/{alias}?refresh=true"))
                // As another process writes a gap: its own stamp with it.
                .json(&serde_json::json!({"doc": {
                    "gaps": [{"from": "0/1", "to": "0/2"}],
                    "stamp": {"writer": "another process", "seq": 1},
                }}))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        live::allow_replication(&admin, "fa").await;

        if someone_else {
            let status = flusso.exited(Duration::from_secs(60)).await;
            assert_eq!(status.code(), Some(1), "{}", flusso.stderr());
            let marker = live::meta_doc(&os_url, &alias).await.unwrap();
            assert_eq!(marker["seeded"], false, "{marker}");
            assert_eq!(
                marker["gaps"][0]["from"], "0/1",
                "the gap survives: {marker}"
            );
            let mut restarted = Flusso::start(&project, &[]).await;
            restarted.until_seeded().await;
            live::assert_index_equals_table(&os_url, &alias, &admin).await;
            restarted.stop();
        } else {
            flusso.until_seeded().await;
            assert_eq!(
                flusso.stderr().matches("starting snapshot").count(),
                1,
                "no second walk: {}",
                flusso.stderr()
            );
            live::assert_index_equals_table(&os_url, &alias, &admin).await;
            flusso.stop();
        }
    }
}

/// A lost answer never stops one process. The write that begins a rebuild
/// (on a sink that can rebuild) and the delete that commits a reattach (on
/// one that can't) land, but their answers come past the client's timeout;
/// then the walsender is terminated. flusso goes on (no exit) and the rebuild
/// or the reattach finishes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_lost_answer_to_a_record_write_never_stops_the_process() {
    for rebuild in [true, false] {
        let (_pg, pg_url) = live::postgres(&[]).await;
        let (_os, os_url) = common::start_opensearch().await;
        let proxy = OsProxy::start(&os_url).await;
        let pool = live::pool(&pg_url).await;
        live::insert(&pool, 1..=20, "before").await;
        let sink = if rebuild {
            "timeout_secs = 2"
        } else {
            "timeout_secs = 2\nbackfill = false"
        };
        let project = Project::new("lost", &pg_url, &proxy.url, sink);
        let mut flusso = Flusso::start(&project, &[]).await;
        if rebuild {
            flusso.until_seeded().await;
        } else {
            flusso.until_lane("open").await;
        }
        let alias = live::hash_alias(&os_url).await;
        live::detach_while_running(&mut flusso, &proxy, &os_url, &pool, 1000).await;
        let dropped = live::commit(&pool, "UPDATE t SET name = 'dropped' WHERE id <= 5").await;

        let lost = Arc::new(AtomicBool::new(false));
        let (target, once) = (
            format!("/flusso_meta/_doc/detach:{alias}"),
            Arc::clone(&lost),
        );
        let state = if rebuild {
            "\"rebuilding\""
        } else {
            "\"forgotten\""
        };
        proxy.rule(move |seen| {
            if seen.path.starts_with(&target)
                && seen.body.contains(state)
                && !once.swap(true, Ordering::SeqCst)
            {
                Act::LateAnswer(5_000)
            } else {
                Act::Pass
            }
        });
        let asked = if rebuild {
            flusso.admin(&["reindex", "t"])
        } else {
            flusso.admin(&["reattach", "t", "--sink", "primary", "--accept-gap"])
        };
        live::eventually(
            "the write's answer was lost",
            Duration::from_secs(60),
            || {
                let lost = Arc::clone(&lost);
                async move { lost.load(Ordering::SeqCst) }
            },
        )
        .await;
        tokio::time::sleep(Duration::from_secs(6)).await;
        assert!(live::terminate_walsender(&pool, "s_lost").await);
        if rebuild {
            flusso.until_seeded().await;
            flusso.until_lane("open").await;
            let (code, body) = live::wait_at(flusso.public, &dropped, "searchable", 10_000).await;
            assert_eq!(code, 200, "the rebuild finished: {body}");
            live::assert_index_equals_table(&os_url, &alias, &pool).await;
        } else {
            flusso.until_lane("open").await;
            let (code, body) = flusso.wait(&dropped, "applied").await;
            assert_eq!(
                (code, body["reason"].as_str()),
                (409, Some("gap")),
                "the reattach finished: {body}"
            );
        }
        assert!(live::record_gone(&os_url, &alias).await);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            flusso.running(),
            "rebuild {rebuild}: asked {asked:?}: {}",
            flusso.stderr()
        );
        flusso.stop();
    }
}

/// What OpenSearch answers to a records read of `alias` while the meta
/// index is in `state` (a read block, or closed): measured on the real
/// index, which is then put back.
async fn real_answer(os_url: &str, alias: &str, state: &str) -> (u16, &'static str) {
    let http = reqwest::Client::new();
    let set = |value: bool| {
        let http = http.clone();
        async move {
            if state == "closed" {
                let action = if value {
                    "_close"
                } else {
                    "_open?wait_for_active_shards=1"
                };
                http.post(format!("{os_url}/flusso_meta/{action}"))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
            } else {
                http.put(format!("{os_url}/flusso_meta/_settings"))
                    .json(&serde_json::json!({ "index.blocks.read": value }))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap();
            }
        }
    };
    set(true).await;
    let response = http
        .post(format!("{os_url}/flusso_meta/_mget"))
        .json(&serde_json::json!({ "ids": [alias, format!("detach:{alias}")] }))
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = response.text().await.unwrap();
    set(false).await;
    (status, Box::leak(body.into_boxed_str()))
}

/// Meta index unreadable for one index across a reconnect. With `t`'s
/// records refused (as OpenSearch itself answers a read-blocked and a closed
/// meta index), the stream reopened: `t`'s lane answers `starting`, its
/// sibling `u` passes, and `t` recovers once its records are readable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn one_index_whose_records_cant_be_read_answers_starting_while_its_sibling_passes() {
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
        Project::new("unread", &pg_url, &proxy.url, "").with_u("unread", &pg_url, &proxy.url, "");
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso
        .until_status("both seeded", Duration::from_secs(90), |s| {
            s["sinks"]["primary"]["indexes"]["t"] == "seeded"
                && s["sinks"]["primary"]["indexes"]["u"] == "seeded"
        })
        .await;
    let alias = live::hash_alias(&os_url).await;
    let blocked = real_answer(&os_url, &alias, "blocked").await;
    let closed = real_answer(&os_url, &alias, "closed").await;
    // As OpenSearch answers them: a read block refuses each document (in a
    // `200`), a closed index the whole request.
    assert!(blocked.1.contains("cluster_block_exception"), "{blocked:?}");
    assert!(closed.1.contains("index_closed_exception"), "{closed:?}");
    // A shard not ready, as OpenSearch answers it while the meta index's
    // primary is still allocating: retried by each read for up to its whole
    // bound, it holds only that index's lane (#502).
    let not_ready = (
        503,
        r#"{"error":{"type":"no_shard_available_action_exception","reason":"No shard available"},"status":503}"#,
    );
    for (round, (status, body)) in [not_ready, blocked, closed].into_iter().enumerate() {
        let ids = format!("\"detach:{alias}\"");
        proxy.rule(move |seen| {
            if seen.path.contains("_mget") && seen.body.contains(&ids) {
                Act::Answer(status, body)
            } else {
                Act::Pass
            }
        });
        let opened = openings(&flusso);
        assert!(live::terminate_walsender(&pool, "s_unread").await);
        let deadline = Instant::now() + Duration::from_secs(30);
        while openings(&flusso) == opened {
            assert!(
                Instant::now() < deadline,
                "never reopened: {}",
                flusso.stderr()
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        live::commit(
            &pool,
            &format!("UPDATE t SET name = 'round {round}' WHERE id = 1"),
        )
        .await;
        let position = live::commit(
            &pool,
            &format!("UPDATE u SET name = 'round {round}' WHERE id = 1"),
        )
        .await;
        let public = flusso.public;
        let ask = |index: &'static str, timeout: &'static str| {
            let position = position.clone();
            async move {
                let response = reqwest::Client::new()
                    .get(format!("http://{public}/wait"))
                    .query(&[
                        ("position", position.as_str()),
                        ("until", "searchable"),
                        ("index", index),
                        ("timeout_ms", timeout),
                    ])
                    .send()
                    .await
                    .unwrap();
                let code = response.status().as_u16();
                (
                    code,
                    response
                        .json::<serde_json::Value>()
                        .await
                        .unwrap_or_default(),
                )
            }
        };
        let asked = Instant::now();
        let (code, body) = ask("u", "10000").await;
        assert_eq!(code, 200, "{status}: the sibling passes: {body}");
        let sibling = asked.elapsed();
        let (code, body) = ask("t", "2000").await;
        assert_eq!(
            (code, body["reason"].as_str()),
            (503, Some("starting")),
            "{status}: {body}"
        );
        assert!(flusso.running(), "{status}: {}", flusso.stderr());
        let lanes =
            live::status(flusso.public).await.unwrap_or_default()["sinks"]["primary"]["lanes"]
                .clone();
        eprintln!("{status}: u searchable after {sibling:?}; t answers starting; lanes {lanes}");

        proxy.heal();
        let healed = Instant::now();
        let (code, body) = ask("t", "30000").await;
        assert_eq!(code, 200, "{status}: it recovers once readable: {body}");
        eprintln!(
            "{status}: t searchable {:?} after its records read again",
            healed.elapsed()
        );
    }
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
    flusso.stop();
}

/// The gap write's condition. A reattach's gap write is conditional on the
/// marker it read: with another writer's marker write landing between that
/// read and the gap write, OpenSearch refuses the gap write (409); the
/// reattach reads again (adopted: this process holds the slot) and writes
/// its gap over the new version, so the other write survives and the lane is
/// attached with its gap.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_gap_write_is_refused_by_a_marker_write_that_came_between_its_read_and_it() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    let project = Project::new("condition", &pg_url, &proxy.url, "backfill = false");
    let mut flusso = Flusso::start(&project, &[]).await;
    flusso.until_lane("open").await;
    live::commit(
        &pool,
        "INSERT INTO t SELECT g, 'live' FROM generate_series(1, 10) g",
    )
    .await;
    let alias = live::hash_alias(&os_url).await;
    live::detach_while_running(&mut flusso, &proxy, &os_url, &pool, 100).await;
    let inside = live::commit(&pool, "UPDATE t SET name = 'in the gap' WHERE id <= 5").await;

    let gap_write = format!("/flusso_meta/_update/{alias}");
    let held = Arc::new(AtomicBool::new(false));
    let once = Arc::clone(&held);
    proxy.rule(move |seen| {
        if seen.path.starts_with(&gap_write)
            && seen.body.contains("\"gaps\"")
            && !once.swap(true, Ordering::SeqCst)
        {
            Act::Hold
        } else {
            Act::Pass
        }
    });
    let reattach = {
        let private = flusso.private.to_string();
        std::thread::spawn(move || {
            std::process::Command::new(env!("CARGO_BIN_EXE_flusso"))
                .args([
                    "reattach",
                    "t",
                    "--sink",
                    "primary",
                    "--accept-gap",
                    "--server",
                    &private,
                ])
                .output()
                .unwrap()
        })
    };
    live::eventually("the gap write is held", Duration::from_secs(60), || {
        let held = Arc::clone(&held);
        async move { held.load(Ordering::SeqCst) }
    })
    .await;
    reqwest::Client::new()
        .post(format!("{os_url}/flusso_meta/_update/{alias}?refresh=true"))
        .json(&serde_json::json!({"doc": {"between": true, "stamp": {"writer": "another process", "seq": 1}}}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    proxy.release();
    let answered = reattach.join().unwrap();
    assert!(answered.status.success(), "{answered:?}");
    flusso.until_lane("open").await;
    let gap_writes: Vec<Option<u16>> = proxy
        .seen()
        .iter()
        .filter(|seen| {
            seen.path
                .starts_with(&format!("/flusso_meta/_update/{alias}"))
                && seen.body.contains("\"gaps\"")
        })
        .map(|seen| seen.status)
        .collect();
    assert_eq!(
        gap_writes,
        vec![Some(409), Some(200)],
        "the first gap write was refused on the version it read; the next stood on a new read"
    );
    let marker = live::meta_doc(&os_url, &alias).await.unwrap();
    assert_eq!(
        marker["between"], true,
        "the other write survives: {marker}"
    );
    assert_eq!(marker["gaps"].as_array().map(Vec::len), Some(1), "{marker}");
    assert!(live::record_gone(&os_url, &alias).await);
    let (code, body) = flusso.wait(&inside, "applied").await;
    assert_eq!(
        (code, body["reason"].as_str()),
        (409, Some("gap")),
        "{body}"
    );
    assert!(flusso.running(), "{}", flusso.stderr());
    flusso.stop();
}

/// A stop during a failed reconnect. A change is read but its write held
/// (the lane's backlog); then flusso's connections are cut on its side only
/// (the server keeps the old walsender, which holds the slot until
/// `wal_sender_timeout`), so its reconnects fail on a busy slot. A stop then
/// drains the backlog once its write is let through, and exits at once, not
/// at its deadline: with code 1, since no stream takes its final position
/// (#371's rule). The change is indexed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_stop_during_a_failed_reconnect_drains_its_backlog_and_exits_at_once() {
    let (pg, pg_url) = live::postgres(&["wal_sender_timeout=120s"]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    live::insert(&pool, 1..=10, "before").await;
    let pg_port = pg.get_host_port_ipv4(5432).await.unwrap();
    let pg_proxy = live::PgProxy::start(pg_port).await;
    let project = Project::new("sever", &pg_proxy.url("postgres:postgres"), &proxy.url, "");
    let mut flusso = Flusso::start(&project, &["--shutdown-timeout-secs", "30"]).await;
    flusso.until_seeded().await;
    let alias = live::hash_alias(&os_url).await;
    let applied = live::commit(&pool, "UPDATE t SET name = 'applied' WHERE id = 1").await;
    let (code, body) = flusso.wait(&applied, "searchable").await;
    assert_eq!(code, 200, "{body}");

    // The backlog: a change read, its write held. Only a write sent after
    // the rule counts: the one that made `applied` searchable went before.
    let held = alias.clone();
    proxy.rule(move |seen| {
        if seen.bulk_to(&held) {
            Act::Hold
        } else {
            Act::Pass
        }
    });
    let written = proxy.count(|seen| seen.bulk_to(&alias));
    live::commit(&pool, "UPDATE t SET name = 'in the backlog' WHERE id = 2").await;
    live::eventually(
        "the change's write is held",
        Duration::from_secs(30),
        || {
            let proxy = proxy.clone();
            let alias = alias.clone();
            async move { proxy.count(|seen| seen.bulk_to(&alias)) > written }
        },
    )
    .await;
    let holder = live::walsender(&pool, "s_sever").await.unwrap();

    pg_proxy.sever();
    flusso
        .until_log("is in use by Postgres backend", Duration::from_secs(60))
        .await;
    assert_eq!(
        live::walsender(&pool, "s_sever").await,
        Some(holder),
        "the old walsender holds the slot"
    );
    let stopping = Instant::now();
    flusso.signal("TERM");
    tokio::time::sleep(Duration::from_secs(1)).await;
    proxy.heal();
    proxy.release();
    let status = flusso.exit_within(Duration::from_secs(60));
    let took = stopping.elapsed();
    assert!(
        took < Duration::from_secs(10),
        "exited at once, not at its deadline: {took:?}\n{}",
        flusso.stderr()
    );
    assert_eq!(status.code(), Some(1), "{}", flusso.stderr());
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
}

/// `/wait` on index `t` alone for `position` at `level`: its status and body.
async fn wait_on_t(
    public: std::net::SocketAddr,
    position: &str,
    level: &str,
    timeout_ms: u64,
) -> (u16, serde_json::Value) {
    let response = reqwest::Client::new()
        .get(format!("http://{public}/wait"))
        .query(&[
            ("position", position),
            ("until", level),
            ("index", "t"),
            ("timeout_ms", &timeout_ms.to_string()),
        ])
        .send()
        .await
        .unwrap();
    let code = response.status().as_u16();
    (code, response.json().await.unwrap_or_default())
}

/// Issue #505, live. A reindex is killed before its seed, and the next
/// process, started with `--skip-backfill`, keeps the rebuild taking live
/// writes: a change lands in the new generation alone, and the slot confirms
/// it. The process after it starts with `t`'s records unreadable, so its
/// staging leaves `t` out; then they read again and the rebuild is found. A
/// fence at the change written before that start passes only once reads see
/// it: until the seed, it answers `rebuilding`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_start_with_a_rebuilds_records_unreadable_vouches_only_for_what_reads_see() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let proxy = OsProxy::start(&os_url).await;
    let pool = live::pool(&pg_url).await;
    live::commit(&pool, "CREATE TABLE u (id int PRIMARY KEY, name text)").await;
    live::insert(&pool, 1..=20, "before").await;
    live::commit(
        &pool,
        "INSERT INTO u SELECT g, 'before' FROM generate_series(1, 10) g",
    )
    .await;
    let project = Project::new("unread_rebuild", &pg_url, &proxy.url, "").with_u(
        "unread_rebuild",
        &pg_url,
        &proxy.url,
        "",
    );
    let mut first = Flusso::start(&project, &[]).await;
    first
        .until_status("both seeded", Duration::from_secs(90), |s| {
            s["sinks"]["primary"]["indexes"]["t"] == "seeded"
                && s["sinks"]["primary"]["indexes"]["u"] == "seeded"
        })
        .await;
    let alias = live::hash_alias(&os_url).await;
    let building = format!("{alias}_2");

    // The reindex creates its generation; every write to it is held, so it
    // never seeds, and the process is killed.
    let held = building.clone();
    proxy.rule(move |seen| {
        if seen.bulk_to(&held) {
            Act::Hold
        } else {
            Act::Pass
        }
    });
    let (ok, out, err) = first.admin(&["reindex", "t"]);
    assert!(ok, "reindex: {out} {err}");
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
    first.kill();
    // The dead process's held writes are dropped, never forwarded.
    proxy.release_failing();
    proxy.heal();

    // Started with `--skip-backfill`, the next process finds the rebuild
    // under way and keeps writing into it, nothing held.
    let mut skipping = Flusso::start(&project, &["--skip-backfill"]).await;
    let position = live::commit(&pool, "UPDATE t SET name = 'after' WHERE id = 1").await;
    live::eventually(
        "the change lands in the new generation",
        Duration::from_secs(60),
        || {
            let proxy = proxy.clone();
            let building = building.clone();
            async move {
                proxy.count(|seen| {
                    seen.bulk_to(&building)
                        && seen.body.contains("after")
                        && seen.status == Some(200)
                }) > 0
            }
        },
    )
    .await;
    live::eventually(
        "the slot confirms the change",
        Duration::from_secs(30),
        || {
            let pool = pool.clone();
            let position = position.clone();
            async move {
                live::confirmed_flush(&pool, "s_unread_rebuild").await >= live::lsn_value(&position)
            }
        },
    )
    .await;
    let (code, body) = wait_on_t(skipping.public, &position, "applied", 2_000).await;
    assert_eq!(
        (code, body["reason"].as_str()),
        (503, Some("rebuilding")),
        "{body}"
    );
    skipping.stop();

    let (status, blocked) = real_answer(&os_url, &alias, "blocked").await;
    let ids = format!("\"detach:{alias}\"");
    let unreadable = Arc::new(AtomicBool::new(true));
    let reading = Arc::clone(&unreadable);
    // The seed's alias move onto the new generation waits, so the rebuild
    // stays under way while the fence is asked.
    let seed = building.clone();
    proxy.rule(move |seen| {
        if reading.load(Ordering::SeqCst) && seen.path.contains("_mget") && seen.body.contains(&ids)
        {
            Act::Answer(status, blocked)
        } else if seen.method == "POST"
            && seen.path.starts_with("/_aliases")
            && seen.body.contains(&seed)
        {
            Act::Hold
        } else {
            Act::Pass
        }
    });
    let mut second = Flusso::start(&project, &[]).await;
    second
        .until_status("t left out", Duration::from_secs(60), |s| {
            s["sinks"]["primary"]["lanes"]["t"]["health"] == "restaging"
        })
        .await;
    let (code, body) = wait_on_t(second.public, &position, "applied", 2_000).await;
    assert_eq!(
        (code, body["reason"].as_str()),
        (503, Some("starting")),
        "{body}"
    );

    unreadable.store(false, Ordering::SeqCst);
    second
        .until_status("t open again", Duration::from_secs(60), |s| {
            s["sinks"]["primary"]["lanes"]["t"]["health"] == "open"
        })
        .await;
    let (code, body) = wait_on_t(second.public, &position, "applied", 5_000).await;
    let read = live::documents(&os_url, &alias).await;
    assert_eq!(
        read[&1].as_deref(),
        Some("before"),
        "reads still see the old generation"
    );
    assert_ne!(
        code, 200,
        "the fence passed a change reads don't see: {body}"
    );
    assert_eq!(body["reason"], "rebuilding", "{body}");

    proxy.heal();
    proxy.release();
    second.until_seeded().await;
    let (code, body) = wait_on_t(second.public, &position, "searchable", 30_000).await;
    assert_eq!(code, 200, "{body}");
    live::assert_index_equals_table(&os_url, &alias, &pool).await;
    second.stop();
}
