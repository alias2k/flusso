//! Reading what the sink keeps about detaching an index (ADR 0012 stage 10,
//! slice 1): staging's first request for an index, before anything else
//! touches it.
//!
//! Three documents of the meta index are read in one `_mget`: the seed
//! marker (`{hash_alias}`), the detach record (`detach:{hash_alias}`) and the
//! stuck clock (`stuck:{hash_alias}`). Nothing here writes a record; a later
//! slice does. Two rules carry the weight:
//!
//! - **Only "nothing kept" reads as empty**: the meta index missing (a `404`
//!   or a per-document `index_not_found_exception`) or a document not found.
//!   Any other answer is an error, so a timed-out or refused read never
//!   passes for "no record" and the staging step is retried.
//! - **A marker a detach left half moved is put back.** A detach moves the
//!   seed marker to a new generation (keeping where it came from in
//!   `detaching_from`), then writes its record. A marker carrying
//!   `detaching_from` with no record beside it means the detach died between
//!   the two: the marker is put back on the generation it came from, as it
//!   was, gaps included, conditionally on the marker read, so a write
//!   meanwhile wins. A
//!   `detaching_from` this version can't read is reported and put back
//!   nowhere: the index is staged as before, never failed for it (O24).
//! - **Every document answers for the id asked**, found or not found; an
//!   entry that says neither, or names another id, is an error.
//! - **Who wrote each document is returned, never judged.** A record or a
//!   marker carries the [`Stamp`] of its last write (`stamp`),
//!   which is read back as is; deciding on it is the engine's. A record
//!   forgotten is a tombstone (`state: "forgotten"`, with its stamp): read
//!   as no record, its stamp and version kept.
//!
//! ```text
//! POST {meta}/_mget  {"ids": [alias, "detach:" + alias, "stuck:" + alias]}
//!   marker has detaching_from, no record  →  PUT {meta}/_doc/{alias}?if_seq_no=…
//! ```

use std::collections::VecDeque;

use futures::future::{BoxFuture, FutureExt};
use futures::stream::{BoxStream, FuturesUnordered, StreamExt};
use kernel::IndexMapping;
use serde_json::{Value, json};
use sink::{DetachRecord, Detachment, MarkerAt, Result, SinkError, Stamp, StuckClock};

use crate::OpensearchSink;
use crate::generations::{as_read, meta_primary_wait, parse_generation};
use crate::transport::request_error;

/// One document of the `_mget`, when found.
struct Found {
    source: Value,
    seq_no: Option<u64>,
    primary_term: Option<u64>,
}

/// How many indexes' records one `_mget` asks for: three small documents
/// each, so a request of 100 is 300 documents, a body of a few KiB and an
/// answer of some tens of KiB, and a sink with hundreds of indexes reads
/// them in a few requests, one after another, never one per index.
const RECORDS_PER_MGET: usize = 100;

/// What one index's documents in a batched `_mget` came back as.
enum Batched {
    Kept(Box<Kept>),
    /// A document said the meta index's shard is not ready.
    NotReady(SinkError),
    /// A document was refused otherwise.
    Failed(SinkError),
}

/// Why a batched `_mget` failed as a whole.
enum Refused {
    /// The destination answered and refused it, or answered with something
    /// other than its documents: one index's documents can cause that (a
    /// proxy, a closed or unready shard), so each index is read alone.
    Answered(String),
    /// No answer (the connection failed, the request timed out), or the
    /// destination refused the sink itself (its login or its permissions):
    /// no index would read alone either, so every index still to read fails
    /// at once.
    Sink(String),
}

/// A [`OpensearchSink::read_detachments`] under way.
struct Reading<'s> {
    mappings: Vec<IndexMapping>,
    aliases: Vec<String>,
    stamp: Stamp,
    /// Indexes whose documents are still to read, by position.
    pending: Vec<usize>,
    /// Answers decided, to hand out.
    ready: VecDeque<(usize, Result<Detachment>)>,
    /// Documents read, still to decide from.
    to_decide: VecDeque<(usize, Kept)>,
    /// Indexes to read on their own: their request was refused whole.
    to_read_alone: VecDeque<usize>,
    /// Decisions and reads alone under way, at most
    /// [`sink::READS_AT_ONCE`].
    working: FuturesUnordered<BoxFuture<'s, (usize, Result<Detachment>)>>,
    /// While indexes wait for the meta index's shard: until when, the next
    /// pause, and what refused them last.
    not_ready: Option<(tokio::time::Instant, std::time::Duration, String)>,
}

impl<'s> Reading<'s> {
    /// The next index decided, or `None` once every one is.
    async fn next(&mut self, sink: &'s OpensearchSink) -> Option<(usize, Result<Detachment>)> {
        loop {
            if let Some(answer) = self.ready.pop_front() {
                return Some(answer);
            }
            while self.working.len() < sink::READS_AT_ONCE {
                if let Some((at, kept)) = self.to_decide.pop_front() {
                    let alias = self.aliases.get(at).cloned().unwrap_or_default();
                    let stamp = self.stamp.clone();
                    self.working.push(
                        async move { (at, sink.decide_detachment(&alias, kept, &stamp).await) }
                            .boxed(),
                    );
                } else if let Some(at) = self.to_read_alone.pop_front() {
                    let Some(mapping) = self.mappings.get(at).cloned() else {
                        continue;
                    };
                    let stamp = self.stamp.clone();
                    self.working.push(
                        async move { (at, sink.read_detachment(&mapping, &stamp).await) }.boxed(),
                    );
                } else {
                    break;
                }
            }
            if let Some(answer) = self.working.next().await {
                return Some(answer);
            }
            if self.pending.is_empty() {
                return None;
            }
            if let Some((deadline, pause, refused)) = self.not_ready.as_mut() {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                let ready = if left.is_zero() {
                    Ok(false)
                } else {
                    sink.wait_for_meta_primary(left).await
                };
                match ready {
                    Ok(true) => {
                        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                        tokio::time::sleep((*pause).min(left)).await;
                        *pause = (*pause * 2).min(std::time::Duration::from_secs(1));
                    }
                    Ok(false) => {
                        let bound = meta_primary_wait(sink.timeout);
                        let why = format!(
                            "the meta index's primary shard ({} shard 0) was not ready within {}s: {refused}",
                            sink.meta_index(),
                            bound.as_secs_f64()
                        );
                        for at in std::mem::take(&mut self.pending) {
                            self.ready
                                .push_back((at, Err(SinkError::Read(why.clone()))));
                        }
                        continue;
                    }
                    Err(failed) => {
                        let why = failed.to_string();
                        for at in std::mem::take(&mut self.pending) {
                            self.ready
                                .push_back((at, Err(SinkError::Read(why.clone()))));
                        }
                        continue;
                    }
                }
            }
            let pending = std::mem::take(&mut self.pending);
            let aliases: Vec<&str> = pending
                .iter()
                .filter_map(|at| self.aliases.get(*at).map(String::as_str))
                .collect();
            let answers = sink.read_kept_batch(&aliases).await;
            for (at, answer) in pending.into_iter().zip(answers) {
                match answer {
                    Ok(Batched::Kept(kept)) => self.to_decide.push_back((at, *kept)),
                    Ok(Batched::NotReady(refused)) => {
                        let text = refused.to_string();
                        match self.not_ready.as_mut() {
                            Some((_, _, last)) => *last = text,
                            None => {
                                let bound = meta_primary_wait(sink.timeout);
                                self.not_ready = Some((
                                    tokio::time::Instant::now() + bound,
                                    std::time::Duration::from_millis(100),
                                    text,
                                ));
                            }
                        }
                        self.pending.push(at);
                    }
                    Ok(Batched::Failed(refused)) => self.ready.push_back((at, Err(refused))),
                    Err(Refused::Answered(_)) => self.to_read_alone.push_back(at),
                    Err(Refused::Sink(why)) => {
                        self.ready.push_back((at, Err(SinkError::Read(why))))
                    }
                }
            }
        }
    }
}

/// The three documents of one index's `_mget`, each when found.
struct Kept {
    marker: Option<Found>,
    record: Option<Found>,
    stuck: Option<Found>,
}

impl Found {
    /// The `(seq_no, primary_term)` a write conditional on this read names.
    fn version(&self) -> Option<(u64, u64)> {
        self.seq_no.zip(self.primary_term)
    }
}

/// The `state` of a record's tombstone.
pub(crate) const FORGOTTEN: &str = "forgotten";

/// A stamp as the documents keep it: `null` with none.
pub(crate) fn stamp_value(stamp: Option<&Stamp>) -> Value {
    stamp.map_or(
        Value::Null,
        |stamp| json!({ "writer": stamp.writer, "seq": stamp.seq }),
    )
}

/// Gaps as a marker keeps them: a list of `{from, to}`.
pub(crate) fn gaps_value(gaps: &[sink::Gap]) -> Value {
    gaps.iter()
        .map(|gap| json!({ "from": gap.from, "to": gap.to }))
        .collect()
}

/// The stamp a document keeps, when it keeps one this version reads.
fn read_stamp(source: &Value) -> Option<Stamp> {
    let stamp = source.get("stamp")?;
    Some(Stamp::new(
        stamp.get("writer").and_then(Value::as_str)?,
        stamp.get("seq").and_then(Value::as_u64)?,
    ))
}

impl OpensearchSink {
    /// What the meta index keeps about detaching `mapping`'s index, with a
    /// half-moved seed marker put back first, stamped `stamp`.
    pub(crate) async fn read_detachment(
        &self,
        mapping: &IndexMapping,
        stamp: &Stamp,
    ) -> Result<Detachment> {
        let hash_alias = self.hash_alias(mapping.index.as_ref(), &mapping.hash.to_string());
        let kept = self.read_kept(&hash_alias).await?;
        self.decide_detachment(&hash_alias, kept, stamp).await
    }

    /// What `kept`, the documents of `hash_alias` as read, say about
    /// detaching its index: with the generation the alias serves when the
    /// reading asks, and a half-moved seed marker put back first, stamped
    /// `stamp`.
    async fn decide_detachment(
        &self,
        hash_alias: &str,
        kept: Kept,
        stamp: &Stamp,
    ) -> Result<Detachment> {
        let Kept {
            marker,
            record,
            stuck,
        } = kept;
        let version = record
            .as_ref()
            .and_then(Found::version)
            .map(|(seq_no, term)| format!("{seq_no}:{term}"));
        let mut reading = plan::reading(
            marker.as_ref().map(|found| &found.source),
            record.as_ref().map(|found| &found.source),
            version.as_deref(),
        );
        let serving = match reading.asks_serving() {
            Some(active) => {
                let serving: Vec<u64> = self
                    .alias_holders(hash_alias)
                    .await
                    .map_err(as_read)?
                    .iter()
                    .filter_map(|holder| parse_generation(hash_alias, holder))
                    .collect();
                serving
                    .iter()
                    .copied()
                    .find(|generation| *generation == active)
                    .or_else(|| serving.first().copied())
            }
            None => None,
        };
        let put_back = reading.put_back.take();
        let mut kept = reading.serving(serving);
        kept.stuck = stuck.map(|stuck| {
            let text = |key: &str| {
                stuck
                    .source
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            };
            StuckClock::new(text("since"), text("seen_at"))
        });
        if let (Some(doc), Some(marker)) = (put_back, &marker) {
            self.put_back(hash_alias, marker, &doc, stamp).await?;
            kept.marker_stamp = Some(stamp.clone());
        }
        Ok(kept)
    }

    /// [`read_detachment`](Self::read_detachment) of each of `mappings`,
    /// read together (`Records::detachments`): the records of every index
    /// still to read in one `_mget` (in requests of [`RECORDS_PER_MGET`]
    /// indexes), each index decided from its own documents and yielded as
    /// soon as it is. Indexes whose documents say the meta index's shard is
    /// not ready wait for it together, one health wait for all of them, then
    /// are read again, up to the read's bound. A request the destination
    /// answered and refused whole (its status, or an answer that isn't its
    /// documents) is read again index by index, at most
    /// [`sink::READS_AT_ONCE`] at once, each as
    /// [`read_detachment`](Self::read_detachment) reads it: a refusal that
    /// comes from one index's documents then holds only that index. One that
    /// gets no answer (a connection failure, a timeout) or whose login or
    /// permissions are refused fails every index still to read at once,
    /// with no further request: reading each alone would only repeat it.
    pub(crate) fn read_detachments(
        &self,
        mappings: Vec<IndexMapping>,
        stamp: Stamp,
    ) -> BoxStream<'_, (usize, Result<Detachment>)> {
        let aliases = mappings
            .iter()
            .map(|mapping| self.hash_alias(mapping.index.as_ref(), &mapping.hash.to_string()))
            .collect();
        let reading = Reading {
            pending: (0..mappings.len()).collect(),
            mappings,
            aliases,
            stamp,
            ready: VecDeque::new(),
            to_decide: VecDeque::new(),
            to_read_alone: VecDeque::new(),
            working: FuturesUnordered::new(),
            not_ready: None,
        };
        futures::stream::unfold(reading, move |mut reading| async move {
            let next = reading.next(self).await?;
            Some((next, reading))
        })
        .boxed()
    }

    /// The documents of each of `aliases`, in `_mget`s of at most
    /// [`RECORDS_PER_MGET`] indexes, one after another: per alias, what its
    /// documents say, or why its request failed as a whole. After a
    /// [`Refused::Sink`] no further request is sent: every alias left gets it.
    async fn read_kept_batch(
        &self,
        aliases: &[&str],
    ) -> Vec<std::result::Result<Batched, Refused>> {
        let mut answers = Vec::with_capacity(aliases.len());
        for chunk in aliases.chunks(RECORDS_PER_MGET) {
            match self.read_kept_chunk(chunk).await {
                Ok(got) => answers.extend(got.into_iter().map(Ok)),
                Err(Refused::Answered(why)) => {
                    answers.extend(chunk.iter().map(|_| Err(Refused::Answered(why.clone()))));
                }
                Err(Refused::Sink(why)) => {
                    let left = aliases.len() - answers.len();
                    answers.extend((0..left).map(|_| Err(Refused::Sink(why.clone()))));
                    break;
                }
            }
        }
        answers
    }

    async fn read_kept_chunk(
        &self,
        aliases: &[&str],
    ) -> std::result::Result<Vec<Batched>, Refused> {
        let ids: Vec<[String; 3]> = aliases
            .iter()
            .map(|alias| {
                [
                    (*alias).to_owned(),
                    format!("detach:{alias}"),
                    format!("stuck:{alias}"),
                ]
            })
            .collect();
        let url = format!("{}/{}/_mget", self.base_url, self.meta_index());
        let context = "reading the detach records failed";
        let flat: Vec<&String> = ids.iter().flatten().collect();
        let unanswered = |e| Refused::Sink(as_read(request_error(context, e)).to_string());
        let response = self
            .maybe_auth(self.client.post(&url).json(&json!({ "ids": flat })))
            .send()
            .await
            .map_err(unanswered)?;
        let status = response.status();
        let text = response.text().await.map_err(unanswered)?;
        if status == reqwest::StatusCode::NOT_FOUND && is_index_not_found(&text) {
            return Ok(aliases
                .iter()
                .map(|_| {
                    Batched::Kept(Box::new(Kept {
                        marker: None,
                        record: None,
                        stuck: None,
                    }))
                })
                .collect());
        }
        if matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            return Err(Refused::Sink(format!("{context}: HTTP {status}: {text}")));
        }
        if !status.is_success() {
            return Err(Refused::Answered(format!(
                "{context}: HTTP {status}: {text}"
            )));
        }
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| Refused::Answered(format!("{context}: {e}: {text}")))?;
        let docs = body
            .get("docs")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if docs.len() != flat.len() {
            return Err(Refused::Answered(format!(
                "{context}: expected {} documents, got {}: {text}",
                flat.len(),
                docs.len()
            )));
        }
        Ok(docs
            .chunks_exact(3)
            .zip(&ids)
            .map(|(docs, [marker_id, record_id, stuck_id])| {
                let [marker, record, stuck] = docs else {
                    return Batched::Failed(SinkError::Read(format!(
                        "{context}: expected 3 documents"
                    )));
                };
                let kept = (|| {
                    Ok(Kept {
                        marker: found(marker, marker_id, context)?,
                        record: found(record, record_id, context)?,
                        stuck: found(stuck, stuck_id, context)?,
                    })
                })()
                .map_err(as_read);
                match kept {
                    Ok(kept) => Batched::Kept(Box::new(kept)),
                    Err(refused) if crate::generations::shard_not_ready(&refused) => {
                        Batched::NotReady(refused)
                    }
                    Err(refused) => Batched::Failed(refused),
                }
            })
            .collect())
    }

    /// The seed marker, the detach record and the stuck clock of
    /// `hash_alias`, in one `_mget`, each with its version.
    async fn read_kept(&self, hash_alias: &str) -> Result<Kept> {
        self.meta_read(|| self.read_kept_once(hash_alias)).await
    }

    async fn read_kept_once(&self, hash_alias: &str) -> Result<Kept> {
        let ids = [
            hash_alias.to_owned(),
            format!("detach:{hash_alias}"),
            format!("stuck:{hash_alias}"),
        ];
        let url = format!("{}/{}/_mget", self.base_url, self.meta_index());
        let context = "reading the detach records failed";
        let response = self
            .maybe_auth(self.client.post(&url).json(&json!({ "ids": ids })))
            .send()
            .await
            .map_err(|e| request_error(context, e))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| request_error(context, e))?;
        if status == reqwest::StatusCode::NOT_FOUND && is_index_not_found(&text) {
            return Ok(Kept {
                marker: None,
                record: None,
                stuck: None,
            });
        }
        if !status.is_success() {
            return Err(SinkError::Write(format!(
                "{context}: HTTP {status}: {text}"
            )));
        }
        let body: Value = serde_json::from_str(&text)
            .map_err(|e| SinkError::Write(format!("{context}: {e}: {text}")))?;
        let docs = body
            .get("docs")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        let [marker_id, record_id, stuck_id] = &ids;
        let [marker, record, stuck] = docs else {
            return Err(SinkError::Write(format!(
                "{context}: expected 3 documents, got {}: {text}",
                docs.len()
            )));
        };
        Ok(Kept {
            marker: found(marker, marker_id, context)?,
            record: found(record, record_id, context)?,
            stuck: found(stuck, stuck_id, context)?,
        })
    }

    /// Put the seed marker back as `doc` ([`plan::put_back`]), stamped
    /// `stamp`, conditionally on `marker` as read.
    async fn put_back(
        &self,
        hash_alias: &str,
        marker: &Found,
        doc: &Value,
        stamp: &Stamp,
    ) -> Result<()> {
        if let record::Written::Conflict = self
            .put_if(hash_alias, doc, Some(marker), Some(stamp))
            .await?
        {
            return Err(SinkError::Write(format!(
                "putting the seed marker of {hash_alias} back failed: it changed since it was read"
            )));
        }
        tracing::warn!(
            hash_alias,
            "a detach left the seed marker moved with no record beside it; put back on the generation it came from"
        );
        Ok(())
    }
}

/// The generation a marker's `detaching_from` names, or why this version
/// can't read it.
fn generation_of(from: &Value) -> std::result::Result<u64, String> {
    if !from.is_object() {
        return Err(format!(
            "the seed marker's detaching_from is not an object: {from}"
        ));
    }
    from.get("generation")
        .and_then(Value::as_u64)
        .ok_or_else(|| format!("the seed marker's detaching_from names no generation: {from}"))
}

/// Where `marker` stands against a record naming `serving`: `None` for a
/// marker naming no generation.
fn marker_at(marker: &Value, serving: Option<u64>) -> Option<MarkerAt> {
    let generation = marker.get("active_generation").and_then(Value::as_u64)?;
    let seeded = marker
        .get("seeded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Some(match serving {
        Some(serving) if serving == generation => MarkerAt::Serving { seeded },
        Some(serving) if serving < generation => MarkerAt::Newer { seeded },
        _ => MarkerAt::Elsewhere { seeded },
    })
}

/// Whether `text` is OpenSearch's answer for a missing index.
fn is_index_not_found(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|body| is_missing_index(&body))
}

/// Whether `answer` (a response, or one `_mget` document) is OpenSearch's
/// error for a missing index.
fn is_missing_index(answer: &Value) -> bool {
    answer
        .get("error")
        .and_then(|error| error.get("type"))
        .and_then(Value::as_str)
        == Some("index_not_found_exception")
}

/// One `_mget` document, which must answer for `id`: found, not found
/// (`None`), or an error, which only a missing meta index turns into "not
/// found". Anything else is an error.
fn found(doc: &Value, id: &str, context: &str) -> Result<Option<Found>> {
    let found = if let Some(error) = doc.get("error") {
        if !is_missing_index(doc) {
            return Err(SinkError::Write(format!("{context}: {error}")));
        }
        None
    } else {
        match doc.get("found").and_then(Value::as_bool) {
            Some(false) => None,
            Some(true) => Some(Found {
                source: doc.get("_source").cloned().unwrap_or(Value::Null),
                seq_no: doc.get("_seq_no").and_then(Value::as_u64),
                primary_term: doc.get("_primary_term").and_then(Value::as_u64),
            }),
            None => {
                return Err(SinkError::Write(format!(
                    "{context}: a document answered neither found nor an error: {doc}"
                )));
            }
        }
    };
    let answered = doc.get("_id").and_then(Value::as_str);
    if answered != Some(id) {
        return Err(SinkError::Write(format!(
            "{context}: asked for {id}, answered for {}: {doc}",
            answered.unwrap_or("no id")
        )));
    }
    Ok(found)
}

/// A detach record as this version reads it.
fn read_record(source: &Value) -> DetachRecord {
    let unreadable = |reason: String| DetachRecord::Unreadable { reason };
    if !source.is_object() {
        return unreadable(format!("the record is not an object: {source}"));
    }
    let live_only = match source.get("live_only") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(live_only)) => *live_only,
        Some(other) => return unreadable(format!("`live_only` is not a boolean: {other}")),
    };
    match source.get("state").and_then(Value::as_str) {
        Some("detached") => DetachRecord::Detached { live_only },
        Some("rebuilding") => DetachRecord::Rebuilding { live_only },
        Some(other) => unreadable(format!("its state `{other}` is not one this version knows")),
        None => unreadable(format!("it names no state: {source}")),
    }
}

pub(crate) mod plan;
mod record;

#[cfg(test)]
mod tests;

/// The gaps a seed marker keeps: `gaps`, or a single `gap` as an earlier
/// step 4 wrote it, read as a list of one. A gap that can't be read is
/// never "no gap" (review of the step-4 fixes, m-c): it reads as one with
/// both ends unknown, which refuses every position until a read while the
/// slot is held settles it, and is logged loudly.
fn read_gaps(marker: &Value) -> Vec<sink::Gap> {
    let one = |gap: &Value| {
        if !gap.is_object() {
            tracing::error!(%gap, "a gap the seed marker keeps can't be read: taken as a gap with both ends unknown, which refuses every position until it is settled. flusso settles it by itself at its next read while it holds the slot (to where the lane stands, refusing only the past from there); a detached lane keeps it until it is attached. Meanwhile a reindex on a sink that can rebuild clears it");
        }
        let text = |key: &str| gap.get(key).and_then(Value::as_str).map(str::to_owned);
        sink::Gap {
            from: text("from"),
            to: text("to"),
        }
    };
    match (
        marker.get("gaps").filter(|gaps| !gaps.is_null()),
        marker.get("gap").filter(|gap| !gap.is_null()),
    ) {
        (Some(Value::Array(gaps)), _) => gaps.iter().map(one).collect(),
        (Some(other), _) | (None, Some(other)) => vec![one(other)],
        (None, None) => Vec::new(),
    }
}
