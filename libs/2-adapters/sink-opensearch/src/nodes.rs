//! How many backfill writes at once suit the cluster: twice the processors
//! of its smallest data node.
//!
//! A backfill against a 4-processor node ran fastest at 8 concurrent bulks
//! and no faster at 16 (issue #654), so the sink suggests two a processor.
//! Every bulk may land on one node (an index with one primary shard), so
//! with several data nodes the smallest one decides. The sink engine holds
//! the suggestion within its own bounds; here it is only read.
//!
//! One request, [`NODES`]: `allocated_processors` of every data node, which
//! needs `cluster:monitor/nodes/info`. A cluster that refuses it, fails,
//! takes longer than [`NODES_WITHIN`] or names no data node gives no
//! suggestion; it never fails a staging, and holds one up by that bound at
//! most.

use std::num::NonZeroUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;

use crate::OpensearchSink;
use crate::loading::Unanswered;

/// The request: each data node's `os.allocated_processors`, nothing else.
pub(crate) const NODES: &str = "_nodes/data:true/os?filter_path=nodes.*.os.allocated_processors";

/// Backfill writes suggested per processor of the smallest data node.
const WRITES_PER_PROCESSOR: NonZeroUsize = NonZeroUsize::MIN.saturating_add(1);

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

/// The backfill writes suggested for a smallest data node of `processors`.
pub(crate) fn suggested(processors: NonZeroUsize) -> NonZeroUsize {
    processors.saturating_mul(WRITES_PER_PROCESSOR)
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
    /// The processors of the cluster's smallest data node; `None` when no
    /// data node names any. Bounded by [`NODES_WITHIN`], or by the client's
    /// own timeout when that is shorter.
    async fn data_node_processors(&self) -> Result<Option<NonZeroUsize>, Unread> {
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
        Ok(least_processors(&answer))
    }

    /// Twice the processors of the smallest data node, or `None` with the
    /// reason logged. A cluster that refuses the request is a `warn` once
    /// per process and a `debug` after it: a `401` or `403` names the
    /// permission, another `4xx` says the cluster doesn't answer the request.
    /// A read that failed, timed out or named no data node is a `debug`,
    /// since the next staging reads again.
    pub(crate) async fn suggested_backfill_writes(&self) -> Option<NonZeroUsize> {
        let refused = match self.data_node_processors().await {
            Ok(Some(processors)) => {
                let writes = suggested(processors);
                tracing::debug!(%processors, %writes, "the cluster's smallest data node suggests its backfill writes");
                return Some(writes);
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
         writes for it: {why}. The read needs cluster:monitor/nodes/info: grant it, or set \
         [concurrency] backfill_writes"
    )
}

/// The one warning for a cluster that doesn't answer the nodes request.
fn unsupported_warning(status: reqwest::StatusCode, why: &str) -> String {
    format!(
        "the cluster does not answer the nodes request (HTTP {}), so this sink suggests no \
         backfill writes for it: {why}. To run more backfill writes than `writes`, set \
         [concurrency] backfill_writes",
        status.as_u16()
    )
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU16, Ordering};

    use serde_json::json;
    use sink::Sink;

    use super::{least_processors, suggested};
    use crate::detachment::tests::Stub;

    const REQUEST: &str = "GET /_nodes/data:true/os?filter_path=nodes.*.os.allocated_processors";

    fn node(processors: u64) -> serde_json::Value {
        json!({ "os": { "allocated_processors": processors } })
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

    /// One request, for the data nodes' processors alone; twice the smallest
    /// node's is the suggestion.
    #[tokio::test]
    async fn the_sink_asks_the_data_nodes_processors_in_one_request() {
        let stub = Stub::start(|_, _| {
            (
                200,
                json!({ "nodes": { "a": node(4), "b": node(6) } }).to_string(),
            )
        })
        .await;
        assert_eq!(stub.sink().backfill_writes().await, writes(8));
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
            assert_eq!(sink.backfill_writes().await, None, "HTTP {status}: {body}");
            assert_eq!(sink.backfill_writes().await, None, "asked again");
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
            assert_eq!(sink.backfill_writes().await, None);
            assert!(!warned(), "HTTP {unanswered} is no refusal");
        }
        status.store(403, Ordering::SeqCst);
        assert_eq!(sink.backfill_writes().await, None);
        assert!(warned(), "the refusal is the one warned about");
    }

    /// Only a `401` or `403` is told to grant the permission: a service that
    /// doesn't expose its nodes (`404`, `400`, `405`) is told the cluster
    /// doesn't answer the request, with the status.
    #[test]
    fn the_warning_names_the_permission_only_for_a_role_that_may_not() {
        let forbidden = super::forbidden_warning("HTTP 403 Forbidden: no permissions");
        assert!(forbidden.contains("cluster:monitor/nodes/info: grant it"));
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
        assert_eq!(sink.backfill_writes().await, None);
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
        assert_eq!(sink.backfill_writes().await, None);
        assert_eq!(asked.elapsed(), super::NODES_WITHIN);
        silent.abort();
    }

    /// A cluster nobody listens on gives no suggestion either.
    #[tokio::test]
    async fn a_cluster_that_is_down_gives_no_suggestion() {
        let sink = Stub::sink_at("http://127.0.0.1:9");
        assert_eq!(sink.backfill_writes().await, None);
    }
}
