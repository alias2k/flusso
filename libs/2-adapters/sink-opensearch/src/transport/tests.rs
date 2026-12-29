use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kernel::{Envelope, GenericValue, IndexName, Position, SinkName};
use sink::{Sink, SinkError, Visibility};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};

use super::request_error;
use crate::{OpensearchConfig, OpensearchSink, TextAnalysis};

/// A real connection failure: a request to a local port nothing listens on.
async fn refused(url_for_port: impl Fn(u16) -> String) -> reqwest::Error {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    reqwest::Client::new()
        .get(url_for_port(port))
        .send()
        .await
        .expect_err("nothing listens on the port")
}

fn deepest_cause(error: &reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = error;
    while let Some(next) = cause.source() {
        cause = next;
    }
    cause.to_string()
}

#[tokio::test]
async fn the_source_chain_is_rendered_after_the_context() {
    let error = refused(|port| format!("http://127.0.0.1:{port}/_cat/indices")).await;
    let deepest = deepest_cause(&error);
    assert!(!error.to_string().contains(&deepest), "{error}");

    let message = request_error("listing indices failed", error).to_string();

    assert!(
        message
            .contains("listing indices failed: error sending request for url (http://127.0.0.1:"),
        "{message}"
    );
    assert!(message.ends_with(&deepest), "{message}");
}

#[tokio::test]
async fn credentials_in_the_url_never_reach_the_message() {
    let sent = refused(|port| format!("http://flusso-user:s3cret-pass@127.0.0.1:{port}/")).await;
    let message = request_error("index check failed", sent).to_string();
    assert!(!message.contains("s3cret-pass"), "{message}");
    assert!(!message.contains("flusso-user"), "{message}");

    let with_userinfo = refused(|port| format!("http://127.0.0.1:{port}/"))
        .await
        .with_url(
            "http://flusso-user:s3cret-pass@127.0.0.1:9200/"
                .parse()
                .unwrap(),
        );
    assert!(
        with_userinfo.to_string().contains("s3cret-pass"),
        "{with_userinfo}"
    );

    let message = request_error("index check failed", with_userinfo).to_string();

    assert!(!message.contains("s3cret-pass"), "{message}");
    assert!(!message.contains("flusso-user"), "{message}");
    assert!(message.contains("(http://127.0.0.1:9200/)"), "{message}");
}

/// A stand-in for OpenSearch's `_bulk`: answers each action with the status
/// `answer(request, id)` picks (`request` counts from 0) and records the ids
/// each request carried.
struct StubBulk {
    url: String,
    requests: Arc<Mutex<Vec<Vec<String>>>>,
    /// Every request's method and path (`POST /_bulk?refresh=true`), in order.
    lines: Arc<Mutex<Vec<String>>>,
}

/// How the stub answers a `_refresh`: its status, once the future resolves.
/// `refresh` counts the refresh requests from 0.
type RefreshAnswer =
    Arc<dyn Fn(usize) -> futures::future::BoxFuture<'static, u16> + Send + Sync + 'static>;

async fn stub_bulk(answer: impl Fn(usize, &str) -> u16 + Send + Sync + 'static) -> StubBulk {
    stub_bulk_refreshing(answer, Arc::new(|_| Box::pin(async { 200 }))).await
}

async fn stub_bulk_refreshing(
    answer: impl Fn(usize, &str) -> u16 + Send + Sync + 'static,
    refresh: RefreshAnswer,
) -> StubBulk {
    let refreshes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let answer = Arc::new(answer);
    let recorded = Arc::clone(&requests);
    let recorded_lines = Arc::clone(&lines);
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let answer = Arc::clone(&answer);
            let recorded = Arc::clone(&recorded);
            let recorded_lines = Arc::clone(&recorded_lines);
            let refresh = Arc::clone(&refresh);
            let refreshes = Arc::clone(&refreshes);
            tokio::spawn(async move {
                let mut socket = tokio::io::BufStream::new(socket);
                while let Some((line, body)) = read_request(&mut socket).await {
                    let is_refresh = line.contains("/_refresh");
                    recorded_lines.lock().unwrap().push(line);
                    if is_refresh {
                        let count = refreshes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        let status = refresh(count).await;
                        let body = "{}";
                        let response = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        socket.write_all(response.as_bytes()).await.unwrap();
                        socket.flush().await.unwrap();
                        continue;
                    }
                    let ids = bulk_ids(&body);
                    let request = {
                        let mut recorded = recorded.lock().unwrap();
                        recorded.push(ids.clone());
                        recorded.len() - 1
                    };
                    let items: Vec<serde_json::Value> = ids
                        .iter()
                        .map(|id| bulk_item(id, answer(request, id)))
                        .collect();
                    let errors = items.iter().any(|item| item["index"]["status"] != 201);
                    let body = serde_json::json!({ "took": 1, "errors": errors, "items": items })
                        .to_string();
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                    socket.flush().await.unwrap();
                }
            });
        }
    });
    StubBulk {
        url,
        requests,
        lines,
    }
}

/// The method and path, and the body, of the next request on `socket`, or
/// `None` once the client closed it.
async fn read_request(
    socket: &mut tokio::io::BufStream<tokio::net::TcpStream>,
) -> Option<(String, String)> {
    let mut length = 0usize;
    let mut request_line = String::new();
    if socket.read_line(&mut request_line).await.ok()? == 0 {
        return None;
    }
    let request_line = request_line
        .trim_end()
        .trim_end_matches(" HTTP/1.1")
        .to_owned();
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
    Some((request_line, String::from_utf8(body).unwrap()))
}

/// The `_id` of every action in an NDJSON bulk body, skipping source lines.
fn bulk_ids(body: &str) -> Vec<String> {
    let mut ids = Vec::new();
    let mut lines = body.lines();
    while let Some(line) = lines.next() {
        let action: serde_json::Value = serde_json::from_str(line).unwrap();
        if let Some(index) = action.get("index") {
            ids.push(index["_id"].as_str().unwrap().to_owned());
            lines.next();
        } else if let Some(delete) = action.get("delete") {
            ids.push(delete["_id"].as_str().unwrap().to_owned());
        }
    }
    ids
}

fn bulk_item(id: &str, status: u16) -> serde_json::Value {
    let error = match status {
        201 => {
            return serde_json::json!({ "index": { "_index": "users", "_id": id, "status": 201 } });
        }
        429 => (
            "rejected_execution_exception",
            "rejected execution of org.opensearch.action.support.replication.TransportWriteAction on QueueResizingOpenSearchThreadPoolExecutor[name = node/write, queue capacity = 10000]",
        ),
        503 => (
            "unavailable_shards_exception",
            "primary shard is not active",
        ),
        _ => ("mapper_parsing_exception", "failed to parse field [age]"),
    };
    serde_json::json!({ "index": {
        "_index": "users", "_id": id, "status": status,
        "error": { "type": error.0, "reason": error.1 },
    } })
}

fn sink(url: &str, max_retries: u32) -> OpensearchSink {
    sink_chunked(url, max_retries, 1000)
}

/// A sink whose bulk requests carry at most `batch_size` documents.
fn sink_chunked(url: &str, max_retries: u32, batch_size: u32) -> OpensearchSink {
    sink_capped(url, max_retries, batch_size, 10 * 1024 * 1024)
}

/// A sink whose bulk requests carry at most `batch_size` documents and
/// `max_bytes` bytes.
fn sink_capped(url: &str, max_retries: u32, batch_size: u32, max_bytes: u64) -> OpensearchSink {
    let config = OpensearchConfig {
        url: kernel::Secret::Value(url.to_owned()),
        username: None,
        password: None,
        tls_verify: true,
        ca_file: None,
        batch_size,
        max_bytes,
        timeout_secs: 5,
        max_retries,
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

fn upsert(id: &str) -> Envelope {
    let document = GenericValue::Map(BTreeMap::from([(
        "name".to_owned(),
        GenericValue::String("x".to_owned()),
    )]));
    Envelope::upsert(
        IndexName::try_new("users").unwrap(),
        id,
        document,
        Some(Position::new(0)),
        chrono::Utc::now(),
    )
}

fn upserts(ids: &[&str]) -> Vec<Envelope> {
    ids.iter().map(|id| upsert(id)).collect()
}

/// A full write queue refuses some items of a request; the write resends those
/// alone until they are written, and reports the one real rejection once.
#[tokio::test]
async fn items_refused_as_busy_are_resent_until_written() {
    let stub = stub_bulk(|request, id| match (request, id) {
        (_, "3") => 400,
        (0, "2") => 429,
        (0 | 1, "4") => 503,
        _ => 201,
    })
    .await;
    let sink = sink(&stub.url, 3);
    let report = sink
        .write(&upserts(&["1", "2", "3", "4"]), false)
        .await
        .unwrap();

    let rejected: Vec<(&str, &str)> = report
        .rejected
        .iter()
        .map(|doc| (doc.index.as_str(), doc.id.as_str()))
        .collect();
    assert_eq!(rejected, [("users", "3")], "{:?}", report.rejected);
    assert_eq!(
        *stub.requests.lock().unwrap(),
        [vec!["1", "2", "3", "4"], vec!["2", "4"], vec!["4"],],
        "each retry resends only what was refused as busy"
    );
}

/// Items still refused as busy once the retries are spent fail the write: the
/// batch stays unacknowledged and comes back, never handed to `on_error`.
#[tokio::test]
async fn items_still_busy_after_the_retries_fail_the_write() {
    let stub = stub_bulk(|_, id| if id == "2" { 429 } else { 201 }).await;
    let sink = sink(&stub.url, 1);

    let error = sink
        .write(&upserts(&["1", "2"]), false)
        .await
        .unwrap_err()
        .to_string();

    assert!(error.contains("1 document"), "{error}");
    assert!(error.contains("429"), "{error}");
    assert_eq!(*stub.requests.lock().unwrap(), [vec!["1", "2"], vec!["2"]],);
}

/// A stand-in `_bulk` that answers its first requests with `refusals`, one
/// status each, for the request as a whole, then accepts every item.
async fn stub_refusing(refusals: Vec<u16>) -> StubBulk {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests: Arc<Mutex<Vec<Vec<String>>>> = Arc::default();
    let lines: Arc<Mutex<Vec<String>>> = Arc::default();
    let recorded = Arc::clone(&requests);
    let recorded_lines = Arc::clone(&lines);
    tokio::spawn(async move {
        loop {
            let (socket, _) = listener.accept().await.unwrap();
            let recorded = Arc::clone(&recorded);
            let recorded_lines = Arc::clone(&recorded_lines);
            let refusals = refusals.clone();
            tokio::spawn(async move {
                let mut socket = tokio::io::BufStream::new(socket);
                while let Some((line, body)) = read_request(&mut socket).await {
                    recorded_lines.lock().unwrap().push(line);
                    let ids = bulk_ids(&body);
                    let request = {
                        let mut recorded = recorded.lock().unwrap();
                        recorded.push(ids.clone());
                        recorded.len() - 1
                    };
                    let (status, body) = match refusals.get(request) {
                        Some(status) => (*status, "the cluster refused the request".to_owned()),
                        None => {
                            let items: Vec<serde_json::Value> =
                                ids.iter().map(|id| bulk_item(id, 201)).collect();
                            let body =
                                serde_json::json!({ "took": 1, "errors": false, "items": items });
                            (200, body.to_string())
                        }
                    };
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
    StubBulk {
        url,
        requests,
        lines,
    }
}

/// Issue #665: a write says how often it sent documents again because
/// OpenSearch was busy, so the sink engine can run fewer backfill writes.
#[tokio::test]
async fn a_write_whose_items_were_resent_as_busy_reports_how_often() {
    let stub = stub_bulk(|request, id| match (request, id) {
        (0, "2") => 429,
        (0 | 1, "4") => 503,
        _ => 201,
    })
    .await;
    let report = sink(&stub.url, 3)
        .write(&upserts(&["1", "2", "3", "4"]), false)
        .await
        .unwrap();
    assert_eq!(report.busy, 2, "two answers held busy items");
    assert!(report.is_clean());

    let quiet = stub_bulk(|_, _| 201).await;
    let report = sink(&quiet.url, 3)
        .write(&upserts(&["1"]), false)
        .await
        .unwrap();
    assert_eq!(report.busy, 0);
}

/// A whole request refused with `429` or `503` is busy too, counted once per
/// refusal, over every request a write is split into.
#[tokio::test]
async fn a_request_refused_with_429_counts_as_busy() {
    let stub = stub_refusing(vec![429, 503]).await;
    let report = sink(&stub.url, 3)
        .write(&upserts(&["1", "2"]), false)
        .await
        .unwrap();
    assert_eq!(report.busy, 2);
    assert_eq!(stub.requests.lock().unwrap().len(), 3);

    let stub = stub_refusing(vec![429, 429]).await;
    let error = sink(&stub.url, 1)
        .write(&upserts(&["1"]), false)
        .await
        .unwrap_err();
    assert!(matches!(error, SinkError::Busy(_)), "{error:?}");
    assert!(error.to_string().starts_with("write failed: "), "{error}");
}

/// Busy items past the retries fail the write as busy, not as any failure:
/// what tells the sink engine to ease its backfill writes.
#[tokio::test]
async fn items_still_busy_after_the_retries_fail_the_write_as_busy() {
    let stub = stub_bulk(|_, id| if id == "2" { 429 } else { 201 }).await;
    let error = sink(&stub.url, 1)
        .write(&upserts(&["1", "2"]), false)
        .await
        .unwrap_err();
    assert!(matches!(error, SinkError::Busy(_)), "{error:?}");
    assert!(error.to_string().starts_with("write failed: "), "{error}");
}

/// A cluster nobody answers on is down, not busy.
#[tokio::test]
async fn a_transport_failure_is_not_busy() {
    let error = sink("http://127.0.0.1:9", 0)
        .write(&upserts(&["1"]), false)
        .await
        .unwrap_err();
    assert!(matches!(error, SinkError::Write(_)), "{error:?}");
}

/// Nor is a request the cluster refuses for what it holds, or a failure of
/// its own: the last failure decides, so a `500` after a `429` is no busy.
#[tokio::test]
async fn a_request_refused_with_400_is_not_busy() {
    for refusals in [vec![400], vec![500], vec![429, 500]] {
        let retries = u32::try_from(refusals.len()).unwrap() - 1;
        let stub = stub_refusing(refusals.clone()).await;
        let error = sink(&stub.url, retries)
            .write(&upserts(&["1"]), false)
            .await
            .unwrap_err();
        assert!(
            matches!(error, SinkError::Write(_)),
            "{refusals:?}: {error:?}"
        );
    }
    let stub = stub_refusing(vec![400]).await;
    let report = sink(&stub.url, 1)
        .write(&upserts(&["1"]), false)
        .await
        .unwrap();
    assert_eq!(report.busy, 0, "a 400 retried is no busy answer");
}

/// A merged backfill write is sized in built bytes, not wire bytes (issue
/// #665): one whose request would pass `max_bytes` goes out as several
/// requests, one after another, every document once and in order.
#[tokio::test]
async fn a_merged_write_past_max_bytes_is_split_into_requests() {
    let stub = stub_bulk(|_, _| 201).await;
    let ids: Vec<String> = (0..12).map(|id| id.to_string()).collect();
    let parts: Vec<Vec<Envelope>> = ids
        .chunks(4)
        .map(|part| part.iter().map(|id| upsert(id)).collect())
        .collect();
    let one = crate::bulk::bulk_action_fragment(&crate::bulk::BulkAction::Index {
        index: "users".to_owned(),
        id: "0".to_owned(),
        doc: r#"{"name":"x"}"#.to_owned(),
        require_alias: false,
    })
    .unwrap()
    .len();
    let sink = sink_capped(&stub.url, 0, 1000, 5 * one as u64 + 4);
    let slices: Vec<&[Envelope]> = parts.iter().map(Vec::as_slice).collect();

    let report = sink.write_parts(&slices, sink::CaughtUp::No).await.unwrap();

    assert!(report.is_clean());
    let requests = stub.requests.lock().unwrap().clone();
    assert!(
        requests.len() >= 3,
        "twelve documents, at most five a request: {requests:?}"
    );
    assert!(requests.iter().all(|request| request.len() <= 5));
    assert_eq!(requests.concat(), ids, "every document once, in order");
}

#[test]
fn a_document_written_twice_in_one_request_is_caught() {
    use crate::bulk::BulkAction;
    let index = |id: &str| BulkAction::Index {
        index: "users_1".to_owned(),
        id: id.to_owned(),
        doc: "{}".to_owned(),
        require_alias: false,
    };
    let delete = |index: &str, id: &str| BulkAction::Delete {
        index: index.to_owned(),
        id: id.to_owned(),
    };

    assert!(super::one_write_per_document(&[
        index("1"),
        index("2"),
        delete("orders_1", "1")
    ]));
    assert!(!super::one_write_per_document(&[
        index("1"),
        delete("users_1", "1")
    ]));
}

/// A write that fails before sending sends nothing, and keeps nothing: the
/// lane redelivers the batch whole to the restarted engine, which writes it
/// again on the same sink, so each document reaches OpenSearch once.
#[tokio::test]
async fn a_batch_written_again_after_a_failed_write_is_sent_once() {
    let stub = stub_bulk(|_, _| 201).await;
    let sink = sink(&stub.url, 0);
    let mut no_document = upsert("2");
    no_document.document = None;

    sink.write(&[upsert("1"), no_document], false)
        .await
        .unwrap_err();
    sink.write(&upserts(&["1", "2"]), false).await.unwrap();

    assert_eq!(*stub.requests.lock().unwrap(), [vec!["1", "2"]]);
}

/// Several writes at once each send their own documents, and only those:
/// the sink keeps nothing between calls.
#[tokio::test]
async fn concurrent_writes_each_send_their_own_documents() {
    let stub = stub_bulk(|_, _| 201).await;
    let sink = sink(&stub.url, 0);
    let batches: Vec<Vec<String>> = (0..8)
        .map(|write| (0..5).map(|doc| format!("{write}-{doc}")).collect())
        .collect();

    let writes = batches.iter().map(|ids| {
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        let envelopes = upserts(&ids);
        let sink = &sink;
        async move { sink.write(&envelopes, false).await.unwrap() }
    });
    futures::future::join_all(writes).await;

    let mut sent = stub.requests.lock().unwrap().clone();
    sent.sort();
    let mut expected = batches.clone();
    expected.sort();
    assert_eq!(
        sent, expected,
        "one request per write, holding its documents"
    );
}

/// A write that isn't caught up forces no refresh and leaves its index to
/// the next caught-up write, which refreshes it after its own bulk request:
/// everything written before it is searchable when it returns.
#[tokio::test]
async fn a_caught_up_write_refreshes_what_earlier_writes_left() {
    let stub = stub_bulk(|_, _| 201).await;
    let sink = sink(&stub.url, 0);

    let report = sink.write(&upserts(&["1"]), false).await.unwrap();
    assert_eq!(
        report.visibility,
        Visibility::Within(Duration::from_secs(1))
    );
    let report = sink.write(&upserts(&["2"]), true).await.unwrap();
    assert_eq!(report.visibility, Visibility::Immediate);
    let report = sink.write(&[], true).await.unwrap();
    assert_eq!(report.visibility, Visibility::Immediate);

    assert_eq!(
        *stub.lines.lock().unwrap(),
        [
            "POST /_bulk?filter_path=errors,took,items.*.status,items.*.error",
            "POST /_bulk?refresh=true&filter_path=errors,took,items.*.status,items.*.error",
            "POST /users/_refresh?ignore_unavailable=true"
        ],
        "the caught-up write refreshes what the first one left, once"
    );
}

/// A refresh the stub holds until `release`, answered with `status`, after
/// telling `arrived`. Later refreshes answer 200 at once.
fn held_first_refresh(
    arrived: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    status: u16,
) -> RefreshAnswer {
    Arc::new(move |count| {
        let arrived = Arc::clone(&arrived);
        let release = Arc::clone(&release);
        Box::pin(async move {
            if count > 0 {
                return 200;
            }
            arrived.notify_one();
            release.notified().await;
            status
        })
    })
}

/// Two caught-up writes overlap. The second must not answer `Immediate` while
/// the first one's refresh of what earlier writes left is still running: its
/// answer would let those positions go searchable before any refresh did.
#[tokio::test]
async fn a_caught_up_write_waits_for_an_earlier_refresh_still_running() {
    let arrived = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let stub = stub_bulk_refreshing(
        |_, _| 201,
        held_first_refresh(Arc::clone(&arrived), Arc::clone(&release), 200),
    )
    .await;
    let sink = Arc::new(sink(&stub.url, 0));

    sink.write(&upserts(&["1"]), false).await.unwrap();
    let first = tokio::spawn({
        let sink = Arc::clone(&sink);
        async move { sink.write(&upserts(&["2"]), true).await.unwrap() }
    });
    arrived.notified().await;
    let second = tokio::spawn({
        let sink = Arc::clone(&sink);
        async move { sink.write(&[], true).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        !second.is_finished(),
        "the second caught-up write answered while the refresh covering earlier writes was still running"
    );

    release.notify_one();
    assert_eq!(first.await.unwrap().visibility, Visibility::Immediate);
    assert_eq!(second.await.unwrap().visibility, Visibility::Immediate);
}

/// The first caught-up write's refresh fails: the second must refresh what
/// it put back before it answers `Immediate`.
#[tokio::test]
async fn a_caught_up_write_refreshes_what_a_failed_refresh_put_back() {
    let arrived = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let stub = stub_bulk_refreshing(
        |_, _| 201,
        held_first_refresh(Arc::clone(&arrived), Arc::clone(&release), 500),
    )
    .await;
    let sink = Arc::new(sink(&stub.url, 0));

    sink.write(&upserts(&["1"]), false).await.unwrap();
    let first = tokio::spawn({
        let sink = Arc::clone(&sink);
        async move { sink.write(&upserts(&["2"]), true).await.unwrap() }
    });
    arrived.notified().await;
    let second = tokio::spawn({
        let sink = Arc::clone(&sink);
        async move { sink.write(&[], true).await.unwrap() }
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    release.notify_one();

    assert_eq!(
        first.await.unwrap().visibility,
        Visibility::Within(Duration::from_secs(1)),
        "a failed refresh leaves what earlier writes wrote to the refresh interval"
    );
    assert_eq!(second.await.unwrap().visibility, Visibility::Immediate);
    let refreshes = stub
        .lines
        .lock()
        .unwrap()
        .iter()
        .filter(|line| line.contains("/_refresh"))
        .count();
    assert_eq!(
        refreshes, 2,
        "the second caught-up write refreshed what the failed refresh put back"
    );
}

/// The sink knows `users` writes to one single-shard generation: a caught-up
/// write's own `?refresh=true` bulk already refreshes the whole index, so
/// the earlier unforced write to it costs no extra `_refresh`.
#[tokio::test]
async fn a_caught_up_write_over_the_one_index_left_unrefreshed_sends_no_extra_refresh() {
    let stub = stub_bulk(|_, _| 201).await;
    let sink = sink(&stub.url, 0);
    sink.set_target(
        "users",
        crate::IndexTarget {
            generation: "users_1".to_owned(),
            hash_alias: "users".to_owned(),
            seeded: false,
            single_shard: true,
            uuid: None,
            loading: None,
        },
    );

    sink.write(&upserts(&["1"]), false).await.unwrap();
    let report = sink.write(&upserts(&["2"]), true).await.unwrap();
    assert_eq!(report.visibility, Visibility::Immediate);
    assert_eq!(
        *stub.lines.lock().unwrap(),
        [
            "POST /_bulk?filter_path=errors,took,items.*.status,items.*.error",
            "POST /_bulk?refresh=true&filter_path=errors,took,items.*.status,items.*.error"
        ],
        "the caught-up bulk's own refresh covers the single-shard index"
    );
}

/// A caught-up write split into chunks over two single-shard indexes: each
/// chunk carries `?refresh=true`, which is what lets the write skip a
/// separate `_refresh` of both. If only the last chunk refreshed, the first
/// index would be taken as covered without a refresh.
#[tokio::test]
async fn every_chunk_of_a_caught_up_write_refreshes_what_it_wrote() {
    let stub = stub_bulk(|_, _| 201).await;
    let sink = sink_chunked(&stub.url, 0, 1);
    for logical in ["users", "orders"] {
        sink.set_target(
            logical,
            crate::IndexTarget {
                generation: format!("{logical}_1"),
                hash_alias: logical.to_owned(),
                seeded: false,
                single_shard: true,
                uuid: None,
                loading: None,
            },
        );
    }
    let in_index = |index: &str, id: &str| {
        Envelope::upsert(
            IndexName::try_new(index).unwrap(),
            id,
            GenericValue::Map(BTreeMap::new()),
            Some(Position::new(0)),
            chrono::Utc::now(),
        )
    };

    sink.write(&[in_index("users", "1"), in_index("orders", "1")], false)
        .await
        .unwrap();
    let report = sink
        .write(&[in_index("users", "2"), in_index("orders", "2")], true)
        .await
        .unwrap();
    assert_eq!(report.visibility, Visibility::Immediate);
    assert_eq!(
        *stub.lines.lock().unwrap(),
        [
            "POST /_bulk?filter_path=errors,took,items.*.status,items.*.error",
            "POST /_bulk?filter_path=errors,took,items.*.status,items.*.error",
            "POST /_bulk?refresh=true&filter_path=errors,took,items.*.status,items.*.error",
            "POST /_bulk?refresh=true&filter_path=errors,took,items.*.status,items.*.error",
        ],
        "both chunks of the caught-up write refreshed what they wrote, so no _refresh follows"
    );
}

/// An index of several primary shards (or an unknown count) is refreshed
/// separately: the caught-up bulk refreshed only the shards it touched.
#[tokio::test]
async fn a_caught_up_write_over_a_multi_shard_index_still_refreshes_it() {
    let stub = stub_bulk(|_, _| 201).await;
    let sink = sink(&stub.url, 0);
    sink.set_target(
        "users",
        crate::IndexTarget {
            generation: "users_1".to_owned(),
            hash_alias: "users".to_owned(),
            seeded: false,
            single_shard: false,
            uuid: None,
            loading: None,
        },
    );

    sink.write(&upserts(&["1"]), false).await.unwrap();
    let report = sink.write(&upserts(&["2"]), true).await.unwrap();
    assert_eq!(report.visibility, Visibility::Immediate);
    assert_eq!(
        *stub.lines.lock().unwrap(),
        [
            "POST /_bulk?filter_path=errors,took,items.*.status,items.*.error",
            "POST /_bulk?refresh=true&filter_path=errors,took,items.*.status,items.*.error",
            "POST /users_1/_refresh?ignore_unavailable=true",
        ],
    );
}
