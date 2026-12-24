use serde_json::{Value, json};
use sink::SinkError;

use super::{Baseline, Judged, Shards, bytes, live_settings, loading_settings};
use crate::OpensearchSink;
use crate::config::TextAnalysis;
use crate::detachment::tests::Stub;
use crate::mapping::IndexOptions;
use crate::settings::IndexSettings;

const INDEX: &str = "users_00000001_1";
const ALIAS: &str = "users_00000001";
const STATE: &str = "GET /_cluster/state/metadata,routing_table/users_00000001_1?filter_path=\
    metadata.indices.*.primary_terms,routing_table.indices.*.shards.*.primary,\
    routing_table.indices.*.shards.*.state";
const DURABILITY: &str = "GET /users_00000001_1/_settings/index.translog.durability";
const SETTINGS: &str = "PUT /users_00000001_1/_settings";
const FLUSH: &str = "POST /users_00000001_1/_flush";
const MARKER: &str = "POST /flusso_meta/_update/users_00000001";

fn options(replicas: u32, settings: Value) -> IndexOptions {
    IndexOptions {
        number_of_shards: 1,
        number_of_replicas: replicas,
        text_analysis: TextAnalysis::Builtin,
        auto_subfields: true,
        settings: serde_json::from_value::<IndexSettings>(settings).unwrap(),
    }
}

fn plain() -> IndexOptions {
    options(0, json!({}))
}

/// The cluster state's answer for [`INDEX`] with these primary terms, every
/// primary in `state`.
fn state(terms: &[u64], state: &str) -> String {
    let numbered = |value: &dyn Fn(u64) -> Value| -> Value {
        terms
            .iter()
            .enumerate()
            .map(|(shard, term)| (shard.to_string(), value(*term)))
            .collect::<serde_json::Map<String, Value>>()
            .into()
    };
    json!({
        "metadata": { "indices": { INDEX: { "primary_terms": numbered(&|term| json!(term)) } } },
        "routing_table": { "indices": { INDEX: { "shards": numbered(&|_| json!([
            { "state": "UNASSIGNED", "primary": false },
            { "state": state, "primary": true },
        ])) } } },
    })
    .to_string()
}

fn durability(value: Option<&str>) -> String {
    match value {
        Some(value) => {
            json!({ INDEX: { "settings": { "index": { "translog": { "durability": value } } } } })
        }
        None => json!({ INDEX: { "settings": {} } }),
    }
    .to_string()
}

fn flushed() -> (u16, String) {
    (
        200,
        json!({ "_shards": { "total": 1, "successful": 1, "failed": 0 } }).to_string(),
    )
}

/// A stub whose index has `live` durability and whose cluster state answers
/// `shards` (a status and a body); everything else succeeds.
async fn cluster(live: Option<&'static str>, shards: (u16, String)) -> Stub {
    refusing(live, shards, "", 200).await
}

/// [`cluster`], answering the request `refused` with `status`.
async fn refusing(
    live: Option<&'static str>,
    shards: (u16, String),
    refused: &'static str,
    status: u16,
) -> Stub {
    Stub::start(move |line, _| match line {
        line if line == refused => (status, json!({ "error": "refused" }).to_string()),
        STATE => shards.clone(),
        DURABILITY => (200, durability(live)),
        FLUSH => flushed(),
        _ => (200, "{}".to_owned()),
    })
    .await
}

/// The stub's sink, with the option on and `backfills` as given.
fn sink(stub: &Stub, tuning: bool, backfills: bool) -> OpensearchSink {
    let mut sink = stub.sink().with_backfill(backfills);
    sink.backfill_tuning = tuning;
    sink
}

#[test]
fn a_generation_loads_with_async_durability_a_larger_translog_and_no_replicas() {
    assert_eq!(
        loading_settings(&options(2, json!({}))),
        json!({ "index": {
            "translog": { "durability": "async", "flush_threshold_size": "1gb" },
            "number_of_replicas": 0,
        } })
    );
}

#[test]
fn a_seed_gives_each_setting_its_configured_value_or_the_default() {
    assert_eq!(
        live_settings(&options(2, json!({}))),
        json!({ "index": {
            "translog": { "durability": "request", "flush_threshold_size": null },
            "number_of_replicas": 2,
        } })
    );
    let configured = options(
        2,
        json!({
            "translog.durability": "async",
            "translog": { "flush_threshold_size": "256mb" },
            "index.number_of_replicas": 3,
        }),
    );
    assert_eq!(
        live_settings(&configured),
        json!({ "index": {
            "translog": { "durability": "async", "flush_threshold_size": "256mb" },
            "number_of_replicas": 3,
        } })
    );
    assert_eq!(
        loading_settings(&configured),
        json!({ "index": {
            "translog": { "durability": "async", "flush_threshold_size": "1gb" },
            "number_of_replicas": 0,
        } }),
        "the loading values apply whatever is configured"
    );
}

#[test]
fn a_configured_flush_threshold_above_the_loading_one_is_kept_while_loading() {
    let larger = options(1, json!({ "translog.flush_threshold_size": "4gb" }));
    assert_eq!(
        loading_settings(&larger).pointer("/index/translog/flush_threshold_size"),
        Some(&json!("4gb"))
    );
    assert_eq!(
        live_settings(&larger).pointer("/index/translog/flush_threshold_size"),
        Some(&json!("4gb"))
    );
    let unreadable = options(1, json!({ "translog.flush_threshold_size": "plenty" }));
    assert_eq!(
        loading_settings(&unreadable).pointer("/index/translog/flush_threshold_size"),
        Some(&json!("1gb"))
    );
}

#[test]
fn replicas_opensearch_expands_itself_are_left_alone() {
    let expanding = options(1, json!({ "auto_expand_replicas": "0-2" }));
    assert_eq!(
        loading_settings(&expanding).pointer("/index/number_of_replicas"),
        None
    );
    assert_eq!(
        live_settings(&expanding).pointer("/index/number_of_replicas"),
        None
    );
    let off = options(1, json!({ "auto_expand_replicas": "false" }));
    assert_eq!(
        loading_settings(&off).pointer("/index/number_of_replicas"),
        Some(&json!(0))
    );
}

#[test]
fn byte_sizes_read_as_opensearch_writes_them() {
    assert_eq!(bytes(&json!("512mb")), Some(512 << 20));
    assert_eq!(bytes(&json!("1GB")), Some(1 << 30));
    assert_eq!(bytes(&json!("2g")), Some(2 << 30));
    assert_eq!(bytes(&json!("100")), Some(100));
    assert_eq!(bytes(&json!(100)), Some(100));
    assert_eq!(bytes(&json!("10kb")), Some(10 << 10));
    assert_eq!(bytes(&json!("1.5gb")), None);
    assert_eq!(bytes(&json!("big")), None);
    assert_eq!(bytes(&json!(true)), None);
}

#[test]
fn a_baseline_is_read_only_for_the_generation_it_was_recorded_for() {
    let terms = Baseline::Terms(vec![1, 2]);
    let marker = json!({ "active_generation": 3, "loading": terms.to_value(3) });
    assert_eq!(Baseline::read(&marker, 3), Some(terms));
    assert_eq!(Baseline::read(&marker, 4), None);
    assert_eq!(Baseline::read(&json!({ "active_generation": 3 }), 3), None);
    assert_eq!(
        Baseline::read(&json!({ "loading": null }), 3),
        None,
        "a cleared baseline"
    );
    assert_eq!(
        Baseline::read(&json!({ "loading": Baseline::Lost.to_value(3) }), 3),
        Some(Baseline::Lost)
    );
    assert_eq!(
        Baseline::read(
            &json!({ "loading": { "generation": 3, "primary_terms": ["one"] } }),
            3
        ),
        None,
        "terms that are not numbers are no baseline"
    );
}

/// The marker is updated in part, which merges objects: each baseline names
/// every key, so one written over another reads back as itself.
#[test]
fn a_baseline_written_over_another_replaces_it() {
    fn merged(mut under: Value, over: &Value) -> Value {
        for (key, value) in over.as_object().unwrap() {
            under[key] = value.clone();
        }
        under
    }
    let terms = Baseline::Terms(vec![4]);
    let over_terms = merged(terms.to_value(1), &Baseline::Lost.to_value(1));
    assert_eq!(
        Baseline::read(&json!({ "loading": over_terms }), 1),
        Some(Baseline::Lost)
    );
    let over_lost = merged(Baseline::Lost.to_value(1), &terms.to_value(1));
    assert_eq!(
        Baseline::read(&json!({ "loading": over_lost }), 1),
        Some(terms)
    );
}

#[test]
fn shards_are_read_from_the_cluster_state() {
    let read = |text: &str| Shards::read(&serde_json::from_str(text).unwrap(), INDEX);
    assert_eq!(
        read(&state(&[1, 3], "STARTED")),
        Some(Shards {
            terms: vec![1, 3],
            active: true
        })
    );
    assert!(read(&state(&[1], "RELOCATING")).unwrap().active);
    for inactive in ["UNASSIGNED", "INITIALIZING"] {
        assert!(!read(&state(&[1], inactive)).unwrap().active, "{inactive}");
    }
    assert_eq!(read("{}"), None, "an index the state doesn't name");
    let no_routing =
        json!({ "metadata": { "indices": { INDEX: { "primary_terms": { "0": 1 } } } } });
    assert_eq!(
        Shards::read(&no_routing, INDEX),
        Some(Shards {
            terms: vec![1],
            active: false
        }),
        "a primary the routing table doesn't show is not active"
    );
    let eleven: serde_json::Map<String, Value> = (0..11)
        .map(|shard| (shard.to_string(), json!(shard + 1)))
        .collect();
    let many = json!({ "metadata": { "indices": { INDEX: { "primary_terms": eleven } } } });
    assert_eq!(
        Shards::read(&many, INDEX).unwrap().terms,
        (1..=11).collect::<Vec<u64>>(),
        "terms are in shard order, not the order of their keys' text"
    );
}

#[test]
fn a_moved_term_or_an_inactive_primary_may_have_lost_writes() {
    let shards = |terms: &[u64], active| Shards {
        terms: terms.to_vec(),
        active,
    };
    assert_eq!(shards(&[1, 1], true).lost_since(&[1, 1]), None);
    assert!(shards(&[1, 2], true).lost_since(&[1, 1]).is_some());
    assert!(shards(&[1], true).lost_since(&[1, 1]).is_some());
    assert!(shards(&[1, 1], false).lost_since(&[1, 1]).is_some());
}

/// The baseline is in the marker before the loading settings go on, so no
/// write is acknowledged under them without one; and everything the guard
/// and the seed will need has answered before either.
#[tokio::test]
async fn the_baseline_is_recorded_before_the_loading_settings_go_on() {
    let stub = cluster(None, (200, state(&[1, 1], "STARTED"))).await;
    let terms = sink(&stub, true, true)
        .enter_loading(INDEX, ALIAS, 1, &plain())
        .await
        .unwrap();
    assert_eq!(terms, Some(vec![1, 1]));
    assert_eq!(stub.lines(), [STATE, DURABILITY, FLUSH, MARKER, SETTINGS]);
    assert_eq!(
        stub.body(3),
        json!({ "doc": { "loading": { "generation": 1, "primary_terms": [1, 1], "lost": false, "left": false } } })
    );
    assert_eq!(stub.body(4), loading_settings(&plain()));
}

/// A cluster that refuses the read of the terms, for any reason it will
/// refuse it again for (not only a missing permission), costs the tuning.
#[tokio::test]
async fn a_cluster_that_refuses_the_terms_loads_with_the_configured_settings() {
    for status in [403, 401, 404, 405, 400] {
        let stub = cluster(None, (status, "{}".to_owned())).await;
        let terms = sink(&stub, true, true)
            .enter_loading(INDEX, ALIAS, 1, &plain())
            .await
            .unwrap();
        assert_eq!(terms, None, "{status}");
        assert_eq!(stub.lines(), [STATE], "{status}: nothing is written");
    }
}

/// The seed of a loading generation flushes it. A role that may not is
/// found before anything is tuned, so its seed never fails on it.
#[tokio::test]
async fn a_role_that_may_not_flush_loads_with_the_configured_settings() {
    for status in [403, 401] {
        let stub = refusing(None, (200, state(&[1], "STARTED")), FLUSH, status).await;
        let terms = sink(&stub, true, true)
            .enter_loading(INDEX, ALIAS, 1, &plain())
            .await
            .unwrap();
        assert_eq!(terms, None);
        assert_eq!(
            stub.lines(),
            [STATE, DURABILITY, FLUSH],
            "no baseline and no setting is written"
        );
    }
    let down = refusing(None, (200, state(&[1], "STARTED")), FLUSH, 503).await;
    let failed = sink(&down, true, true)
        .enter_loading(INDEX, ALIAS, 1, &plain())
        .await;
    assert!(matches!(failed, Err(SinkError::Write(_))), "{failed:?}");
}

/// A cluster that refuses the loading settings (a setting it forbids, a rule
/// on the replica count) refuses the update whole: the baseline goes and the
/// index is backfilled as it is, at entry and where a staging puts them back.
#[tokio::test]
async fn a_cluster_that_refuses_the_loading_settings_backfills_with_the_configured_ones() {
    let stub = refusing(None, (200, state(&[1], "STARTED")), SETTINGS, 400).await;
    let terms = sink(&stub, true, true)
        .enter_loading(INDEX, ALIAS, 1, &plain())
        .await
        .unwrap();
    assert_eq!(terms, None);
    assert_eq!(
        stub.lines(),
        [
            STATE, DURABILITY, FLUSH, MARKER, SETTINGS, DURABILITY, MARKER
        ]
    );
    assert_eq!(stub.body(6), json!({ "doc": { "loading": null } }));

    let staged = refusing(None, (200, state(&[1], "STARTED")), SETTINGS, 400).await;
    let baseline = Some(Baseline::Terms(vec![1]));
    assert_eq!(
        judged(&staged, true, true, baseline, &plain())
            .await
            .unwrap(),
        Judged::Live
    );
    assert_eq!(
        staged.lines(),
        [
            STATE, DURABILITY, FLUSH, STATE, SETTINGS, DURABILITY, MARKER
        ]
    );
    assert_eq!(staged.body(6), json!({ "doc": { "loading": null } }));

    let down = refusing(None, (200, state(&[1], "STARTED")), SETTINGS, 503).await;
    let failed = sink(&down, true, true)
        .enter_loading(INDEX, ALIAS, 1, &plain())
        .await;
    assert!(matches!(failed, Err(SinkError::Write(_))), "{failed:?}");
    assert_eq!(
        down.lines().last().map(String::as_str),
        Some(SETTINGS),
        "the baseline stays: the next staging judges the generation"
    );
}

/// An index template, or an operator, may set `async` durability on flusso's
/// indexes. With no baseline in the marker that is never flusso's loading:
/// the index is neither replaced nor tuned, with the option on or off.
#[tokio::test]
async fn an_async_durability_flusso_did_not_set_is_never_taken_for_loading() {
    let stub = cluster(Some("async"), (200, state(&[1], "STARTED"))).await;
    for (tuning, backfills, expected) in [
        (true, true, Judged::Enter),
        (false, true, Judged::Live),
        (true, false, Judged::Live),
        (false, false, Judged::Live),
    ] {
        assert_eq!(
            judged(&stub, tuning, backfills, None, &plain())
                .await
                .unwrap(),
            expected,
            "tuning {tuning}, backfills {backfills}"
        );
    }
    assert_eq!(stub.lines(), Vec::<String>::new(), "nothing is asked");

    let entered = sink(&stub, true, true)
        .enter_loading(INDEX, ALIAS, 1, &plain())
        .await
        .unwrap();
    assert_eq!(entered, None);
    assert_eq!(stub.lines(), [STATE, DURABILITY], "nothing is written");

    let configured = options(0, json!({ "translog.durability": "async" }));
    let own = cluster(Some("async"), (200, state(&[1], "STARTED"))).await;
    let entered = sink(&own, true, true)
        .enter_loading(INDEX, ALIAS, 1, &configured)
        .await
        .unwrap();
    assert_eq!(
        entered,
        Some(vec![1]),
        "configured so, the index still loads without replicas, under the guard"
    );
}

#[tokio::test]
async fn a_generation_whose_primary_is_not_active_yet_keeps_its_settings() {
    let stub = cluster(None, (200, state(&[1], "INITIALIZING"))).await;
    let terms = sink(&stub, true, true)
        .enter_loading(INDEX, ALIAS, 1, &plain())
        .await
        .unwrap();
    assert_eq!(terms, None);
    assert_eq!(stub.lines(), [STATE]);
}

#[tokio::test]
async fn a_read_of_the_terms_that_failed_for_a_moment_fails_the_staging() {
    for status in [503, 429, 408] {
        let stub = cluster(None, (status, "{}".to_owned())).await;
        let entered = sink(&stub, true, true)
            .enter_loading(INDEX, ALIAS, 1, &plain())
            .await;
        match entered {
            Err(SinkError::Read(why)) => {
                assert!(why.contains("backfill_tuning = false"), "{why}");
            }
            other => panic!("{status}: expected a read error, got {other:?}"),
        }
        assert_eq!(stub.lines(), [STATE]);
    }
}

/// The seed's order: the configured settings, the flush, and only then the
/// terms, so a term unchanged covers everything the flush committed.
#[tokio::test]
async fn a_seed_restores_flushes_then_compares_and_marks_the_baseline_left() {
    let stub = cluster(Some("async"), (200, state(&[2], "STARTED"))).await;
    let options = options(1, json!({}));
    sink(&stub, true, true)
        .finish_loading(INDEX, ALIAS, 1, &[2], &options)
        .await
        .unwrap();
    assert_eq!(stub.lines(), [SETTINGS, FLUSH, STATE, MARKER]);
    assert_eq!(stub.body(0), live_settings(&options));
    assert_eq!(
        stub.body(3),
        json!({ "doc": { "loading": {
            "generation": 1, "primary_terms": null, "lost": false, "left": true,
        } } })
    );
}

/// A seed that took the settings back and then failed or waits (a blocked
/// old generation) leaves a complete generation unseeded. It is never tuned
/// again: its replicas would be dropped and copied at every staging.
#[tokio::test]
async fn a_generation_that_left_loading_is_never_tuned_again() {
    let stub = cluster(None, (200, state(&[1], "STARTED"))).await;
    for (tuning, backfills) in [(true, true), (false, true), (true, false)] {
        assert_eq!(
            judged(&stub, tuning, backfills, Some(Baseline::Left), &plain())
                .await
                .unwrap(),
            Judged::Live,
            "tuning {tuning}, backfills {backfills}"
        );
    }
    assert_eq!(
        stub.lines(),
        Vec::<String>::new(),
        "nothing is asked or set"
    );
    let marker = json!({ "loading": Baseline::Left.to_value(2) });
    assert_eq!(Baseline::read(&marker, 2), Some(Baseline::Left));
    assert_eq!(Baseline::read(&marker, 3), None, "another generation's");
}

/// The generation reads see gets the loading settings at a later staging
/// only while it is untouched: no checkpoint and no document, as when the
/// staging that created it failed before its baseline was recorded.
#[tokio::test]
async fn only_an_untouched_generation_reads_see_may_still_load() {
    const COUNT: &str = "GET /users_00000001_1/_count";
    async fn counting(status: u16, count: u64) -> Stub {
        Stub::start(move |line, _| match line {
            COUNT => (status, json!({ "count": count }).to_string()),
            _ => (200, "{}".to_owned()),
        })
        .await
    }
    let empty = counting(200, 0).await;
    assert!(sink(&empty, true, true).untouched(INDEX, false).await);
    assert_eq!(empty.lines(), [COUNT]);
    assert!(
        !sink(&empty, true, true).untouched(INDEX, true).await,
        "a backfill that recorded a checkpoint wrote to it"
    );
    assert_eq!(empty.lines(), [COUNT], "a checkpoint needs no count");

    let live_only = counting(200, 3).await;
    assert!(
        !sink(&live_only, true, true).untouched(INDEX, false).await,
        "a live-only index readers rely on"
    );
    for status in [403, 503] {
        let unread = counting(status, 0).await;
        assert!(
            !sink(&unread, true, true).untouched(INDEX, false).await,
            "{status}: a count that can't be read proves nothing"
        );
    }
}

#[tokio::test]
async fn a_seed_after_a_primary_was_allocated_again_is_refused() {
    let stub = cluster(Some("async"), (200, state(&[3], "STARTED"))).await;
    let refused = sink(&stub, true, true)
        .finish_loading(INDEX, ALIAS, 1, &[2], &plain())
        .await;
    match refused {
        Err(SinkError::TargetChanged(why)) => {
            assert!(why.contains("[2]") && why.contains("[3]"), "{why}");
        }
        other => panic!("expected TargetChanged, got {other:?}"),
    }
    assert_eq!(
        stub.lines(),
        [SETTINGS, FLUSH, STATE],
        "the baseline stays for the staging that replaces the generation"
    );
}

/// What the error says is the way out is one: the option off rebuilds after
/// a refused read, and does nothing for a read that failed for a moment.
#[tokio::test]
async fn a_seed_that_cannot_read_the_terms_is_refused_and_says_what_it_needs() {
    for (status, refused) in [(403, true), (503, false)] {
        let stub = cluster(Some("async"), (status, "{}".to_owned())).await;
        let failed = sink(&stub, true, true)
            .finish_loading(INDEX, ALIAS, 1, &[2], &plain())
            .await;
        match failed {
            Err(SinkError::Read(why)) => {
                assert!(why.contains(INDEX), "{why}");
                assert_eq!(why.contains("cluster:monitor/state"), refused, "{why}");
                assert_eq!(why.contains("backfill_tuning = false"), refused, "{why}");
            }
            other => panic!("expected a read error, got {other:?}"),
        }
        assert_eq!(stub.lines(), [SETTINGS, FLUSH, STATE]);
    }
}

#[tokio::test]
async fn a_flush_that_failed_on_a_shard_fails_the_seed() {
    let stub = Stub::start(|line, _| match line {
        FLUSH => (
            200,
            json!({ "_shards": { "total": 2, "successful": 1, "failed": 1 } }).to_string(),
        ),
        _ => (200, "{}".to_owned()),
    })
    .await;
    let failed = sink(&stub, true, true)
        .finish_loading(INDEX, ALIAS, 1, &[1], &plain())
        .await;
    assert!(matches!(failed, Err(SinkError::Write(_))), "{failed:?}");
    assert_eq!(stub.lines(), [SETTINGS, FLUSH], "no term is compared");
}

#[tokio::test]
async fn a_seed_whose_flush_is_refused_names_the_permission() {
    let stub = refusing(Some("async"), (200, state(&[1], "STARTED")), FLUSH, 403).await;
    let failed = sink(&stub, true, true)
        .finish_loading(INDEX, ALIAS, 1, &[1], &plain())
        .await;
    match failed {
        Err(SinkError::Write(why)) => assert!(why.contains("indices:admin/flush"), "{why}"),
        other => panic!("expected a write error, got {other:?}"),
    }
}

async fn judged(
    stub: &Stub,
    tuning: bool,
    backfills: bool,
    baseline: Option<Baseline>,
    options: &IndexOptions,
) -> sink::Result<Judged> {
    sink(stub, tuning, backfills)
        .judge_loading(INDEX, ALIAS, 1, baseline, options)
        .await
}

#[tokio::test]
async fn staging_resumes_a_loading_generation_whose_terms_stand() {
    let stub = cluster(Some("async"), (200, state(&[1], "STARTED"))).await;
    let baseline = Some(Baseline::Terms(vec![1]));
    assert_eq!(
        judged(&stub, true, true, baseline.clone(), &plain())
            .await
            .unwrap(),
        Judged::Loading(vec![1])
    );
    assert_eq!(stub.lines(), [STATE, DURABILITY], "nothing is written");

    let restored = cluster(None, (200, state(&[1], "STARTED"))).await;
    assert_eq!(
        judged(&restored, true, true, baseline, &plain())
            .await
            .unwrap(),
        Judged::Loading(vec![1])
    );
    assert_eq!(
        restored.lines(),
        [STATE, DURABILITY, FLUSH, STATE, SETTINGS],
        "a seed cut short after its settings: flushed and compared, then loading again"
    );
    assert_eq!(restored.body(4), loading_settings(&plain()));
}

/// A seed or a take-back cut between its settings and its flush leaves the
/// configured durability on and writes that may not be on disk. Putting the
/// loading settings back can end with the baseline dropped (the cluster
/// refuses them), so the flush and a comparison after it come first.
#[tokio::test]
async fn a_generation_resumed_after_a_cut_short_seed_is_flushed_and_compared_first() {
    let baseline = Some(Baseline::Terms(vec![1]));
    let refused = refusing(None, (200, state(&[1], "STARTED")), SETTINGS, 403).await;
    assert_eq!(
        judged(&refused, true, true, baseline.clone(), &plain())
            .await
            .unwrap(),
        Judged::Live
    );
    assert_eq!(
        refused.lines(),
        [
            STATE, DURABILITY, FLUSH, STATE, SETTINGS, DURABILITY, MARKER
        ]
    );

    let moved = allocated_again_during_the_flush(None).await;
    let judged_moved = judged(&moved, true, true, baseline, &plain()).await;
    assert!(
        matches!(judged_moved, Ok(Judged::Replace(_))),
        "{judged_moved:?}"
    );
    assert_eq!(
        moved.lines(),
        [STATE, DURABILITY, FLUSH, STATE],
        "the baseline stays and no setting is put"
    );
}

#[tokio::test]
async fn staging_replaces_a_loading_generation_that_may_have_lost_writes() {
    let baseline = Some(Baseline::Terms(vec![1]));
    for tuning in [true, false] {
        let moved = cluster(Some("async"), (200, state(&[2], "STARTED"))).await;
        let judged = judged(&moved, tuning, true, baseline.clone(), &plain()).await;
        assert!(
            matches!(judged, Ok(Judged::Replace(_))),
            "{tuning}: {judged:?}"
        );
        assert!(!moved.lines().iter().any(|line| line == MARKER));
    }
    let red = cluster(Some("async"), (200, state(&[1], "UNASSIGNED"))).await;
    let judged_red = judged(&red, true, true, baseline, &plain()).await;
    assert!(
        matches!(judged_red, Ok(Judged::Replace(_))),
        "{judged_red:?}"
    );
    assert_eq!(red.lines(), [STATE], "nothing is written");
}

#[tokio::test]
async fn staging_offers_the_loading_settings_only_to_a_run_that_loads() {
    let stub = cluster(None, (200, state(&[1], "STARTED"))).await;
    assert_eq!(
        judged(&stub, true, true, None, &plain()).await.unwrap(),
        Judged::Enter
    );
    for (tuning, backfills) in [(false, true), (true, false)] {
        assert_eq!(
            judged(&stub, tuning, backfills, None, &plain())
                .await
                .unwrap(),
            Judged::Live,
            "tuning {tuning}, backfills {backfills}"
        );
    }
    assert_eq!(stub.lines(), Vec::<String>::new());
}

/// A run that gives no loading settings (the option off, `--skip-backfill`,
/// `backfill = false`) takes them back from a generation left with them, in
/// the seed's order.
#[tokio::test]
async fn a_run_that_does_not_load_restores_a_generation_left_loading() {
    for (tuning, backfills) in [(false, true), (true, false), (false, false)] {
        let stub = cluster(Some("async"), (200, state(&[1], "STARTED"))).await;
        let baseline = Some(Baseline::Terms(vec![1]));
        assert_eq!(
            judged(&stub, tuning, backfills, baseline, &plain())
                .await
                .unwrap(),
            Judged::Live
        );
        assert_eq!(
            stub.lines(),
            [SETTINGS, FLUSH, STATE, MARKER],
            "tuning {tuning}, backfills {backfills}"
        );
        assert_eq!(stub.body(0), live_settings(&plain()));
        assert_eq!(stub.body(3), json!({ "doc": { "loading": null } }));
    }
}

/// A cluster whose primary term is 1 until the generation is flushed and 2
/// after: a primary allocated again while the settings were taken back.
async fn allocated_again_during_the_flush(live: Option<&'static str>) -> Stub {
    let flushed_once = std::sync::atomic::AtomicBool::new(false);
    Stub::start(move |line, _| match line {
        STATE if flushed_once.load(std::sync::atomic::Ordering::SeqCst) => {
            (200, state(&[2], "STARTED"))
        }
        STATE => (200, state(&[1], "STARTED")),
        DURABILITY => (200, durability(live)),
        FLUSH => {
            flushed_once.store(true, std::sync::atomic::Ordering::SeqCst);
            flushed()
        }
        _ => (200, "{}".to_owned()),
    })
    .await
}

/// The terms are compared after the flush, as at the seed, also when the
/// settings were already back (a take-back cut short after them): a primary
/// allocated again before the flush ended is never cleared as unharmed.
#[tokio::test]
async fn a_run_that_does_not_load_compares_the_terms_only_after_its_flush() {
    for live in [Some("async"), None] {
        let stub = allocated_again_during_the_flush(live).await;
        let baseline = Some(Baseline::Terms(vec![1]));
        let backfilling = judged(&stub, false, true, baseline.clone(), &plain()).await;
        assert!(
            matches!(backfilling, Ok(Judged::Replace(_))),
            "{live:?}: {backfilling:?}"
        );
        assert_eq!(stub.lines(), [SETTINGS, FLUSH, STATE], "{live:?}");

        let stub = allocated_again_during_the_flush(live).await;
        assert_eq!(
            judged(&stub, true, false, baseline, &plain())
                .await
                .unwrap(),
            Judged::Live
        );
        assert_eq!(stub.lines(), [SETTINGS, FLUSH, STATE, MARKER], "{live:?}");
        assert_eq!(
            stub.body(3),
            json!({ "doc": { "loading": { "generation": 1, "primary_terms": null, "lost": true, "left": false } } }),
            "{live:?}: marked, not cleared"
        );
    }
}

/// A run that backfills nothing can't build the generation again: it keeps
/// what reads have, with its configured settings, marked for a run that can.
#[tokio::test]
async fn a_run_that_backfills_nothing_marks_lost_writes_and_keeps_the_generation() {
    let stub = cluster(Some("async"), (200, state(&[2], "STARTED"))).await;
    let baseline = Some(Baseline::Terms(vec![1]));
    assert_eq!(
        judged(&stub, true, false, baseline, &plain())
            .await
            .unwrap(),
        Judged::Live
    );
    assert_eq!(stub.lines(), [SETTINGS, FLUSH, STATE, MARKER]);
    assert_eq!(
        stub.body(3),
        json!({ "doc": { "loading": { "generation": 1, "primary_terms": null, "lost": true, "left": false } } })
    );

    let later = cluster(None, (200, state(&[2], "STARTED"))).await;
    assert_eq!(
        judged(&later, true, false, Some(Baseline::Lost), &plain())
            .await
            .unwrap(),
        Judged::Live
    );
    assert_eq!(later.lines(), Vec::<String>::new(), "marked and restored");
    let backfilling = judged(&later, true, true, Some(Baseline::Lost), &plain()).await;
    assert!(
        matches!(backfilling, Ok(Judged::Replace(_))),
        "{backfilling:?}"
    );
}

/// Once a generation loads, a refused read of its terms never skips the
/// guard: with the option on the staging fails, with it off the writes
/// count as lost, whatever the refusal. A read that failed for a moment is
/// tried again either way.
#[tokio::test]
async fn staging_never_trusts_a_loading_generation_whose_terms_it_cannot_read() {
    let baseline = Some(Baseline::Terms(vec![1]));
    for status in [403, 404] {
        let stub = cluster(Some("async"), (status, "{}".to_owned())).await;
        let on = judged(&stub, true, true, baseline.clone(), &plain()).await;
        match on {
            Err(SinkError::Read(why)) => {
                assert!(why.contains("cluster:monitor/state"), "{why}");
            }
            other => panic!("expected a read error, got {other:?}"),
        }
        let off = judged(&stub, false, true, baseline.clone(), &plain()).await;
        assert!(matches!(off, Ok(Judged::Replace(_))), "{status}: {off:?}");
    }

    let down = cluster(Some("async"), (503, "{}".to_owned())).await;
    for tuning in [true, false] {
        match judged(&down, tuning, true, baseline.clone(), &plain()).await {
            Err(SinkError::Read(why)) => {
                assert!(!why.contains("backfill_tuning = false"), "{why}");
            }
            other => panic!("expected a read error, got {other:?}"),
        }
    }
}

/// The failed lookup of a setting is a failed read, not a failed write.
#[tokio::test]
async fn a_failed_lookup_of_the_durability_is_a_read_error() {
    let stub = refusing(None, (200, state(&[1], "STARTED")), DURABILITY, 503).await;
    let failed = judged(&stub, true, true, Some(Baseline::Terms(vec![1])), &plain()).await;
    assert!(matches!(failed, Err(SinkError::Read(_))), "{failed:?}");
}
