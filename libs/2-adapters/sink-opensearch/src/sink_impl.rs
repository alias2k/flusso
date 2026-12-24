//! The [`Sink`] trait implementation: how the sink engine's `ensure_index` /
//! `write` / `is_seeded` / `mark_seeded` / `reindex` calls drive the
//! alias-over-generations scheme and the bulk writes. The
//! lower-level pieces live in [`transport`](crate), [`generations`](crate),
//! [`mapping`](crate), and [`bulk`](crate).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use async_trait::async_trait;
use kernel::{Envelope, IndexMapping, IndexName, Op};
use serde_json::{Value, json};
use sink::{
    CaughtUp, Ensured, Records, RejectedDocument, Result, Seeding, Sink, SinkError, Stamp,
    TargetId, Visibility, WriteReport,
};
use tracing::{debug, info, warn};

use crate::bulk::{BulkAction, bulk_action_fragment, plan_chunks, refused_id, render_document};
use crate::generations::{
    self, generation_name, next_generation, parse_generation, plan_seed_actions,
};
use crate::loading::{Baseline, Judged};
use crate::{IndexTarget, OpensearchSink};

#[async_trait]
impl Sink for OpensearchSink {
    async fn ensure_index(&self, mapping: &IndexMapping) -> Result<Ensured> {
        self.ensure_generation(mapping, None).await
    }

    /// Write `envelopes` as one or more bulk requests.
    ///
    /// Each envelope becomes one bulk action, addressed by its index's write
    /// target (see `IndexTarget::write_target`). Nothing is kept between
    /// calls, so concurrent writes share only the targets and the set of
    /// indexes left unrefreshed, each behind its own lock. Caught-up writes
    /// refresh one at a time: a later one waits for an earlier refresh. A write that fails
    /// before sending (an upsert carrying no document) sends nothing.
    ///
    /// The actions are split into bulk requests bounded by **both** caps: at
    /// most `batch_size` documents *and* at most `max_bytes` serialized bytes
    /// per request, so a few large documents can't push a request past
    /// OpenSearch's `http.max_content_length`. A single document larger than
    /// `max_bytes` is sent on its own (it can't be split) with a warning.
    ///
    /// **Refresh is forced only when `caught_up`**: the requests carry
    /// `?refresh=true`, and every index an earlier write left unrefreshed is
    /// refreshed after them, so everything written by the writes that returned
    /// before this one is searchable when it returns (`Immediate`). A write
    /// that isn't caught up forces nothing, keeping bulk indexing fast while a
    /// backlog drains; it reports `Within(refresh_interval)`, or `Deferred`
    /// with automatic refresh off (`refresh_interval = "-1"`), and its indexes
    /// are remembered for the next caught-up write.
    ///
    /// A missing target, or one refusing writes for now, is reported for its
    /// index as a whole, and the rest of the write still lands (see the `bulk`
    /// module docs). An id OpenSearch would refuse before running the
    /// request (empty, or an upsert's past 512 bytes) is one rejected
    /// document: it is never sent, so the rest of the write still lands.
    async fn write(&self, envelopes: &[Envelope], caught_up: bool) -> Result<WriteReport> {
        let caught_up = if caught_up {
            CaughtUp::All
        } else {
            CaughtUp::No
        };
        self.write_parts(&[envelopes], caught_up).await
    }

    /// Several lane items as one write: their documents go out in the same
    /// `_bulk` requests, chunked as one write's are (`batch_size`,
    /// `max_bytes`), so a merged write of up to `batch_size` documents is one
    /// request. Everything [`write`](Self::write) says holds for the whole
    /// call.
    #[tracing::instrument(
        name = "os.write",
        skip_all,
        fields(documents = parts.iter().map(|part| part.len()).sum::<usize>(), parts = parts.len(), caught_up = caught_up.is_caught_up()),
        err
    )]
    async fn write_parts(
        &self,
        parts: &[&[Envelope]],
        caught_up: CaughtUp<'_>,
    ) -> Result<WriteReport> {
        let profile = std::time::Instant::now();
        let label: String = parts
            .iter()
            .find_map(|part| part.first())
            .map_or_else(String::new, |envelope| envelope.index.to_string());
        let label = label.as_str();
        let sent_at = self.lock_unrefreshed().point();
        let mut actions = Vec::with_capacity(parts.iter().map(|part| part.len()).sum());
        let mut logical: HashMap<String, IndexName> = HashMap::new();
        for envelope in parts.iter().flat_map(|part| part.iter()) {
            let action = self.bulk_action(envelope)?;
            if !logical.contains_key(action.index()) {
                logical.insert(action.index().to_owned(), envelope.index.clone());
            }
            actions.push(action);
        }

        let rendered = std::time::Instant::now();
        if !actions.is_empty() {
            kernel::profile::add_units(
                "sink.write.render_documents",
                label,
                rendered - profile,
                actions.len() as u64,
            );
        }
        let mut rejected: Vec<RejectedDocument> = Vec::new();
        actions.retain(|action| match refused_id(action) {
            None => true,
            // No document can have the id, so the delete has nothing to remove.
            Some(_) if matches!(action, BulkAction::Delete { .. }) => false,
            Some(reason) => {
                rejected.push(RejectedDocument {
                    index: action.index().to_owned(),
                    id: action.id().to_owned(),
                    reason,
                });
                false
            }
        });

        if actions.is_empty() && rejected.is_empty() {
            let (visibility, refreshes) =
                self.settle_visibility(caught_up, &actions, sent_at).await;
            return Ok(WriteReport::clean()
                .visible(visibility)
                .sent(0)
                .refreshed(refreshes));
        }

        let mut fragments = Vec::with_capacity(actions.len());
        for action in &actions {
            let fragment = bulk_action_fragment(action)?;
            if fragment.len() > self.max_bytes {
                warn!(
                    bytes = fragment.len(),
                    max_bytes = self.max_bytes,
                    "a single document exceeds the bulk byte cap; sending it in its own request",
                );
            }
            fragments.push(fragment);
        }

        let sizes: Vec<usize> = fragments.iter().map(String::len).collect();
        let total_bytes: usize = sizes.iter().sum();
        let plan = plan_chunks(&sizes, self.batch_size, self.max_bytes);
        kernel::profile::add_units(
            "sink.write.action_lines",
            label,
            rendered.elapsed(),
            total_bytes as u64,
        );
        debug!(
            documents = actions.len(),
            requests = plan.len(),
            bytes = total_bytes,
            "writing",
        );

        let mut blocked: BTreeMap<IndexName, String> = BTreeMap::new();
        let mut missing: BTreeMap<IndexName, String> = BTreeMap::new();
        let mut start = 0usize;
        for &count in &plan {
            let end = start + count;
            let chunk_fragments = fragments.get(start..end).unwrap_or_default();
            let chunk_actions = actions.get(start..end).unwrap_or_default();
            let joining = std::time::Instant::now();
            let mut body = String::with_capacity(chunk_fragments.iter().map(String::len).sum());
            for fragment in chunk_fragments {
                body.push_str(fragment);
            }
            kernel::profile::add_units(
                "sink.write.join_body",
                label,
                joining.elapsed(),
                body.len() as u64,
            );
            let sending = std::time::Instant::now();
            let chunk = self
                .send_bulk_chunk_as(&body, chunk_actions, caught_up.is_caught_up(), label)
                .await?;
            kernel::profile::add_units(
                "sink.write.request",
                label,
                sending.elapsed(),
                chunk_actions.len() as u64,
            );
            rejected.extend(chunk.rejected);
            for (refused, into) in [(chunk.blocked, &mut blocked), (chunk.missing, &mut missing)] {
                for (physical, reason) in refused {
                    let Some(index) = logical.get(&physical) else {
                        return Err(SinkError::Write(format!(
                            "OpenSearch refused writes to {physical}, which no document of the \
                             write was bound for; failing the write so it is redelivered: {reason}"
                        )));
                    };
                    into.entry(index.clone()).or_insert(reason);
                }
            }
            start = end;
        }

        // The engine resolves failure policies by logical name.
        if !rejected.is_empty() {
            let to_logical = self.logical_names();
            for doc in &mut rejected {
                if let Some(logical) = to_logical.get(&doc.index) {
                    doc.index.clone_from(logical);
                }
            }
        }

        let settling = std::time::Instant::now();
        let (visibility, refreshes) = self.settle_visibility(caught_up, &actions, sent_at).await;
        kernel::profile::add("sink.write.settle_visibility", label, settling.elapsed());
        kernel::profile::add_units(
            "sink.write.adapter_total",
            label,
            profile.elapsed(),
            actions.len() as u64,
        );
        let refreshing_bulks = if caught_up.is_caught_up() {
            plan.len() as u64
        } else {
            0
        };
        let mut report = WriteReport::clean().rejecting(rejected);
        for (index, reason) in blocked {
            warn!(%index, %reason, "OpenSearch refuses writes to this index for now");
            report = report.blocking(index, reason);
        }
        for (index, reason) in missing {
            warn!(%index, %reason, "this index's target is gone");
            report = report.missing_target(index, reason);
        }
        Ok(report
            .visible(visibility)
            .sent(total_bytes as u64)
            .refreshed(refreshing_bulks + refreshes))
    }

    /// `batch_size`: the engine merges ready items up to it, so a merged
    /// write is not then split into a full request and a small one.
    fn write_limit(&self) -> Option<usize> {
        Some(self.batch_size)
    }

    /// Twice the processors of the cluster's smallest data node (`nodes`).
    async fn backfill_writes(&self) -> Option<std::num::NonZeroUsize> {
        self.suggested_backfill_writes().await
    }

    async fn is_seeded(&self, index: &IndexName) -> Result<bool> {
        let Some(target) = self.target(index.as_ref()) else {
            return Ok(false);
        };
        Ok(self
            .read_index_meta(&target.hash_alias)
            .await?
            .is_some_and(|(_, seeded)| seeded))
    }

    /// The hash alias serves a generation other than the one written: the
    /// rebuild's generation is being filled while readers stay on the old.
    async fn is_rebuilding(&self, index: &IndexName) -> Result<bool> {
        let Some(target) = self.target(index.as_ref()) else {
            return Ok(false);
        };
        let serving = self.alias_holders(&target.hash_alias).await?;
        Ok(!serving.is_empty() && !serving.contains(&target.generation))
    }

    async fn seeding(&self, index: &IndexName) -> Result<Seeding> {
        let Some(target) = self.target(index.as_ref()) else {
            return Ok(Seeding::Unseeded { walked: None });
        };
        Ok(match self.read_meta(&target.hash_alias).await? {
            Some(meta) if meta.seeded => Seeding::Seeded,
            Some(meta) => Seeding::Unseeded {
                walked: meta.walked,
            },
            None => Seeding::Unseeded { walked: None },
        })
    }

    /// A partial update of the index's meta doc, naming the active
    /// generation, so a later reindex (a new generation) or seed (whose
    /// read ignores it) leaves it unread.
    async fn record_walked(&self, index: &IndexName, mark: &str) -> Result<()> {
        let logical = index.as_ref();
        let Some(target) = self.target(logical) else {
            return Err(SinkError::Write(format!(
                "cannot record how far {logical}'s backfill got: it has no active generation"
            )));
        };
        let generation = parse_generation(&target.hash_alias, &target.generation).unwrap_or(1);
        self.update_walked(
            &target.hash_alias,
            json!({ "mark": mark, "generation": generation }),
        )
        .await
    }

    async fn forget_walked(&self, index: &IndexName) -> Result<()> {
        let Some(target) = self.target(index.as_ref()) else {
            return Ok(());
        };
        if self.read_meta(&target.hash_alias).await?.is_none() {
            return Ok(());
        }
        self.update_walked(&target.hash_alias, Value::Null).await
    }

    async fn mark_seeded(&self, index: &IndexName) -> Result<()> {
        self.seed(index, None).await
    }

    async fn reindex(&self, mapping: &IndexMapping) -> Result<()> {
        self.stage_reindex(mapping, None).await
    }

    async fn start_empty(&self, mapping: &IndexMapping) -> Result<bool> {
        self.stage_empty(mapping, None).await
    }

    fn records(&self) -> Option<&dyn Records> {
        Some(self)
    }
}

#[async_trait]
impl Records for OpensearchSink {
    async fn ensure_index_as(&self, mapping: &IndexMapping, stamp: &Stamp) -> Result<Ensured> {
        self.ensure_generation(mapping, Some(stamp)).await
    }

    async fn detachment(&self, mapping: &IndexMapping, stamp: &Stamp) -> Result<sink::Detachment> {
        self.read_detachment(mapping, stamp).await
    }

    fn detachments<'s>(
        &'s self,
        mappings: Vec<IndexMapping>,
        stamp: Stamp,
    ) -> futures::stream::BoxStream<'s, (usize, Result<sink::Detachment>)> {
        self.read_detachments(mappings, stamp)
    }

    async fn detach(
        &self,
        mapping: &IndexMapping,
        detach: &sink::Detach,
    ) -> Result<sink::Recorded> {
        self.write_detach(mapping, detach).await
    }

    async fn forget_detachment(
        &self,
        mapping: &IndexMapping,
        version: &sink::RecordVersion,
        stamp: &Stamp,
    ) -> Result<()> {
        self.forget_detach(mapping, version, stamp).await
    }

    async fn record_gaps(
        &self,
        mapping: &IndexMapping,
        decide: &sink::DecideGaps<'_>,
        stamp: &Stamp,
    ) -> Result<Vec<sink::Gap>> {
        self.write_gaps(mapping, decide, stamp).await
    }

    async fn begin_rebuild(&self, mapping: &IndexMapping, stamp: &Stamp) -> Result<u64> {
        self.write_rebuild(mapping, stamp).await
    }

    async fn demote(&self, mapping: &IndexMapping, live_only: bool, stamp: &Stamp) -> Result<()> {
        self.write_demotion(mapping, live_only, stamp).await
    }

    async fn mark_seeded_as(&self, index: &IndexName, stamp: &Stamp) -> Result<()> {
        self.seed(index, Some(stamp)).await
    }

    async fn reindex_as(&self, mapping: &IndexMapping, stamp: &Stamp) -> Result<()> {
        self.stage_reindex(mapping, Some(stamp)).await
    }

    async fn start_empty_as(&self, mapping: &IndexMapping, stamp: &Stamp) -> Result<bool> {
        self.stage_empty(mapping, Some(stamp)).await
    }
}

impl OpensearchSink {
    /// What a seed of `generation` finds: the hash alias's holders, the
    /// convenience alias's, and every other generation of the hash alias
    /// (alias holders and orphans alike, #121), to be dropped.
    async fn seed_lookup(
        &self,
        hash_alias: &str,
        convenience: &str,
        generation: &str,
    ) -> Result<(Vec<String>, Vec<String>, BTreeSet<String>)> {
        let aliases = [hash_alias, convenience];
        let (mut holders, generations) =
            tokio::try_join!(self.alias_map(&aliases), self.list_generations(hash_alias),)?;
        let serving = holders.remove(hash_alias).unwrap_or_default();
        let named = holders.remove(convenience).unwrap_or_default();
        let stale = serving
            .iter()
            .cloned()
            .chain(generations)
            .filter(|name| name != generation && parse_generation(hash_alias, name).is_some())
            .collect();
        Ok((serving, named, stale))
    }

    /// When the write that just sent `written` becomes searchable.
    ///
    /// A write that isn't caught up leaves its indexes to the next caught-up
    /// write, and to the periodic refresh while one is set. A caught-up write
    /// forced a refresh of what it sent; it also refreshes every index earlier
    /// writes left, so `Immediate` covers every write that returned before it,
    /// as the port requires. If that refresh fails the documents are still
    /// durable: the indexes stay remembered for the next caught-up write, and
    /// the write reports what the periodic refresh promises.
    async fn settle_visibility(
        &self,
        caught_up: CaughtUp<'_>,
        written: &[BulkAction],
        sent_at: u64,
    ) -> (Visibility, u64) {
        let unforced = match self.refresh_period() {
            Some(period) => Visibility::Within(period),
            None => Visibility::Deferred,
        };
        if !caught_up.is_caught_up() {
            if written.is_empty() {
                return (Visibility::Immediate, 0);
            }
            self.lock_unrefreshed()
                .mark(written.iter().map(|action| action.index().to_owned()));
            return (unforced, 0);
        }
        // One caught-up refresh at a time: a second one waits here, then sees
        // what this one put back if it failed, so neither answers `Immediate`
        // before a refresh covering the earlier writes succeeded.
        let _refreshing = self.refreshing.lock().await;
        // Only the marks of the indexes the write is caught up for: a trickle
        // on one index doesn't refresh another index's backlog. A mark whose
        // index the sink can't name is refreshed (more than asked, never less).
        let logical = self.logical_names();
        let in_scope = |index: &str| logical.get(index).is_none_or(|name| caught_up.covers(name));
        let pending = self
            .lock_unrefreshed()
            .take_uncovered(sent_at, in_scope, |index| {
                written.iter().any(|action| action.index() == index) && self.single_shard(index)
            });
        if pending.is_empty() {
            return (Visibility::Immediate, 0);
        }
        let names: BTreeSet<String> = pending.keys().cloned().collect();
        match self.refresh_indexes(&names).await {
            Ok(()) => (Visibility::Immediate, 1),
            Err(error) => {
                warn!(%error, "could not refresh indexes earlier writes left unrefreshed; retrying on the next caught-up write");
                self.lock_unrefreshed().restore(pending);
                (unforced, 1)
            }
        }
    }

    fn lock_unrefreshed(&self) -> std::sync::MutexGuard<'_, crate::refresh::Unrefreshed> {
        self.unrefreshed
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The bulk action that writes `envelope`, addressed by its index's write
    /// target (see `IndexTarget::write_target`).
    fn bulk_action(&self, envelope: &Envelope) -> Result<BulkAction> {
        let logical = envelope.index.as_ref();
        let (index, require_alias) = match self.target(logical) {
            Some(target) => {
                let (index, require_alias) = target.write_target();
                (index.to_owned(), require_alias)
            }
            None => (logical.to_owned(), false),
        };
        let id = envelope.id.clone();
        let action = match (envelope.op, &envelope.document) {
            (Op::Upsert, Some(document)) => BulkAction::Index {
                index,
                id,
                doc: render_document(document)?,
                require_alias,
            },
            (Op::Upsert, None) => {
                return Err(SinkError::Write(format!(
                    "upsert of {}/{id} carries no document",
                    envelope.index
                )));
            }
            (Op::Delete, _) => BulkAction::Delete { index, id },
        };
        Ok(action)
    }
}

/// Run `step` and record how long it took under `label` (profile, #654).
async fn timed<T>(step: &'static str, label: &str, run: impl Future<Output = T>) -> T {
    let started = std::time::Instant::now();
    let output = run.await;
    kernel::profile::add(step, label, started.elapsed());
    output
}

/// How long each step of a `mark_seeded` took, for its debug line.
struct Steps {
    last: std::time::Instant,
    done: Vec<(&'static str, std::time::Duration)>,
}

impl Steps {
    fn start() -> Self {
        Self {
            last: std::time::Instant::now(),
            done: Vec::new(),
        }
    }

    fn mark(&mut self, step: &'static str) {
        let now = std::time::Instant::now();
        self.done.push((step, now - self.last));
        self.last = now;
    }
}

impl std::fmt::Display for Steps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (n, (step, took)) in self.done.iter().enumerate() {
            let sep = if n == 0 { "" } else { " " };
            write!(f, "{sep}{step}={:.1}ms", took.as_secs_f64() * 1000.0)?;
        }
        Ok(())
    }
}

impl OpensearchSink {
    /// Ensure a concrete generation index exists for `mapping`, reachable through
    /// the stable hash alias `{logical}_{hash}`.
    ///
    /// The addressable name `{logical}_{hash}` is an **alias**; the data lives in
    /// a concrete generation `{logical}_{hash}_{gen}` behind it (created
    /// `dynamic: strict`, `refresh_interval: -1` for fast bulk seeding). The
    /// per-index meta doc records the active generation and whether it's seeded:
    ///
    /// - **seeded** — reuse that generation; (re)assert the aliases onto it.
    /// - **unseeded** (fresh, or a [`reindex`](Self::reindex) staged a new
    ///   generation) — make sure the generation index exists, but point the alias
    ///   at it *only* when nothing else is serving yet. A reindex leaves the alias
    ///   on the old generation until [`mark_seeded`](Self::mark_seeded) swaps it,
    ///   so reads never see a half-built index.
    /// - **seeded, but the generation is gone** — the marker is retracted
    ///   (rewritten unseeded, with a warning) and the generation recreated
    ///   empty, so the engine's [`is_seeded`](Self::is_seeded) reports `false`
    ///   and the backfill refills it. Deleting the generation index is therefore
    ///   a "rebuild this index on the next start" signal, never a way to end up
    ///   serving an empty index that claims to be seeded.
    /// - **unseeded, but the generation is not the one flusso created** — its
    ///   `index.uuid` differs from the one the meta doc recorded at creation,
    ///   and the hash alias doesn't serve it (no write auto-creates one with
    ///   the alias on it; the one reads see is kept and its uuid recorded).
    ///   An unseeded generation is written by its concrete name, so after it
    ///   is deleted, a write under OpenSearch's default
    ///   `action.auto_create_index` recreates it, dynamically mapped and
    ///   holding only what came after. It is deleted and created again,
    ///   strict and empty, with no checkpoint. (A seeded generation is
    ///   written only through its alias with `require_alias`, so nothing
    ///   auto-creates it; another uuid there is a restore, adopted.)
    ///
    /// The answer names the generation by its `index.uuid`, and says it was
    /// created when it did not exist (or was replaced) on this call.
    ///
    /// The outcome also picks where [`write`](Self::write) writes: a seeded
    /// index through its hash alias, an unseeded one through its generation.
    ///
    /// Safe to run for several indexes at once: each has its own meta
    /// document (keyed by its hash alias), generations and aliases, and the
    /// shared meta index is created by its first write, which OpenSearch's
    /// auto-create takes from several writers at once.
    #[tracing::instrument(
        name = "os.ensure_index",
        skip_all,
        fields(index = mapping.index.as_ref()),
        err,
    )]
    pub(crate) async fn ensure_generation(
        &self,
        mapping: &IndexMapping,
        stamp: Option<&Stamp>,
    ) -> Result<Ensured> {
        let logical = mapping.index.as_ref();
        let hash_alias = self.hash_alias(logical, &mapping.hash.to_string());

        // The previous scheme created `{logical}_{hash}` as a *concrete* index;
        // the new scheme needs that name free for an alias. Refuse rather than
        // clobber, so an operator migrates deliberately.
        if self.concrete_index_exists(&hash_alias).await? {
            return Err(SinkError::Write(format!(
                "{hash_alias} exists as a concrete index from an older flusso version; \
                 reindex it into {hash_alias}_1 and delete {hash_alias} so the name can become an alias"
            )));
        }

        let meta = self.read_meta(&hash_alias).await?;
        let (mut generation, mut seeded, recorded) = match &meta {
            Some(meta) => (meta.generation, meta.seeded, meta.uuid.clone()),
            None => {
                // No meta doc, but a generation of ours already holds the hash
                // alias: a start that died between creating it (with its
                // aliases) and writing the doc. Reuse it, unseeded: a second
                // generation beside it would leave readers on the empty first
                // until the seed. Any other generation is swept by the seed.
                let holding = self
                    .alias_holders(&hash_alias)
                    .await?
                    .iter()
                    .find_map(|holder| parse_generation(&hash_alias, holder));
                let generation = match holding {
                    Some(generation) => generation,
                    None => {
                        next_generation(&self.list_generations(&hash_alias).await?, &hash_alias)
                    }
                };
                (generation, false, None)
            }
        };
        let mut index = generation_name(&hash_alias, generation);
        let convenience = self.convenience_alias(logical);
        let mut live = self.index_uuid(&index).await?;
        let mut adopted = None;
        if let (Some(found), Some(made)) = (&live, &recorded)
            && found != made
        {
            if seeded {
                info!(
                    index,
                    "the seeded generation has another index.uuid than when it was created \
                     (restored from a snapshot, or recreated by hand?); keeping it"
                );
            } else if self.alias_holders(&hash_alias).await?.contains(&index) {
                // No write auto-creates a generation with the hash alias on
                // it: this is the one reads see, its number taken again since
                // the marker's uuid was (the review of #498, round 2).
                warn!(
                    index,
                    "the generation reads see has another index.uuid than the seed marker \
                     recorded; keeping it and recording its uuid"
                );
                adopted = Some(made.clone());
            } else {
                warn!(
                    index,
                    "this generation is not the one flusso created (deleted, then recreated by a \
                     write under action.auto_create_index); deleting it and creating it again"
                );
                self.delete_index(&index).await?;
                live = None;
            }
        }
        // An unseeded generation that loads (`backfill_tuning`) may have lost
        // writes since: it is never filled further. The one reads see stays,
        // with its configured settings, until the seed of the generation
        // built in its place; any other is deleted and created again under
        // its name. An existing generation reads see is given the loading
        // settings only while it is untouched (decided below, once it is
        // refreshed): a first generation whose creating staging failed.
        let options = self.index_options_for(&mapping.index);
        let mut loading = None;
        let mut enter = false;
        if let (false, Some(found)) = (seeded, &live) {
            let baseline = meta
                .as_ref()
                .and_then(|meta| meta.loading.clone())
                .filter(|_| recorded.as_ref() == Some(found));
            match self
                .judge_loading(&index, &hash_alias, generation, baseline, &options)
                .await?
            {
                Judged::Live => {}
                Judged::Enter => enter = true,
                Judged::Loading(terms) => loading = Some(terms),
                Judged::Replace(why) => {
                    warn!(
                        index,
                        %why,
                        "this index may have lost writes it acknowledged while it loaded with \
                         index.translog.durability = async; building it again from the first key"
                    );
                    if self.alias_holders(&hash_alias).await?.contains(&index) {
                        self.restore_settings(&index, &options).await?;
                        generation = next_generation(
                            &self.list_generations(&hash_alias).await?,
                            &hash_alias,
                        );
                        index = generation_name(&hash_alias, generation);
                    } else {
                        self.delete_index(&index).await?;
                    }
                    live = None;
                    adopted = None;
                }
            }
        }
        let exists = live.is_some();
        if exists {
            debug!(index, "generation exists; leaving its mapping untouched");
        } else if seeded {
            warn!(
                index,
                "the seed marker names a generation that no longer exists; \
                 recreating it empty and reseeding",
            );
            seeded = false;
        }

        let mut holders = self
            .alias_map(&[hash_alias.as_str(), convenience.as_str()])
            .await?;
        let held = |holders: &generations::Holders, alias: &str| {
            holders.get(alias).cloned().unwrap_or_default()
        };
        // Point the aliases at this generation when it's the live seeded one,
        // or when nothing serves yet (the first generation). A rebuild of an
        // already-served index leaves them on the old generation until
        // mark_seeded swaps them, so reads never hit a half-built index.
        let first = held(&holders, &hash_alias).is_empty();
        // What an earlier run wrote without a refresh is remembered nowhere.
        // One refresh per start makes it searchable, so a run can begin from
        // "everything written so far is searchable": for a seeded generation,
        // and for the one reads see whatever its flag (a live-only demotion
        // leaves it unseeded; the review of round 14, m-C). A closed
        // generation is skipped, not a failure: staging it must not stop the
        // sink, and its lane parks as blocked at its first write (stage 9
        // slice 3, C2).
        if exists && (seeded || held(&holders, &hash_alias).contains(&index)) {
            self.refresh_index_if_open(&index).await?;
        }

        if enter && held(&holders, &hash_alias).contains(&index) {
            let walked = meta.as_ref().is_some_and(|meta| meta.walked.is_some());
            enter = self.untouched(&index, walked).await;
            if !enter {
                info!(
                    index,
                    "reads see this unseeded generation and it is not empty; it is backfilled \
                     with its configured settings (backfill_tuning tunes an index reads see only \
                     while it holds nothing)"
                );
            }
        }

        if !exists {
            // Before the create: from here on the doc says unseeded and names
            // no uuid, so a failure after the create can't leave a "seeded"
            // or another generation's uuid beside the new, empty one. The
            // next staging adopts what it finds, unseeded.
            self.rewrite_marker(&hash_alias, generation, None, stamp)
                .await?;
            // The aliases this generation takes anyway, attached at creation:
            // one cluster-state update instead of one per alias. Never the
            // convenience alias while another index holds it: an alias added
            // at creation removes it from nothing.
            let mut attached: Vec<&str> = Vec::new();
            if first {
                attached.push(&hash_alias);
                if held(&holders, &convenience).is_empty() {
                    attached.push(&convenience);
                }
            }
            let created = match self.create_index(&index, mapping, &attached).await {
                // An index (not an alias) already has the convenience alias's
                // name: OpenSearch refuses the whole create. The convenience
                // alias is best effort; create with the hash alias alone and
                // let the alias step below warn, as before #403.
                Err(SinkError::Write(refused))
                    if attached.contains(&convenience.as_str())
                        && refused.contains("invalid_alias_name_exception") =>
                {
                    warn!(
                        index,
                        alias = %convenience,
                        "an index holds the convenience alias's name; creating the generation \
                         with the hash alias alone"
                    );
                    attached.retain(|alias| *alias != convenience.as_str());
                    self.create_index(&index, mapping, &attached).await?
                }
                other => other?,
            };
            if created {
                for alias in attached {
                    holders.insert(alias.to_owned(), vec![index.clone()]);
                }
            } else {
                holders = self
                    .alias_map(&[hash_alias.as_str(), convenience.as_str()])
                    .await?;
            }
            live = self.index_uuid(&index).await?;
            let Some(uuid) = &live else {
                return Err(SinkError::Write(format!(
                    "{index} was created but is gone again"
                )));
            };
            self.record_uuid(&hash_alias, generation, uuid).await?;
        }

        // Persist the active generation and its uuid, so a resumed run
        // targets the same one and can tell it from one recreated under its
        // name. A generation that did not exist (created here, or by a
        // concurrent creator since the check) holds nothing: its doc was
        // rewritten above without a checkpoint. One that already existed
        // keeps its doc, checkpoint (`walked`) included; a doc with no uuid
        // (an older flusso's, or a staging that failed after its create)
        // gains it.
        if exists {
            if meta.is_none() {
                self.rewrite_marker(&hash_alias, generation, live.as_deref(), stamp)
                    .await?;
            } else if let (Some(stale), Some(uuid)) = (&adopted, &live) {
                self.adopt_uuid(&hash_alias, generation, uuid, stale)
                    .await?;
            } else if recorded.is_none()
                && let Some(uuid) = &live
            {
                self.record_uuid(&hash_alias, generation, uuid).await?;
            }
        }

        if !seeded && (enter || (!exists && self.loads())) {
            loading = self
                .enter_loading(&index, &hash_alias, generation, &options)
                .await?;
        }

        // A caught-up write may skip refreshing an index only when its own
        // `?refresh=true` bulk refreshed all of it: one primary shard. Unknown
        // counts as several.
        let single_shard = match self.primary_shards(&index).await {
            Ok(shards) => shards == Some(1),
            Err(error) => {
                debug!(%error, index = %index, "could not read the shard count; a caught-up write will refresh it separately");
                false
            }
        };

        // The hash alias is load-bearing (the query client reads through it),
        // so its failure propagates; the convenience alias stays best-effort.
        if seeded || first {
            let serving = held(&holders, &hash_alias);
            let named = held(&holders, &convenience);
            let hash = (hash_alias.as_str(), serving.as_slice());
            let both = [hash, (convenience.as_str(), named.as_slice())];
            let none = BTreeSet::new();
            if let Some(actions) = plan_seed_actions(&index, &both, &none)
                && self.update_aliases(&actions).await.is_err()
            {
                if let Some(hash_only) =
                    plan_seed_actions(&index, std::slice::from_ref(&hash), &none)
                {
                    self.update_aliases(&hash_only).await?;
                }
                self.ensure_alias(&convenience, &index).await;
            }
        }
        let target = live.clone().map(TargetId::new);
        self.set_target(
            logical,
            IndexTarget {
                generation: index,
                hash_alias,
                seeded,
                single_shard,
                uuid: live,
                loading,
            },
        );
        Ok(if exists {
            Ensured::existing(target)
        } else {
            Ensured::created(target)
        })
    }

    /// Record that `index`'s active generation has been seeded, and make it the
    /// one the aliases serve.
    ///
    /// First makes the freshly-seeded generation searchable (one refresh) and
    /// hands it back to automatic refresh, *then* atomically repoints the hash
    /// alias (and the `{logical}` convenience alias) onto it and drops the
    /// superseded generation(s), *then* writes the seed marker. The ordering
    /// matters: on a fresh seed the alias is already on this generation (a no-op
    /// swap); on a reindex the swap is the moment the rebuild becomes visible —
    /// until here reads stayed on the old generation. If any step fails the
    /// marker isn't written, so the next run re-runs the (idempotent) backfill.
    ///
    /// Every other `{hash_alias}_{n}` is dropped too, not only the ones the
    /// alias moved off: a generation nothing serves and nothing builds (an
    /// orphan from a crash, or from an older flusso staging a second reindex
    /// over an in-flight one) would otherwise hold a full copy forever.
    pub(crate) async fn seed(&self, index: &IndexName, stamp: Option<&Stamp>) -> Result<()> {
        let logical = index.as_ref();
        let Some(target) = self.target(logical) else {
            return Err(SinkError::Write(format!(
                "cannot mark {logical} seeded: it has no active generation (ensure_index not run?)"
            )));
        };
        let IndexTarget {
            generation,
            hash_alias,
            uuid,
            ..
        } = &target;
        let active = parse_generation(hash_alias, generation).unwrap_or(1);
        let profile = std::time::Instant::now();

        // A generation deleted since staging, or recreated under its name by
        // a write under auto-create, holds only part of the rows: never seed
        // it. The engine stages the index again, which replaces it.
        let live = self.index_uuid(generation).await?;
        kernel::profile::add("sink.seed.uuid_check", logical, profile.elapsed());
        if live.is_none() || (uuid.is_some() && live != *uuid) {
            return Err(SinkError::TargetChanged(format!(
                "{generation} is not the generation staged for {logical} (deleted, or recreated \
                 by a write under action.auto_create_index)"
            )));
        }

        // A generation that loaded gets its configured settings and a flush
        // first, and is seeded only if no shard restarted before that flush.
        let mut steps = Steps::start();
        if let Some(baseline) = &target.loading {
            let options = self.index_options_for(index);
            self.finish_loading(generation, hash_alias, active, baseline, &options)
                .await?;
            self.set_target(
                logical,
                IndexTarget {
                    loading: None,
                    ..target.clone()
                },
            );
            steps.mark("settings+flush+terms");
        }

        // The refresh, the steady-state refresh interval and the lookups are
        // independent: run at once, the step costs the slowest of them. The
        // aliases move only after the refresh, so they never point readers at
        // an unrefreshed generation.
        let convenience = self.convenience_alias(logical);
        let together = std::time::Instant::now();
        let refreshed_at = self.lock_unrefreshed().point();
        let ((), (), (serving, named, stale)) = tokio::try_join!(
            timed("sink.seed.refresh", logical, self.refresh_index(generation)),
            timed(
                "sink.seed.restore_refresh_interval",
                logical,
                self.restore_auto_refresh(generation)
            ),
            timed(
                "sink.seed.alias_lookups",
                logical,
                self.seed_lookup(hash_alias, &convenience, generation)
            ),
        )?;
        kernel::profile::add(
            "sink.seed.refresh_settings_lookups_together",
            logical,
            together.elapsed(),
        );
        let moving = std::time::Instant::now();
        steps.mark("refresh+settings+lookup");
        self.lock_unrefreshed()
            .refreshed(refreshed_at, &[generation.as_str()]);

        // One atomic call moves both aliases and drops the old generations:
        // readers see the old generation or the new one. Refused (the
        // convenience alias's name taken by an index, or a stale generation
        // gone meanwhile), the holders are read again and the hash alias
        // moves alone; the convenience alias stays best-effort.
        // The alias already on this generation: a backfill in place, over
        // whatever gaps the marker keeps (B-1).
        let in_place = serving.contains(generation);
        let hash = (hash_alias.as_str(), serving.as_slice());
        let both = [hash, (convenience.as_str(), named.as_slice())];
        let retired: Vec<&String> = serving
            .iter()
            .chain(&stale)
            .filter(|name| *name != generation)
            .collect();
        let first = match plan_seed_actions(generation, &both, &stale) {
            Some(actions) => {
                self.update_seed_aliases(&actions, generation, &retired)
                    .await
            }
            None => Ok(()),
        };
        if let Err(error) = first {
            // The old generation is blocked (#479): no other request form
            // would pass; the engine parks the seed and retries it.
            if matches!(error, SinkError::RetireBlocked { .. }) {
                return Err(error);
            }
            warn!(
                index = logical,
                %error,
                "could not swap the aliases and drop the old generations in one call; \
                 reading them again and moving the hash alias alone",
            );
            let (serving, _, stale) = self
                .seed_lookup(hash_alias, &convenience, generation)
                .await?;
            let hash = (hash_alias.as_str(), serving.as_slice());
            if let Some(hash_only) =
                plan_seed_actions(generation, std::slice::from_ref(&hash), &stale)
            {
                let retired: Vec<&String> = serving
                    .iter()
                    .chain(&stale)
                    .filter(|name| *name != generation)
                    .collect();
                self.update_seed_aliases(&hash_only, generation, &retired)
                    .await?;
            }
            self.ensure_alias(&convenience, generation).await;
        }
        steps.mark("aliases");
        kernel::profile::add("sink.seed.alias_move", logical, moving.elapsed());
        // The hash alias serves the refreshed generation from here on. Until
        // it does, a mark under its name is an unforced write into the
        // generation it still serves, which this seed did not refresh.
        self.lock_unrefreshed()
            .refreshed(refreshed_at, &[hash_alias.as_str()]);

        let marking = std::time::Instant::now();
        self.write_seeded_marker(hash_alias, active, live.as_deref(), in_place, stamp)
            .await?;
        kernel::profile::add("sink.seed.marker", logical, marking.elapsed());
        let forgetting = std::time::Instant::now();
        steps.mark("marker");
        // A rebuild after a detach is finished with the seed (r4): its record
        // goes, after the marker. One left by a failure here is found
        // finished by the next staging and deleted then.
        if let Err(error) = self.forget_finished_rebuild(hash_alias, stamp).await {
            warn!(index = logical, %error, "could not delete the finished rebuild's detach record; the next staging does");
        }
        kernel::profile::add(
            "sink.seed.forget_rebuild_record",
            logical,
            forgetting.elapsed(),
        );
        kernel::profile::add("sink.seed.adapter_total", logical, profile.elapsed());
        debug!(index = logical, %generation, steps = %steps, "marked seeded");
        self.set_target(
            logical,
            IndexTarget {
                seeded: true,
                loading: None,
                ..target
            },
        );
        Ok(())
    }

    /// Stage a from-scratch rebuild of `index` into a fresh generation, leaving
    /// the current one serving reads. Only flips meta to the next (unseeded)
    /// generation; the following [`ensure_index`](Self::ensure_index) builds
    /// it, the backfill seeds it, and [`mark_seeded`](Self::mark_seeded) swaps
    /// the alias and drops the old generation. Creating the index is deferred
    /// to `ensure_index` because that's where the mapping is available.
    ///
    /// A no-op when the index isn't seeded (no meta doc, or `seeded: false`):
    /// a from-scratch rebuild is already pending, and staging yet another
    /// generation would orphan the one being built. Except an unseeded
    /// marker keeping a gap on the generation the alias serves: a backfill
    /// there would seed over the gap, so it moves too (B-1). And except a
    /// generation marked as having lost writes while it loaded
    /// ([`Baseline::Lost`]): a backfill there would seed without them.
    pub(crate) async fn stage_reindex(
        &self,
        mapping: &IndexMapping,
        stamp: Option<&Stamp>,
    ) -> Result<()> {
        let logical = mapping.index.as_ref();
        let hash_alias = self.hash_alias(logical, &mapping.hash.to_string());
        let meta = self.read_meta(&hash_alias).await?;
        let seeded = meta.as_ref().is_some_and(|meta| meta.seeded);
        let lost = meta
            .as_ref()
            .is_some_and(|meta| meta.loading == Some(Baseline::Lost));
        if !seeded && !lost && !self.reindex_moves(&hash_alias).await? {
            info!(
                logical,
                hash_alias,
                "reindex requested while a rebuild is already pending; nothing to stage"
            );
            return Ok(());
        }
        if let Some(meta) = meta.filter(|meta| meta.loading.is_some()) {
            self.restore_left(mapping, &hash_alias, meta.generation)
                .await?;
        }
        // Past everything that currently exists, so a crashed earlier reindex
        // can't make us reuse a live generation's name.
        let next = next_generation(&self.list_generations(&hash_alias).await?, &hash_alias);
        self.rewrite_marker(&hash_alias, next, None, stamp).await?;
        debug!(
            logical,
            hash_alias, next, "staged reindex into a new generation"
        );
        Ok(())
    }

    /// Give a loading generation the marker is about to leave its configured
    /// settings back: reads may see it until the next seed.
    async fn restore_left(
        &self,
        mapping: &IndexMapping,
        hash_alias: &str,
        generation: u64,
    ) -> Result<()> {
        let leaving = generation_name(hash_alias, generation);
        if self.index_uuid(&leaving).await?.is_some() {
            let options = self.index_options_for(&mapping.index);
            self.restore_settings(&leaving, &options).await?;
        }
        Ok(())
    }

    /// Move an unseeded marker whose generation holds documents to a new
    /// generation, as a reindex moves a seeded one: the backfill that follows
    /// then writes into an empty index, and the seed drops the old one. The
    /// old generation keeps its documents until then, so reads see what they
    /// saw; one that was loading gets its configured settings back first, as
    /// a reindex gives them, and the marker it leaves drops the baseline.
    ///
    /// Nothing moves for a seeded index (a reindex's to stage), one with no
    /// marker or no generation (`ensure_index` creates it empty), or a
    /// generation holding no document: a start that stops before its seed
    /// leaves no generation behind per attempt.
    pub(crate) async fn stage_empty(
        &self,
        mapping: &IndexMapping,
        stamp: Option<&Stamp>,
    ) -> Result<bool> {
        let logical = mapping.index.as_ref();
        let hash_alias = self.hash_alias(logical, &mapping.hash.to_string());
        let Some(meta) = self
            .read_meta(&hash_alias)
            .await?
            .filter(|meta| !meta.seeded)
        else {
            return Ok(false);
        };
        let index = generation_name(&hash_alias, meta.generation);
        if !self.may_hold_documents(&index).await? {
            return Ok(false);
        }
        if meta.loading.is_some() {
            self.restore_left(mapping, &hash_alias, meta.generation)
                .await?;
        }
        let next = next_generation(&self.list_generations(&hash_alias).await?, &hash_alias);
        self.rewrite_marker(&hash_alias, next, None, stamp).await?;
        info!(
            logical,
            hash_alias,
            next,
            "the unseeded generation holds documents written before the source lost its resume \
             point; backfilling into a new generation"
        );
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
