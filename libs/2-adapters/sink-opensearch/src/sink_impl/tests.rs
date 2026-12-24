use std::sync::{Arc, Mutex};

use kernel::{IndexName, SinkName};
use serde_json::json;
use sink::Sink;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use crate::{IndexTarget, OpensearchConfig, OpensearchSink, TextAnalysis};

/// A stand-in for OpenSearch answering each request with `answer(line,
/// count)`, `count` the number of earlier requests with the same line;
/// every request line is recorded.
async fn stub(
    answer: impl Fn(&str, usize) -> (u16, String) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = Arc::clone(&seen);
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let recorded = Arc::clone(&recorded);
            let answer = Arc::clone(&answer);
            tokio::spawn(async move {
                let mut socket = tokio::io::BufStream::new(socket);
                while let Some(line) = read_request(&mut socket).await {
                    let count = {
                        let mut recorded = recorded.lock().unwrap();
                        let count = recorded.iter().filter(|seen| **seen == line).count();
                        recorded.push(line.clone());
                        count
                    };
                    let (status, body) = answer(&line, count);
                    let response = format!(
                        "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                    socket.flush().await.unwrap();
                }
            });
        }
    });
    (url, seen)
}

async fn read_request(socket: &mut tokio::io::BufStream<tokio::net::TcpStream>) -> Option<String> {
    let mut length = 0usize;
    let mut request_line = String::new();
    if socket.read_line(&mut request_line).await.ok()? == 0 {
        return None;
    }
    loop {
        let mut line = String::new();
        if socket.read_line(&mut line).await.ok()? == 0 {
            return None;
        }
        if line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    socket.read_exact(&mut body).await.ok()?;
    Some(
        request_line
            .trim_end()
            .trim_end_matches(" HTTP/1.1")
            .to_owned(),
    )
}

fn sink(url: &str) -> OpensearchSink {
    let config = OpensearchConfig {
        url: kernel::Secret::Value(url.to_owned()),
        username: None,
        password: None,
        tls_verify: true,
        ca_file: None,
        batch_size: 1000,
        max_bytes: 10 * 1024 * 1024,
        timeout_secs: 5,
        max_retries: 0,
        pipeline: None,
        number_of_shards: 1,
        number_of_replicas: 0,
        refresh_interval: "1s".to_owned(),
        text_analysis: TextAnalysis::Builtin,
        auto_subfields: true,
        backfill_tuning: false,
        index_settings: Default::default(),
    };
    OpensearchSink::from_config(&SinkName::try_new("primary").unwrap(), &config).unwrap()
}

/// #479: a seed whose one-request alias swap is refused for another reason
/// (here an alias name OpenSearch rejects) reads the holders again and tries
/// the hash alias alone; that narrower attempt, refused by the old
/// generation's block, is the typed `RetireBlocked` too. The marker is never
/// written.
#[tokio::test]
async fn the_narrower_second_attempt_of_a_seed_is_retire_blocked_too() {
    let (url, seen) = stub(|line, count| match line {
        "GET /users_00000001_2/_settings/index.uuid" => (
            200,
            json!({ "users_00000001_2": { "settings": { "index": { "uuid": "u2" } } } })
                .to_string(),
        ),
        "GET /_alias/users_00000001,users" => (
            200,
            json!({ "users_00000001_1": { "aliases": { "users_00000001": {}, "users": {} } } })
                .to_string(),
        ),
        "GET /_cat/indices/users_00000001_*?h=index&format=json" => (
            200,
            json!([{ "index": "users_00000001_1" }, { "index": "users_00000001_2" }]).to_string(),
        ),
        "POST /_aliases" if count == 0 => (
            400,
            json!({ "error": { "type": "illegal_argument_exception",
                "reason": "an alias named [users] can't be added here" } })
            .to_string(),
        ),
        "POST /_aliases" => (
            403,
            json!({ "error": { "type": "cluster_block_exception",
                "reason": "index [users_00000001_1] blocked by: [FORBIDDEN/5/index read-only (api)];" } })
            .to_string(),
        ),
        _ => (200, "{}".to_owned()),
    })
    .await;
    let sink = sink(&url);
    sink.set_target(
        "users",
        IndexTarget {
            generation: "users_00000001_2".to_owned(),
            hash_alias: "users_00000001".to_owned(),
            seeded: false,
            single_shard: true,
            uuid: Some("u2".to_owned()),
            loading: None,
        },
    );

    let refused = sink
        .mark_seeded(&IndexName::try_new("users").unwrap())
        .await;
    match refused {
        Err(sink::SinkError::RetireBlocked {
            new,
            old,
            deletable,
            ..
        }) => {
            assert_eq!(new, "users_00000001_2");
            assert_eq!(old, "users_00000001_1");
            assert!(!deletable);
        }
        other => panic!("expected RetireBlocked, got {other:?}"),
    }
    let seen = seen.lock().unwrap().clone();
    assert_eq!(
        seen.iter().filter(|line| *line == "POST /_aliases").count(),
        2,
        "both attempts were made: {seen:?}"
    );
    assert!(
        !seen.iter().any(|line| line.contains("flusso_meta")),
        "the marker is not written: {seen:?}"
    );
}

/// What a seed of `users` asks beside its refresh and its aliases call, with
/// generation `staged` (uuid `u<staged>`) the one being seeded and `serving`
/// the one both aliases are on.
fn seed_answer(staged: u32, serving: u32, line: &str) -> Option<(u16, String)> {
    let staged_name = format!("users_00000001_{staged}");
    let serving_name = format!("users_00000001_{serving}");
    let mut generations = vec![serving_name.clone()];
    if staged != serving {
        generations.push(staged_name.clone());
    }
    let body = if line == format!("GET /{staged_name}/_settings/index.uuid") {
        json!({ staged_name: { "settings": { "index": { "uuid": format!("u{staged}") } } } })
    } else if line == "GET /_alias/users_00000001,users" {
        json!({ serving_name: { "aliases": { "users_00000001": {}, "users": {} } } })
    } else if line == "GET /_cat/indices/users_00000001_*?h=index&format=json" {
        json!(
            generations
                .iter()
                .map(|name| json!({ "index": name }))
                .collect::<Vec<_>>()
        )
    } else if line == "POST /flusso_meta/_mget" {
        json!({ "docs": [
            { "_id": "users_00000001", "found": false },
            { "_id": "detach:users_00000001", "found": false },
            { "_id": "stuck:users_00000001", "found": false },
        ] })
    } else if line.starts_with("POST /_bulk") {
        json!({ "errors": false, "took": 1, "items": [{ "index": { "status": 201 } }] })
    } else {
        return None;
    };
    Some((200, body.to_string()))
}

fn users() -> IndexName {
    IndexName::try_new("users").unwrap()
}

/// One upsert of `users`: a live change at `position`, a backfill row
/// without one.
fn upsert(id: &str, position: Option<u64>) -> Vec<kernel::Envelope> {
    vec![kernel::Envelope::upsert(
        users(),
        id,
        kernel::GenericValue::Map(Default::default()),
        position.map(kernel::Position::new),
        chrono::Utc::now(),
    )]
}

fn target(generation: u32, seeded: bool, single_shard: bool) -> IndexTarget {
    IndexTarget {
        generation: format!("users_00000001_{generation}"),
        hash_alias: "users_00000001".to_owned(),
        seeded,
        single_shard,
        uuid: Some(format!("u{generation}")),
        loading: None,
    }
}

/// The refresh requests the stub saw, in order.
fn refreshes(seen: &Mutex<Vec<String>>) -> Vec<String> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("/_refresh"))
        .cloned()
        .collect()
}

/// A backfill's writes force no refresh and leave their generation marked;
/// the seed refreshes it. The first caught-up write after the seed, with
/// documents or empty, sends no `_refresh` of its own for those marks.
#[tokio::test]
async fn a_seed_leaves_the_next_caught_up_write_nothing_to_refresh() {
    let (url, seen) =
        stub(|line, _| seed_answer(1, 1, line).unwrap_or((200, "{}".to_owned()))).await;
    for single_shard in [true, false] {
        seen.lock().unwrap().clear();
        let sink = sink(&url);
        sink.set_target("users", target(1, false, single_shard));

        sink.write(&upsert("1", None), false).await.unwrap();
        sink.write(&upsert("2", None), false).await.unwrap();
        assert_eq!(
            refreshes(&seen),
            [] as [&str; 0],
            "a backfill forces no refresh"
        );
        sink.mark_seeded(&users()).await.unwrap();
        assert_eq!(
            refreshes(&seen),
            ["POST /users_00000001_1/_refresh"],
            "the seed refreshes the generation"
        );

        let empty = sink.write(&[], true).await.unwrap();
        assert_eq!(empty.visibility, sink::Visibility::Immediate);
        let live = sink.write(&upsert("3", Some(1)), true).await.unwrap();
        assert_eq!(live.visibility, sink::Visibility::Immediate);
        assert_eq!(
            refreshes(&seen),
            ["POST /users_00000001_1/_refresh"],
            "single shard {single_shard}: nothing the seed refreshed is refreshed again"
        );
    }
}

/// A seed in place: the hash alias already serves the generation being
/// seeded, and an unforced live write went through the alias before the
/// index was found unseeded. The seed's refresh of the generation covers
/// that write too, so once the alias step is done its mark goes with the
/// generation's.
#[tokio::test]
async fn a_seed_in_place_drops_the_marks_made_through_the_alias() {
    let (url, seen) =
        stub(|line, _| seed_answer(1, 1, line).unwrap_or((200, "{}".to_owned()))).await;
    let sink = sink(&url);
    sink.set_target("users", target(1, true, false));
    sink.write(&upsert("1", Some(1)), false).await.unwrap();
    sink.set_target("users", target(1, false, false));
    sink.write(&upsert("2", None), false).await.unwrap();
    sink.mark_seeded(&users()).await.unwrap();

    let empty = sink.write(&[], true).await.unwrap();
    assert_eq!(empty.visibility, sink::Visibility::Immediate);
    assert_eq!(
        refreshes(&seen),
        ["POST /users_00000001_1/_refresh"],
        "the seed's refresh covered what was written through the alias too"
    );
}

/// A rebuild's seed refreshes the new generation and is then refused before
/// the aliases move (the old generation is blocked): the alias still serves
/// the old generation, which holds an unforced live write the seed did not
/// refresh. Its mark stays, so the next caught-up write refreshes it.
#[tokio::test]
async fn a_seed_that_fails_before_its_aliases_moved_keeps_the_aliass_mark() {
    let (url, seen) = stub(|line, count| match line {
        "POST /_aliases" if count == 0 => (
            403,
            json!({ "error": { "type": "cluster_block_exception",
                "reason": "index [users_00000001_1] blocked by: [FORBIDDEN/5/index read-only (api)];" } })
            .to_string(),
        ),
        _ => seed_answer(2, 1, line).unwrap_or((200, "{}".to_owned())),
    })
    .await;
    let sink = sink(&url);
    sink.set_target("users", target(1, true, true));
    sink.write(&upsert("1", Some(1)), false).await.unwrap();
    sink.set_target("users", target(2, false, true));
    sink.write(&upsert("2", None), false).await.unwrap();

    let refused = sink.mark_seeded(&users()).await;
    assert!(
        matches!(refused, Err(sink::SinkError::RetireBlocked { .. })),
        "{refused:?}"
    );
    assert_eq!(
        refreshes(&seen),
        ["POST /users_00000001_2/_refresh"],
        "the refused seed refreshed the new generation alone"
    );
    let empty = sink.write(&[], true).await.unwrap();
    assert_eq!(empty.visibility, sink::Visibility::Immediate);
    assert_eq!(
        refreshes(&seen),
        [
            "POST /users_00000001_2/_refresh",
            "POST /users_00000001/_refresh?ignore_unavailable=true",
        ],
        "the live write the old generation holds is refreshed through the alias, and the new \
         generation, which the seed refreshed, is not refreshed again"
    );

    sink.mark_seeded(&users()).await.unwrap();
    sink.write(&[], true).await.unwrap();
    assert_eq!(
        refreshes(&seen).len(),
        3,
        "the seed that lands refreshes once more and leaves nothing to refresh: {:?}",
        refreshes(&seen)
    );
}

/// The seed notes how far the marks go before it sends its refresh: a write
/// that returns while that refresh is out may have written after it, so its
/// mark stays for the next caught-up write.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_write_returning_during_the_seeds_refresh_keeps_its_mark() {
    let (refresh_seen, seen_by_test) = std::sync::mpsc::channel::<()>();
    let (release, released) = std::sync::mpsc::channel::<()>();
    let refresh_seen = Mutex::new(refresh_seen);
    let released = Mutex::new(released);
    let (url, seen) = stub(move |line, _| {
        if line == "POST /users_00000001_1/_refresh" {
            refresh_seen.lock().unwrap().send(()).unwrap();
            released.lock().unwrap().recv().unwrap();
        }
        seed_answer(1, 1, line).unwrap_or((200, "{}".to_owned()))
    })
    .await;
    let sink = Arc::new(sink(&url));
    sink.set_target("users", target(1, false, false));
    sink.write(&upsert("1", None), false).await.unwrap();

    let seeding = Arc::clone(&sink);
    let seed = tokio::spawn(async move { seeding.mark_seeded(&users()).await });
    tokio::task::spawn_blocking(move || seen_by_test.recv().unwrap())
        .await
        .unwrap();
    sink.write(&upsert("2", None), false).await.unwrap();
    release.send(()).unwrap();
    seed.await.unwrap().unwrap();
    assert_eq!(refreshes(&seen), ["POST /users_00000001_1/_refresh"]);

    let empty = sink.write(&[], true).await.unwrap();
    assert_eq!(empty.visibility, sink::Visibility::Immediate);
    assert_eq!(
        refreshes(&seen),
        [
            "POST /users_00000001_1/_refresh",
            "POST /users_00000001_1/_refresh?ignore_unavailable=true",
        ],
        "the write that returned during the seed's refresh is refreshed by the next caught-up \
         write"
    );
}

/// The review of round 11, S-4: a sink names its cluster by the
/// `cluster_uuid` `GET /` answers, so two URLs reaching one cluster (two
/// nodes, a hostname and its IP) name the same one; an answer without it,
/// or a refused request, is an error, never a guess.
#[tokio::test]
async fn a_sink_names_its_cluster_by_the_uuid_get_root_answers() {
    let (url, seen) = stub(|line, _| match line {
        "GET /" => (
            200,
            json!({ "name": "node-1", "cluster_name": "search", "cluster_uuid": "c1u2" })
                .to_string(),
        ),
        _ => (404, "{}".to_owned()),
    })
    .await;
    assert_eq!(sink(&url).cluster_uuid().await.unwrap(), "c1u2");
    assert_eq!(*seen.lock().unwrap(), ["GET /"]);

    let (url, _) = stub(|_, _| (200, json!({ "name": "node-1" }).to_string())).await;
    assert!(sink(&url).cluster_uuid().await.is_err());
    let (url, _) = stub(|_, _| (503, "{}".to_owned())).await;
    assert!(sink(&url).cluster_uuid().await.is_err());
}
