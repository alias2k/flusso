//! What the cluster takes while a backfill is written: how many writes at
//! once, and how many bytes of documents in them together.
//!
//! **Writes**: twice the processors of the smallest data node. Against
//! one write per processor, a backfill ran 7% faster on a 4-processor node and
//! 2% faster on an 8-processor one (issue #665). **Bytes in flight**: a fortieth of the smallest data
//! node's heap. OpenSearch refuses indexing once the bytes of the requests it
//! is working on pass a tenth of a node's heap (`indexing_pressure.memory.limit`,
//! its default); the sink suggests a quarter of that, a judgement that leaves
//! room for replicas, live writes and the request's own copies. Every bulk
//! may land on one node (an index with one primary shard), so with several
//! data nodes the smallest one decides both. The sink engine holds the
//! suggestion within its own bounds; here it is only read.
//!
//! One request, [`NODES`]: `allocated_processors` and `heap_max_in_bytes` of
//! every data node, which needs `cluster:monitor/nodes/info`. A cluster that
//! refuses it, fails, takes longer than [`NODES_WITHIN`] or names no data
//! node gives no suggestion; it never fails a staging, and holds one up by
//! that bound at most. Bytes are suggested only when every data node of the
//! answer names its heap: a node that doesn't may be the smallest.

use std::num::{NonZeroU64, NonZeroUsize};
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;
use sink::BackfillCapacity;

use crate::OpensearchSink;
use crate::loading::Unanswered;

/// The request: each data node's `os.allocated_processors` and
/// `jvm.mem.heap_max_in_bytes`, nothing else.
pub(crate) const NODES: &str = "_nodes/data:true/os,jvm?filter_path=nodes.*.os.allocated_processors,nodes.*.jvm.mem.heap_max_in_bytes";

/// Backfill writes suggested per processor of the smallest data node.
const WRITES_PER_PROCESSOR: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

/// The share of the smallest data node's heap suggested for the documents of
/// the backfill writes out at once: a quarter of the tenth OpenSearch lets
/// indexing requests hold by default.
const HEAP_PER_BYTE_IN_FLIGHT: u64 = 40;

/// The least `allocated_processors` over the nodes of a nodes-info answer;
/// `None` when it names no node with one.
pub(crate) fn least_processors(answer: &Value) -> Option<NonZeroUsize> {
    answer
        .get("nodes")?
        .as_object()?
        .values()
        .filter_map(|node| node.pointer("/os/allocated_processors")?.as_u64())
        .filter_map(|processors| NonZeroUsize::new(usize::try_from(processors).ok()?))
        .min()
}

/// The least `heap_max_in_bytes` over the nodes of a nodes-info answer;
/// `None` unless every node names one above zero.
pub(crate) fn least_heap(answer: &Value) -> Option<NonZeroU64> {
    answer
        .get("nodes")?
        .as_object()?
        .values()
        .map(|node| NonZeroU64::new(node.pointer("/jvm/mem/heap_max_in_bytes")?.as_u64()?))
        .collect::<Option<Vec<NonZeroU64>>>()?
        .into_iter()
        .min()
}

/// The backfill writes suggested for a smallest data node of `processors`.
pub(crate) fn suggested(processors: NonZeroUsize) -> NonZeroUsize {
    processors.saturating_mul(WRITES_PER_PROCESSOR)
}

/// The bytes of documents suggested for the backfill writes out at once,
/// for a smallest data node with a heap of `heap` bytes.
pub(crate) fn bytes_in_flight(heap: NonZeroU64) -> Option<NonZeroU64> {
    NonZeroU64::new(heap.get() / HEAP_PER_BYTE_IN_FLIGHT)
}

/// The longest the nodes read may take. Its answer is advice and a staging
/// waits for it, so it gets far less than a write's timeout.
const NODES_WITHIN: Duration = Duration::from_secs(2);

/// Why the nodes read gave no processors.
enum Unread {
    /// The role may not read the nodes (`401`, `403`).
    Forbidden(String),
    /// The cluster answers the request with another `4xx`, as a service
    /// that doesn't expose its nodes does, and will again.
    Unsupported(reqwest::StatusCode, String),
    /// No answer in time, a `5xx`, an answer that can't be read: read again
    /// at the next staging.
    Failed(String),
}

impl OpensearchSink {
    /// What the cluster's smallest data node suggests; `None` when no data
    /// node names its processors. Bounded by [`NODES_WITHIN`], or by the
    /// client's own timeout when that is shorter.
    async fn data_nodes_capacity(&self) -> Result<Option<BackfillCapacity>, Unread> {
        let url = format!("{}/{NODES}", self.base_url);
        let request = self
            .client
            .get(&url)
            .timeout(NODES_WITHIN.min(self.timeout));
        let text = self
            .ask_with_status(request, "reading the cluster's nodes failed")
            .await
            .map_err(|(status, unanswered)| match (status, unanswered) {
                (
                    Some(reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN),
                    Unanswered::Refused(why),
                ) => Unread::Forbidden(why),
                (Some(status), Unanswered::Refused(why)) => Unread::Unsupported(status, why),
                (_, Unanswered::Refused(why) | Unanswered::Failed(why)) => Unread::Failed(why),
            })?;
        let answer: Value = serde_json::from_str(&text).map_err(|error| {
            Unread::Failed(format!(
                "the cluster's nodes can't be read: {error}: {text}"
            ))
        })?;
        Ok(least_processors(&answer).map(|processors| {
            BackfillCapacity::of(suggested(processors))
                .with_bytes_in_flight(least_heap(&answer).and_then(bytes_in_flight))
        }))
    }

    /// Twice the processors of the smallest data node and a fortieth of its
    /// heap, or `None` with the reason logged. A cluster that refuses the
    /// request is a `warn` once per process and a `debug` after it: a `401`
    /// or `403` names the permission, another `4xx` says the cluster doesn't
    /// answer the request. A read that failed, timed out or named no data
    /// node is a `debug`, since the next staging reads again.
    pub(crate) async fn suggested_backfill_capacity(&self) -> Option<BackfillCapacity> {
        let refused = match self.data_nodes_capacity().await {
            Ok(Some(capacity)) => {
                tracing::debug!(
                    writes = %capacity.writes,
                    bytes_in_flight = capacity.bytes_in_flight.map(NonZeroU64::get),
                    "the cluster's smallest data node suggests its backfill writes"
                );
                return Some(capacity);
            }
            Ok(None) => {
                tracing::debug!(
                    "the cluster names no data node with its processors: no backfill writes are \
                     suggested at this staging"
                );
                return None;
            }
            Err(Unread::Failed(why)) => {
                tracing::debug!(
                    "the cluster's processors could not be read, so no backfill writes are \
                     suggested at this staging: {why}"
                );
                return None;
            }
            Err(Unread::Forbidden(why)) => forbidden_warning(&why),
            Err(Unread::Unsupported(status, why)) => unsupported_warning(status, &why),
        };
        if self.nodes_refused.swap(true, Ordering::Relaxed) {
            tracing::debug!("the cluster refused the read of its processors again");
        } else {
            tracing::warn!("{refused}");
        }
        None
    }
}

/// The one warning for a role that may not read the nodes.
fn forbidden_warning(why: &str) -> String {
    format!(
        "the cluster refused the read of its processors, so this sink suggests no backfill \
         writes and no size for them: {why}. The read needs cluster:monitor/nodes/info: grant \
         it, or set [concurrency] backfill_writes and [concurrency] backfill_write_mib"
    )
}

/// The one warning for a cluster that doesn't answer the nodes request.
fn unsupported_warning(status: reqwest::StatusCode, why: &str) -> String {
    format!(
        "the cluster does not answer the nodes request (HTTP {}), so this sink suggests no \
         backfill writes and no size for them: {why}. To run more backfill writes than \
         `writes`, set [concurrency] backfill_writes; to write larger ones, [concurrency] \
         backfill_write_mib",
        status.as_u16()
    )
}

#[cfg(test)]
mod tests {
    use std::num::{NonZeroU64, NonZeroUsize};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};

    use serde_json::json;
    use sink::Sink;

    use super::{bytes_in_flight, least_heap, least_processors, suggested};
    use crate::detachment::tests::Stub;

    const REQUEST: &str = "GET /_nodes/data:true/os,jvm?filter_path=nodes.*.os.allocated_processors,nodes.*.jvm.mem.heap_max_in_bytes";

    const GIB: u64 = 1 << 30;

    fn node(processors: u64) -> serde_json::Value {
        json!({ "os": { "allocated_processors": processors } })
    }

    fn node_with_heap(processors: u64, heap: u64) -> serde_json::Value {
        json!({
            "os": { "allocated_processors": processors },
            "jvm": { "mem": { "heap_max_in_bytes": heap } },
        })
    }

    #[test]
    fn the_smallest_heap_gives_the_bytes_in_flight() {
        let answer = json!({ "nodes": {
            "a": node_with_heap(8, 8 * GIB),
            "b": node_with_heap(16, 2 * GIB),
            "c": node_with_heap(4, 4 * GIB),
        } });
        assert_eq!(least_heap(&answer), NonZeroU64::new(2 * GIB));
        assert_eq!(
            least_heap(&answer).and_then(bytes_in_flight),
            NonZeroU64::new(2 * GIB / 40),
            "a quarter of the tenth of the heap indexing requests may hold"
        );
        assert_eq!(
            bytes_in_flight(NonZeroU64::new(39).unwrap()),
            None,
            "a heap too small to name a byte suggests none"
        );
    }

    /// A node that names no heap may be the smallest: no size is suggested
    /// then, and the writes still are.
    #[tokio::test]
    async fn a_node_without_a_heap_figure_suggests_writes_only() {
        for nodes in [
            json!({ "a": node_with_heap(4, 4 * GIB), "b": node(6) }),
            json!({ "a": node_with_heap(4, 0), "b": node_with_heap(6, GIB) }),
            json!({ "a": node(4) }),
        ] {
            let answer = json!({ "nodes": nodes });
            assert_eq!(least_heap(&answer), None, "{answer}");
            let body = answer.to_string();
            let stub = Stub::start(move |_, _| (200, body.clone())).await;
            let capacity = stub.sink().backfill_capacity().await.unwrap();
            assert_eq!(Some(capacity.writes), writes(8));
            assert_eq!(capacity.bytes_in_flight, None);
        }
    }

    fn writes(n: usize) -> Option<NonZeroUsize> {
        NonZeroUsize::new(n)
    }

    #[test]
    fn the_smallest_data_node_decides() {
        let answer = json!({ "nodes": { "a": node(8), "b": node(4), "c": node(16) } });
        assert_eq!(least_processors(&answer), writes(4));
        assert_eq!(
            least_processors(&json!({ "nodes": { "a": node(2) } })),
            writes(2)
        );
    }

    #[test]
    fn an_answer_naming_no_processors_gives_none() {
        for answer in [
            json!({}),
            json!({ "nodes": {} }),
            json!({ "nodes": { "a": { "os": {} } } }),
            json!({ "nodes": { "a": node(0) } }),
            json!({ "nodes": { "a": { "os": { "allocated_processors": "four" } } } }),
        ] {
            assert_eq!(least_processors(&answer), None, "{answer}");
        }
    }

    #[test]
    fn two_writes_a_processor_are_suggested() {
        assert_eq!(Some(suggested(NonZeroUsize::MIN)), writes(2));
        assert_eq!(writes(4).map(suggested), writes(8));
        assert_eq!(
            suggested(NonZeroUsize::MAX),
            NonZeroUsize::MAX,
            "never overflows"
        );
    }

    /// One request, for the data nodes' processors and heaps alone; twice
    /// the smallest node's processors and a fortieth of the smallest heap are
    /// the suggestion.
    #[tokio::test]
    async fn the_sink_asks_the_data_nodes_processors_and_heaps_in_one_request() {
        let stub = Stub::start(|_, _| {
            (
                200,
                json!({ "nodes": {
                    "a": node_with_heap(4, 8 * GIB),
                    "b": node_with_heap(6, 4 * GIB),
                } })
                .to_string(),
            )
        })
        .await;
        let capacity = stub.sink().backfill_capacity().await.unwrap();
        assert_eq!(Some(capacity.writes), writes(8));
        assert_eq!(capacity.bytes_in_flight, NonZeroU64::new(4 * GIB / 40));
        assert_eq!(stub.lines(), [REQUEST]);
    }

    /// A cluster that refuses the read, fails, answers nothing readable or
    /// names no data node gives no suggestion, and no error.
    #[tokio::test]
    async fn a_cluster_that_cannot_be_asked_gives_no_suggestion() {
        for (status, body) in [
            (
                403,
                json!({ "error": "no permissions for [cluster:monitor/nodes/info]" }).to_string(),
            ),
            (401, "Unauthorized".to_owned()),
            (503, "unavailable".to_owned()),
            (200, "not json".to_owned()),
            (200, "{}".to_owned()),
        ] {
            let answer = body.clone();
            let stub = Stub::start(move |_, _| (status, answer.clone())).await;
            let sink = stub.sink();
            assert_eq!(
                sink.backfill_capacity().await,
                None,
                "HTTP {status}: {body}"
            );
            assert_eq!(sink.backfill_capacity().await, None, "asked again");
            assert_eq!(stub.lines(), [REQUEST, REQUEST]);
        }
    }

    /// Only a refusal spends the one warning: a failed read before it, or a
    /// cluster naming no data node, leaves it for the refusal that names the
    /// permission.
    #[tokio::test]
    async fn only_a_refusal_spends_the_one_warning() {
        let status = Arc::new(AtomicU16::new(503));
        let answers = Arc::clone(&status);
        let stub = Stub::start(move |_, _| (answers.load(Ordering::SeqCst), "{}".to_owned())).await;
        let sink = stub.sink();
        let warned = || sink.nodes_refused.load(Ordering::SeqCst);
        for unanswered in [503, 200] {
            status.store(unanswered, Ordering::SeqCst);
            assert_eq!(sink.backfill_capacity().await, None);
            assert!(!warned(), "HTTP {unanswered} is no refusal");
        }
        status.store(403, Ordering::SeqCst);
        assert_eq!(sink.backfill_capacity().await, None);
        assert!(warned(), "the refusal is the one warned about");
    }

    /// Only a `401` or `403` is told to grant the permission: a service that
    /// doesn't expose its nodes (`404`, `400`, `405`) is told the cluster
    /// doesn't answer the request, with the status.
    #[test]
    fn the_warning_names_the_permission_only_for_a_role_that_may_not() {
        let forbidden = super::forbidden_warning("HTTP 403 Forbidden: no permissions");
        assert!(forbidden.contains("cluster:monitor/nodes/info: grant it"));
        assert!(forbidden.contains("[concurrency] backfill_writes"));
        assert!(forbidden.contains("[concurrency] backfill_write_mib"));
        for code in [400_u16, 404, 405] {
            let status = reqwest::StatusCode::from_u16(code).unwrap();
            let warning = super::unsupported_warning(status, "no handler found");
            assert!(
                warning.contains(&format!("does not answer the nodes request (HTTP {code})")),
                "{warning}"
            );
            assert!(!warning.contains("grant"), "{warning}");
            assert!(!warning.contains("cluster:monitor"), "{warning}");
        }
    }

    /// Every refusal spends the one warning, whatever its status.
    #[tokio::test]
    async fn a_cluster_without_the_nodes_request_spends_the_one_warning_too() {
        let stub = Stub::start(|_, _| (404, "no handler found".to_owned())).await;
        let sink = stub.sink();
        assert_eq!(sink.backfill_capacity().await, None);
        assert!(sink.nodes_refused.load(Ordering::SeqCst));
    }

    /// A cluster that accepts the request and never answers gives no
    /// suggestion within two seconds, well inside the client's own timeout
    /// (five here), so a staging is held up by no more.
    #[tokio::test(start_paused = true)]
    async fn a_cluster_that_never_answers_gives_no_suggestion_within_its_own_bound() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let silent = tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                held.push(listener.accept().await.unwrap());
            }
        });
        let sink = Stub::sink_at(&url);
        let asked = tokio::time::Instant::now();
        assert_eq!(sink.backfill_capacity().await, None);
        assert_eq!(asked.elapsed(), super::NODES_WITHIN);
        silent.abort();
    }

    /// A cluster nobody listens on gives no suggestion either.
    #[tokio::test]
    async fn a_cluster_that_is_down_gives_no_suggestion() {
        let sink = Stub::sink_at("http://127.0.0.1:9");
        assert_eq!(sink.backfill_capacity().await, None);
    }
}
