//! The records of several indexes read together (`Records::detachments`):
//! one `_mget` for all, one wait for the meta index's shard for all, each
//! index decided from its own documents (#502, the second review of #504).

use futures::StreamExt;
use kernel::{ContentHash, IndexMapping, IndexName};
use serde_json::{Value, json};
use sink::{Detachment, Records};

use super::{Stub, stamp};

fn mapping_of(index: &str) -> IndexMapping {
    IndexMapping {
        index: IndexName::try_new(index).unwrap(),
        hash: ContentHash::new(1),
        fields: Vec::new(),
    }
}

/// `count` indexes, `index0` … `index{count - 1}`.
fn mappings(count: usize) -> Vec<IndexMapping> {
    (0..count)
        .map(|at| mapping_of(&format!("index{at}")))
        .collect()
}

/// The answer to an `_mget` of `body`'s ids: every document missing, but
/// those of `refused` (an index), each answered with `error`.
fn documents(body: &str, refused: Option<(&str, &Value)>) -> (u16, String) {
    let ids: Value = serde_json::from_str(body).unwrap();
    let docs: Vec<Value> = ids["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| {
            let id = id.as_str().unwrap();
            match refused {
                Some((index, error)) if id.ends_with(&format!("{index}_00000001")) => {
                    json!({ "_id": id, "error": error })
                }
                _ => json!({ "_id": id, "found": false }),
            }
        })
        .collect();
    (200, json!({ "docs": docs }).to_string())
}

/// Read `mappings` together through `stub`: every index's answer, by
/// position.
async fn read(stub: &Stub, mappings: Vec<IndexMapping>) -> Vec<sink::Result<Detachment>> {
    let count = mappings.len();
    let sink = stub.sink();
    let mut answers: Vec<Option<sink::Result<Detachment>>> = (0..count).map(|_| None).collect();
    let mut read = sink.detachments(mappings, stamp());
    while let Some((at, answer)) = read.next().await {
        assert!(answers[at].is_none(), "index {at} answered twice");
        answers[at] = Some(answer);
    }
    answers
        .into_iter()
        .map(|answer| answer.expect("every index answered"))
        .collect()
}

fn mgets(stub: &Stub) -> Vec<Value> {
    stub.lines()
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains("/_mget"))
        .map(|(at, _)| stub.body(at))
        .collect()
}

/// Every index's records in one `_mget`.
#[tokio::test]
async fn the_records_of_every_index_are_read_in_one_request() {
    let stub = Stub::start(|line, body| {
        if line.contains("/_mget") {
            return documents(body, None);
        }
        (500, "{}".to_owned())
    })
    .await;
    let answers = read(&stub, mappings(5)).await;
    assert!(answers.iter().all(Result::is_ok), "{answers:?}");
    let mgets = mgets(&stub);
    assert_eq!(mgets.len(), 1, "{:?}", stub.lines());
    assert_eq!(mgets[0]["ids"].as_array().unwrap().len(), 15);
}

/// Hundreds of indexes are read in requests of 100 indexes, one after
/// another.
#[tokio::test]
async fn hundreds_of_indexes_are_read_in_requests_of_a_hundred() {
    let stub = Stub::start(|line, body| {
        if line.contains("/_mget") {
            return documents(body, None);
        }
        (500, "{}".to_owned())
    })
    .await;
    let answers = read(&stub, mappings(250)).await;
    assert!(answers.iter().all(Result::is_ok));
    let sizes: Vec<usize> = mgets(&stub)
        .iter()
        .map(|body| body["ids"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [300, 300, 150]);
}

/// One index's documents refused in the answer fail that index alone; its
/// siblings are answered from the same request.
#[tokio::test]
async fn one_indexs_refused_documents_fail_that_index_alone() {
    let error = json!({ "type": "cluster_block_exception", "reason": "blocked" });
    let stub = Stub::start(move |line, body| {
        if line.contains("/_mget") {
            return documents(body, Some(("index1", &error)));
        }
        (500, "{}".to_owned())
    })
    .await;
    let answers = read(&stub, mappings(3)).await;
    assert!(answers[0].is_ok() && answers[2].is_ok(), "{answers:?}");
    let refused = answers[1].as_ref().unwrap_err().to_string();
    assert!(refused.contains("cluster_block_exception"), "{refused}");
    assert_eq!(mgets(&stub).len(), 1);
}

/// A meta shard not ready for some documents only: their indexes wait for
/// it, all together, one health wait; then only they are read again. The
/// others are answered at once.
#[tokio::test]
async fn indexes_whose_shard_is_not_ready_wait_for_it_together() {
    let error =
        json!({ "type": "no_shard_available_action_exception", "reason": "No shard available" });
    let first = std::sync::atomic::AtomicBool::new(true);
    let stub = Stub::start(move |line, body| {
        if line.contains("/_mget") {
            if first.swap(false, std::sync::atomic::Ordering::SeqCst) {
                let ids: Value = serde_json::from_str(body).unwrap();
                let docs: Vec<Value> = ids["ids"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|id| {
                        let id = id.as_str().unwrap();
                        if id.contains("index1_") || id.contains("index2_") {
                            json!({ "_id": id, "error": error })
                        } else {
                            json!({ "_id": id, "found": false })
                        }
                    })
                    .collect();
                return (200, json!({ "docs": docs }).to_string());
            }
            return documents(body, None);
        }
        if line.starts_with("GET /_cluster/health/flusso_meta") {
            return (
                200,
                json!({ "status": "yellow", "timed_out": false }).to_string(),
            );
        }
        (500, "{}".to_owned())
    })
    .await;
    let answers = read(&stub, mappings(4)).await;
    assert!(answers.iter().all(Result::is_ok), "{answers:?}");
    let healths = stub
        .lines()
        .iter()
        .filter(|line| line.starts_with("GET /_cluster/health/flusso_meta"))
        .count();
    assert_eq!(healths, 1, "one wait for every index: {:?}", stub.lines());
    let mgets = mgets(&stub);
    assert_eq!(mgets.len(), 2);
    let again: Vec<&str> = mgets[1]["ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap())
        .collect();
    assert_eq!(
        again,
        [
            "index1_00000001",
            "detach:index1_00000001",
            "stuck:index1_00000001",
            "index2_00000001",
            "detach:index2_00000001",
            "stuck:index2_00000001"
        ],
        "only the indexes that waited are read again"
    );
}

/// A request refused whole (here, as a proxy refuses any request naming
/// one index's records) is read again index by index: only that index
/// fails.
#[tokio::test]
async fn a_request_refused_whole_is_read_again_index_by_index() {
    let stub = Stub::start(|line, body| {
        if line.contains("/_mget") {
            if body.contains("detach:index1_00000001") {
                return (
                    400,
                    json!({ "error": { "type": "index_closed_exception" }, "status": 400 })
                        .to_string(),
                );
            }
            return documents(body, None);
        }
        (500, "{}".to_owned())
    })
    .await;
    let answers = read(&stub, mappings(3)).await;
    assert!(answers[0].is_ok() && answers[2].is_ok(), "{answers:?}");
    assert!(answers[1].is_err());
    assert_eq!(mgets(&stub).len(), 4, "the batch, then each index alone");
}

/// A request the destination refuses for the sink, not for an index (the
/// login refused), fails every index at once, each with the request's
/// error: no index is read alone, and no later request is sent.
#[tokio::test]
async fn a_refused_login_fails_every_index_at_once() {
    let stub = Stub::start(|_, _| {
        (
            401,
            json!({ "error": { "type": "security_exception" }, "status": 401 }).to_string(),
        )
    })
    .await;
    let answers = read(&stub, mappings(250)).await;
    for answer in &answers {
        let refused = answer.as_ref().unwrap_err().to_string();
        assert!(refused.contains("401"), "{refused}");
    }
    assert_eq!(stub.lines().len(), 1, "one request");
}

/// A request that gets no answer (the connection closed, as a timeout
/// ends one) fails every index at once: reading each alone, eight at once,
/// would take as many rounds of the timeout again against a destination
/// that never answers.
#[tokio::test]
async fn a_request_that_gets_no_answer_fails_every_index_at_once() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let accepted = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&accepted);
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            drop(socket);
        }
    });
    let sink = Stub::sink_at(&url);
    let mut read = sink.detachments(mappings(250), stamp());
    let mut failed = 0;
    while let Some((_, answer)) = read.next().await {
        let refused = answer.unwrap_err().to_string();
        assert!(
            refused.contains("reading the detach records failed"),
            "{refused}"
        );
        failed += 1;
    }
    assert_eq!(failed, 250, "every index answered");
    assert_eq!(
        accepted.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one request"
    );
}

/// A request the destination refuses for want of permissions (403) fails
/// every index at once, as a refused login does.
#[tokio::test]
async fn a_refused_permission_fails_every_index_at_once() {
    let stub = Stub::start(|_, _| {
        (
            403,
            json!({ "error": { "type": "security_exception" }, "status": 403 }).to_string(),
        )
    })
    .await;
    let answers = read(&stub, mappings(250)).await;
    for answer in &answers {
        let refused = answer.as_ref().unwrap_err().to_string();
        assert!(refused.contains("403"), "{refused}");
    }
    assert_eq!(stub.lines().len(), 1, "one request");
}

/// A refused login on the second `_mget` of a pass keeps the first's
/// answers and fails only the indexes still to read, with no third request.
#[tokio::test]
async fn a_refused_login_after_a_chunk_keeps_its_answers() {
    let stub = Stub::start(|line, body| {
        if line.contains("/_mget") {
            if body.contains("index0_00000001") {
                return documents(body, None);
            }
            return (401, json!({ "error": "unauthorized" }).to_string());
        }
        (500, "{}".to_owned())
    })
    .await;
    let answers = read(&stub, mappings(250)).await;
    assert_eq!(
        answers.iter().filter(|answer| answer.is_ok()).count(),
        100,
        "the first request's answers are kept"
    );
    assert!(
        answers[100..].iter().all(|answer| answer
            .as_ref()
            .unwrap_err()
            .to_string()
            .contains("401")),
        "the rest fail with the refusal"
    );
    assert_eq!(mgets(&stub).len(), 2, "no third request");
}
