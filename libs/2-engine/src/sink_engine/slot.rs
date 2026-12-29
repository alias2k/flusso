//! The one way the sink engine makes a request that may erase, or loosen, a
//! record another process may rely on (ADR 0012 stage 10, O29 as the owner
//! narrowed it on 2026-11-26): this process destroys or rewrites no such
//! record unless it holds the slot.
//!
//! Each gated method checks [`Rereads::may_erase_records`] immediately before
//! its **sink call**, after every await that precedes it in its caller, so a
//! stream that ended while the caller read, ensured or waited is seen (the
//! sixth re-check, B-1). It also needs the index's records read under the
//! opening held now: records read under an earlier stream are read again
//! first, and the write goes out only when they are the same; another
//! process's change found there stops the deployment (the review of the
//! cut). The check is per sink call, not per HTTP request:
//! inside the call, OpenSearch's `mark_seeded` refreshes the whole new
//! generation (seconds on a large index), swaps the aliases and drops other
//! generations before it writes the marker and deletes the record;
//! `begin_rebuild` and `demote` delete generations before their conditional
//! writes, `detach` after its record. What stays open, for an owner lease
//! to close (#490): a sink call already begun when the stream ends, and the
//! time before this process notices Postgres dropped its walsender (the
//! slot still reads as held then).
//!
//! The engine holds its sink only as [`Plain`], whose `Sink` this module
//! alone can reach: it exposes the requests that erase nothing, and makes
//! [`Erasing`]. A call of an erasing request anywhere else in the engine
//! doesn't compile, however it is spelled (the seventh re-check, S-1). The
//! wall covers the engine crate: the daemon moves `SinkParts.sink` into
//! `SinkEngine::new` and the CLI keeps no clone of it.
//!
//! Every request that writes a record, a gap or the marker carries a
//! [`Stamp`] from [`KnownRecords`], which the sink stores in
//! what it writes (the review of round 10). A write of the record is then
//! read back while the slot is still held; a call that failed counts as
//! landed exactly when the record read back carries its own stamp. The gate
//! keeps this process from erasing another's record, and `known` tells it,
//! by who wrote what it reads, when another process changed one, which
//! stops the deployment (the cut of 2026-11-27).
//!
//! Every request of the [`Sink`] trait that writes a record, the seed marker
//! or a generation, from the OpenSearch adapter's requests, and why it is
//! gated or not (`gated`: refused here with no slot held):
//!
//! | Request (OpenSearch requests) | Without the slot |
//! | --- | --- |
//! | `mark_seeded` (aliases swapped, every other generation deleted, the marker written whole, a finished rebuild's record forgotten **best effort**: a failed forget only warns, and the call returns `Ok`) | gated: the marker erases any record and the gaps. Read back while held, a record the forget left is forgotten here at once (`forget_finished`, the review of the cut, B-1) |
//! | `forget_detachment` (a tombstone over `detach:…`, on the version read): the failed-detach clear (only a record this process wrote), a reattach | gated. A reattach checks the gate before its first write (its ensure), and its gap is gated too, so one refused writes nothing (#499); a stream that ends between its gap and its delete leaves the gap open, reused when asked again |
//! | `forget_detachment` of a rebuild a newer seeded generation finished (`forget_finished`) | safe: the record is obsolete, and the tombstone is conditional on the version read, so any write since fails it |
//! | `reindex` (the marker moved to a new generation) | gated: the reindex waits, its lane restaging |
//! | `reindex` at a `Fresh` source's staging (`reindex_at_a_fresh_start`) | safe: it runs before `prepare` creates the slot (#120), so no slot exists for another process to hold |
//! | `start_empty` at a `Fresh` source's staging (`start_empty_at_a_fresh_start`: an unseeded marker whose generation holds documents moved to a new generation) | safe, as the reindex above: it runs before `prepare` creates the slot, and only for an index staging found attached and unseeded |
//! | `begin_rebuild` (every generation but the serving one deleted, the marker moved, the record rewritten) | gated: the rebuild is owed |
//! | `demote` (every generation but the serving one deleted with its checkpoint, the marker and the record rewritten) | gated (the sixth re-check, S-2): what it deletes may be the rebuild the holder walks. A staging with no slot takes the lane as detached, its decision left to the first read while the slot is held, which demotes (`LaneState.undecided`): a pass of the read again begins only while held, and one of its reads that lands with no slot decides nothing that needs it |
//! | `detach` (the marker moved, the record written, every generation but the serving one deleted), staging's `DetachAgain`, and its `PutBack` of a rebuild nothing recorded on a sink that can't seed it (#493) | gated, as `demote`: a refused lane stays as it was; a staging with no slot takes it as detached and undecided, as for `demote` |
//! | `ensure_index` (the marker written whole, the generation created) | safe: the marker is written whole only when no marker names an existing generation. Nothing anyone holds is there: no rows, so neither a checkpoint nor a gap means anything; `detaching_from` matters only with no record, and losing it leaves an unseeded generation to backfill while reads stay on the serving one. As on `main` |
//! | `ensure_index` recording the uuid of the generation the marker names (`record_uuid`, and `adopt_uuid` for a number reused), on a generation that exists | safe: the marker keeps the stamp it was read with (the second review of #503, F2), so the process holding the slot reads it as it last read it; the uuid records a fact about the generation, loosens nothing, and is read afresh by each ensure, never judged |
//! | `ensure_index` deleting an unseeded generation whose `index.uuid` isn't the one recorded | safe: such a generation was recreated by a write under auto-create, not built by any process; a process writing to it restages. As on `main` |
//! | `detachment`, the read, putting a half-moved marker back (`PUT` on the marker read) | safe: only where the marker carries `detaching_from` and no record stands, on the version read. A detach is gated, so one between its two writes is the holder's (or one in flight as its stream ended: #490). Its record landing after the put back still says detached, and the next read detaches again (`DetachAgain`) |
//! | `record_gaps` (`_update` of the marker on the version read) | gated, every write: a reattach's new gap (#499), the attach's end (`record_reattached`) and a read's settle of an unknown end (`known_gaps`, the review of #503, M1). An `Attached` taken once the stream ended is still taken (the builder routes the lane's items to it), its end left open in the records, which refuses more. The next read while this process holds the slot writes the attach's place, which it remembers (`refused_ends`; the gate passes only with the records as this process knows them, so nothing of the lane was dropped or settled since). A later process, with no such memory, settles it at the larger of where its lane stands and the gap's start (the second review of #503, F1; issue #510). No end is written below its gap's start |
//! | `record_walked`, `forget_walked` (`_update` of `walked`) | safe: a checkpoint claims only this process's own pages, read only where no record stands against the index; forgetting one only makes a walk start earlier |
//! | `write`, `write_parts` (bulk) | plain writes of what the lanes hold: as on `main` |
//!
//! ```text
//! caller: read records, ensure, write a gap …   (awaits; the stream may end)
//! Erasing::forget_detachment(..)                 may_erase_records()? then send
//!   held     -> the request is sent
//!   not held -> NotHeld: the caller leaves the record and retries later
//! ```

use std::sync::Arc;

use kernel::{Envelope, IndexMapping, IndexName};
use sink::{
    CaughtUp, DecideGaps, Detach, DetachRecord, Detachment, Ensured, Gap, MarkerAt, RecordVersion,
    Recorded, Seeding, Sink, Stamp, WriteReport,
};

use super::known::{Change, KnownRecords};
use crate::Rereads;

/// The sink as the engine holds it: only the requests that erase or loosen
/// no record. The erasing ones exist only on [`Erasing`], made from this,
/// and the `Sink` inside is reachable from this module alone: a call that
/// skips the slot's check doesn't compile (the seventh re-check, S-1).
/// Every request that writes a record or the marker is stamped by
/// [`KnownRecords`], so this process's own writes are never taken for
/// another's (`known`).
#[derive(Debug, Clone)]
pub(super) struct Plain(Arc<dyn Sink>, Arc<KnownRecords>);

impl Plain {
    pub(super) fn new(sink: Arc<dyn Sink>, known: Arc<KnownRecords>) -> Self {
        Self(sink, known)
    }

    /// The erasing requests, each checked against `rereads`' slot right
    /// before its sink call; `mappings` name each index's records for the
    /// read back after a write.
    pub(super) fn erasing<'a>(
        &'a self,
        rereads: &'a Rereads,
        mappings: &'a [IndexMapping],
    ) -> Erasing<'a> {
        Erasing {
            sink: self.0.as_ref(),
            rereads,
            known: &self.1,
            mappings,
        }
    }

    /// Ensure `mapping`'s index; a marker it writes is stamped.
    pub(super) async fn ensure_index(&self, mapping: &IndexMapping) -> sink::Result<Ensured> {
        match self.0.records() {
            Some(records) => records.ensure_index_as(mapping, &self.1.stamp()).await,
            None => self.0.ensure_index(mapping).await,
        }
    }

    pub(super) async fn write_parts(
        &self,
        parts: &[&[Envelope]],
        caught_up: CaughtUp<'_>,
    ) -> sink::Result<WriteReport> {
        self.0.write_parts(parts, caught_up).await
    }

    pub(super) fn write_limit(&self) -> Option<usize> {
        self.0.write_limit()
    }

    pub(super) fn ordered(&self) -> bool {
        self.0.ordered()
    }

    pub(super) async fn backfill_capacity(&self) -> Option<sink::BackfillCapacity> {
        self.0.backfill_capacity().await
    }

    pub(super) async fn seeding(&self, index: &IndexName) -> sink::Result<Seeding> {
        self.0.seeding(index).await
    }

    /// Whether the sink keeps detach records (`Sink::records`): its records
    /// read then says whether a rebuild is under way.
    pub(super) fn keeps_records(&self) -> bool {
        self.0.records().is_some()
    }

    pub(super) async fn is_rebuilding(&self, index: &IndexName) -> sink::Result<bool> {
        self.0.is_rebuilding(index).await
    }

    /// The records' read; it may put a half-moved marker back, on the
    /// version read, stamped (the table above: safe).
    pub(super) async fn detachment(&self, mapping: &IndexMapping) -> sink::Result<Detachment> {
        read(self.0.as_ref(), mapping, &self.1).await
    }

    /// Several indexes' records, read together, each answer yielded as
    /// soon as it is decided (`Records::detachments`); a sink that keeps no
    /// records answers each with nothing kept.
    pub(super) fn detachments(
        &self,
        mappings: Vec<IndexMapping>,
    ) -> futures::stream::BoxStream<'_, (usize, sink::Result<Detachment>)> {
        use futures::StreamExt;
        match self.0.records() {
            Some(records) => records.detachments(mappings, self.1.stamp()),
            None => {
                futures::stream::iter((0..mappings.len()).map(|at| (at, Ok(Detachment::default()))))
                    .boxed()
            }
        }
    }

    pub(super) async fn record_walked(&self, index: &IndexName, mark: &str) -> sink::Result<()> {
        self.0.record_walked(index, mark).await
    }

    pub(super) async fn forget_walked(&self, index: &IndexName) -> sink::Result<()> {
        self.0.forget_walked(index).await
    }
}

/// The gaps kept with `mapping`'s marker as `decide` says, stamped, and
/// known as written (or as maybe written, by a failed call).
async fn write_gaps(
    sink: &dyn Sink,
    known: &KnownRecords,
    mapping: &IndexMapping,
    decide: &DecideGaps<'_>,
) -> sink::Result<Vec<Gap>> {
    let decided = std::sync::Mutex::new(None);
    let deciding = |kept: &[Gap]| {
        let new = decide(kept);
        *decided
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = new.clone();
        new
    };
    // A sink that keeps no records keeps no gaps: told so like any write
    // that returned none (the review of the closing round, m-b).
    let gaps = match sink.records() {
        Some(records) => {
            records
                .record_gaps(mapping, &deciding, &known.stamp())
                .await
        }
        None => Ok(Vec::new()),
    };
    match &gaps {
        Ok(gaps) => known.wrote_gaps(&mapping.index, gaps, true),
        Err(_) => {
            let decided = decided
                .into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            known.wrote_gaps(&mapping.index, &decided.unwrap_or_default(), false);
        }
    }
    gaps
}

/// Why a gated write was not sent: this process may not erase or loosen a
/// record now (the review of round 10, m-2: each reason told apart).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotHeld {
    /// It holds no slot.
    Slot,
    /// It holds the slot, but the records it read under an earlier stream
    /// could not be read again: why.
    Unread(String),
    /// Read again, the records show another process's change: the
    /// deployment stops.
    Changed,
}

impl NotHeld {
    /// Why a write was refused, for a line that isn't the operator's ask:
    /// what holds it back, not what to do.
    pub(crate) fn reason(&self) -> String {
        match self {
            Self::Slot => "this process holds no slot".to_owned(),
            Self::Unread(why) => format!("its records could not be read again: {why}"),
            Self::Changed => "another process changed its records".to_owned(),
        }
    }
}

impl std::fmt::Display for NotHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Slot => f.write_str(
                "this process doesn't hold the slot (its stream ended or its opening failed), so \
                 the record may be another process's; ask again once it holds the slot",
            ),
            Self::Unread(why) => write!(
                f,
                "the records, read under an earlier stream, could not be read again before the \
                 write ({why}); ask again"
            ),
            Self::Changed => f.write_str(
                "another process changed the records: the deployment stops, and its next start \
                 decides from them",
            ),
        }
    }
}

/// The sink's requests that may erase or loosen a record, each checked
/// against the slot immediately before it is sent.
#[derive(Clone, Copy)]
pub(super) struct Erasing<'a> {
    sink: &'a dyn Sink,
    rereads: &'a Rereads,
    known: &'a KnownRecords,
    mappings: &'a [IndexMapping],
}

impl std::fmt::Debug for Erasing<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Erasing").finish_non_exhaustive()
    }
}

/// `mapping`'s records as `sink` keeps them, a put-back stamped by `known`:
/// nothing kept for a sink that keeps none.
async fn read(
    sink: &dyn Sink,
    mapping: &IndexMapping,
    known: &KnownRecords,
) -> sink::Result<Detachment> {
    match sink.records() {
        Some(records) => records.detachment(mapping, &known.stamp()).await,
        None => Ok(Detachment::default()),
    }
}

impl Erasing<'_> {
    /// Whether a write that loosens `index`'s records may go out now: the
    /// slot held, and the records read under the opening held now. A
    /// reattach asks it before its first write, so one refused writes
    /// nothing (#499); each of its writes is still checked again before it
    /// is sent.
    pub(super) async fn may_loosen(&self, index: &IndexName) -> Result<(), NotHeld> {
        self.held_fresh(index).await
    }

    /// The gaps kept with the marker as `decide` says, stamped: a
    /// reattach's new gap (#499), the attach's end and a read's settle of an
    /// end (the review of #503, M1). Each loosens what a fence refuses, and
    /// another process holding the slot judges the marker by its gaps, so
    /// every gap write is gated. A failed write may have landed the list it
    /// was deciding.
    pub(super) async fn record_gaps(
        &self,
        mapping: &IndexMapping,
        decide: &DecideGaps<'_>,
    ) -> Result<sink::Result<Vec<Gap>>, NotHeld> {
        self.held_fresh(&mapping.index).await?;
        Ok(write_gaps(self.sink, self.known, mapping, decide).await)
    }

    /// Forget the record read at `version`, stamped `stamp`: nothing to
    /// forget for a sink that keeps no records.
    async fn forget(
        &self,
        mapping: &IndexMapping,
        version: &RecordVersion,
        stamp: &Stamp,
    ) -> sink::Result<()> {
        match self.sink.records() {
            Some(records) => records.forget_detachment(mapping, version, stamp).await,
            None => Ok(()),
        }
    }

    /// The reindex, its marker stamped where the sink keeps records.
    async fn reindex_stamped(&self, mapping: &IndexMapping) -> sink::Result<()> {
        match self.sink.records() {
            Some(records) => records.reindex_as(mapping, &self.known.stamp()).await,
            None => self.sink.reindex(mapping).await,
        }
    }

    /// `result`, of an own write of `mapping`'s record stamped `stamp`, read
    /// back while the slot is still held. A failed call counts as landed
    /// exactly when the record read back carries `stamp` (no other process
    /// writes it): `Ok` with what `landed` reads off it, so the caller goes
    /// on as after a success (the review of the cut, B-2; of round 10,
    /// S-2).
    async fn settled<T>(
        &self,
        mapping: &IndexMapping,
        stamp: &Stamp,
        result: sink::Result<T>,
        landed: impl FnOnce(&Detachment) -> Option<T>,
    ) -> sink::Result<T> {
        let found = self.read_back(mapping).await;
        match (result, found) {
            (Err(error), Some(found)) if found.record_stamp.as_ref() == Some(stamp) => {
                match landed(&found) {
                    Some(value) => {
                        tracing::warn!(index = %mapping.index, %error, "the call failed, yet its write landed (its own stamp read back while this process holds the slot): taken as done");
                        Ok(value)
                    }
                    None => Err(error),
                }
            }
            (result, _) => result,
        }
    }

    /// Right after an own write, the records read back while the slot is
    /// still held. No other process writes while this one holds the slot,
    /// so what the read finds is adopted: it learns the record's version
    /// and stamp. A stream that ended meanwhile, or a failed read, leaves
    /// what was known; the next read judges by the stamps (a call in flight
    /// as the stream ends: #490). The records read, when held throughout.
    async fn read_back(&self, mapping: &IndexMapping) -> Option<Detachment> {
        let at = self.rereads.read_begins();
        self.held().ok()?;
        let found = read(self.sink, mapping, self.known).await.ok()?;
        let held_throughout = self.rereads.held_or_alone() && self.rereads.read_begins() == at;
        if !held_throughout {
            return None;
        }
        let _ = self.known.judge(&mapping.index, &found, at, true);
        Some(found)
    }

    fn held(&self) -> Result<(), NotHeld> {
        if self.rereads.may_erase_records() {
            Ok(())
        } else {
            Err(NotHeld::Slot)
        }
    }

    /// [`held`](Self::held), and `index`'s records read under the opening
    /// held now (or, before any opening, at all): a write that may erase a
    /// record stands on records no other process changed since they were
    /// read (the review of the cut). Records read under an earlier stream
    /// are read again here first: the same, the decision made on them still
    /// stands; changed by another process, nothing is written, and the
    /// engine's next read finds the change and stops.
    async fn held_fresh(&self, index: &IndexName) -> Result<(), NotHeld> {
        self.held()?;
        let now = self.rereads.read_begins();
        let fresh = match self.known.learnt_at(index) {
            Some(at) => at == now,
            // Nothing read yet: read first, so no write goes out with
            // nothing known of what it writes over (the review of round 11,
            // m-3).
            None => false,
        };
        if fresh {
            return Ok(());
        }
        let mapping = self
            .mappings
            .iter()
            .find(|mapping| &mapping.index == index)
            .ok_or(NotHeld::Unread(format!("{index} names no mapping")))?;
        let found = read(self.sink, mapping, self.known)
            .await
            .map_err(|error| NotHeld::Unread(error.to_string()))?;
        if !(self.rereads.held_or_alone() && self.rereads.read_begins() == now) {
            return Err(NotHeld::Slot);
        }
        match self.known.judge(index, &found, now, false) {
            Change::Same => self.held(),
            Change::Foreign(what) => {
                tracing::error!(%index, %what, "another flusso process changed the index's detach record or seed marker while this one didn't hold the slot: stopping the deployment; no change of this index confirmed past what they cover");
                Err(NotHeld::Changed)
            }
        }
    }

    /// Seed `index`: its marker is written whole, erasing any gap; a
    /// finished rebuild's record is forgotten best effort. Read back while
    /// held, a record the forget left is forgotten again here, as a staging
    /// would (the review of the cut, B-1).
    pub(super) async fn mark_seeded(&self, index: &IndexName) -> Result<sink::Result<()>, NotHeld> {
        self.held_fresh(index).await?;
        let seeded = match self.sink.records() {
            Some(records) => records.mark_seeded_as(index, &self.known.stamp()).await,
            None => self.sink.mark_seeded(index).await,
        };
        let Some(mapping) = self.mappings.iter().find(|mapping| &mapping.index == index) else {
            return Ok(seeded);
        };
        if let Some(found) = self.read_back(mapping).await
            && seeded.is_ok()
            && let (
                Some(DetachRecord::Rebuilding { .. } | DetachRecord::Detached { .. }),
                Some(MarkerAt::Newer { seeded: true }),
                Some(version),
            ) = (&found.record, found.marker, &found.version)
        {
            tracing::warn!(%index, "the seed left the finished rebuild's detach record (its forget failed); forgetting it now");
            let _ = self.forget_finished(mapping, version).await;
        }
        Ok(seeded)
    }

    /// Forget the detach record read at `version`: a tombstone, stamped.
    pub(super) async fn forget_detachment(
        &self,
        mapping: &IndexMapping,
        version: &RecordVersion,
    ) -> Result<sink::Result<()>, NotHeld> {
        self.held_fresh(&mapping.index).await?;
        let stamp = self.known.stamp();
        let forgotten = self.forget(mapping, version, &stamp).await;
        Ok(self.settled(mapping, &stamp, forgotten, |_| Some(())).await)
    }

    /// Forget the record of a rebuild a newer seeded generation finished.
    /// Ungated: the record is obsolete, and the tombstone is conditional on
    /// the version read, so any write since fails it.
    pub(super) async fn forget_finished(
        &self,
        mapping: &IndexMapping,
        version: &RecordVersion,
    ) -> sink::Result<()> {
        let stamp = self.known.stamp();
        let forgotten = self.forget(mapping, version, &stamp).await;
        self.settled(mapping, &stamp, forgotten, |_| Some(())).await
    }

    /// Move `mapping`'s index to a new generation; its marker is written
    /// whole, stamped, for the ensure that follows to create its generation.
    pub(super) async fn reindex(
        &self,
        mapping: &IndexMapping,
    ) -> Result<sink::Result<()>, NotHeld> {
        self.held_fresh(&mapping.index).await?;
        Ok(self.reindex_stamped(mapping).await)
    }

    /// [`reindex`](Self::reindex) at a `Fresh` source's staging, ungated by
    /// necessity: it runs before `prepare` creates the slot (#120), so no
    /// slot exists for anyone to hold.
    pub(super) async fn reindex_at_a_fresh_start(
        &self,
        mapping: &IndexMapping,
    ) -> sink::Result<()> {
        self.reindex_stamped(mapping).await
    }

    /// [`Sink::start_empty`] at a `Fresh` source's staging, ungated as
    /// [`reindex_at_a_fresh_start`](Self::reindex_at_a_fresh_start) is: no
    /// slot exists yet for anyone to hold. The marker it moves is stamped
    /// where the sink keeps records.
    pub(super) async fn start_empty_at_a_fresh_start(
        &self,
        mapping: &IndexMapping,
    ) -> sink::Result<bool> {
        match self.sink.records() {
            Some(records) => records.start_empty_as(mapping, &self.known.stamp()).await,
            None => self.sink.start_empty(mapping).await,
        }
    }

    /// Begin a rebuild: other generations deleted, the marker moved, the
    /// record rewritten into `rebuilding`.
    pub(super) async fn begin_rebuild(
        &self,
        mapping: &IndexMapping,
    ) -> Result<sink::Result<u64>, NotHeld> {
        self.held_fresh(&mapping.index).await?;
        let stamp = self.known.stamp();
        let begun = match self.sink.records() {
            Some(records) => records.begin_rebuild(mapping, &stamp).await,
            None => Err(sink::SinkError::Write(format!(
                "{} keeps no detach records to rebuild from",
                mapping.index
            ))),
        };
        Ok(self
            .settled(mapping, &stamp, begun, |found| found.attempts)
            .await)
    }

    /// Put a rebuild back to detached: every generation but the serving one
    /// deleted, the walk checkpoint with it, the marker and the record
    /// rewritten. Gated: what it deletes may be the rebuild another process
    /// holding the slot is walking (the sixth re-check, S-2).
    pub(super) async fn demote(
        &self,
        mapping: &IndexMapping,
        live_only: bool,
    ) -> Result<sink::Result<()>, NotHeld> {
        self.held_fresh(&mapping.index).await?;
        let stamp = self.known.stamp();
        let demoted = match self.sink.records() {
            Some(records) => records.demote(mapping, live_only, &stamp).await,
            None => Ok(()),
        };
        Ok(self.settled(mapping, &stamp, demoted, |_| Some(())).await)
    }

    /// Detach `mapping`'s index: the marker moved, the record written, every
    /// generation but the serving one deleted. Gated as
    /// [`demote`](Self::demote) is.
    pub(super) async fn detach(
        &self,
        mapping: &IndexMapping,
        detach: &Detach,
    ) -> Result<sink::Result<Recorded>, NotHeld> {
        self.held_fresh(&mapping.index).await?;
        let stamp = self.known.stamp();
        let recorded = match self.sink.records() {
            Some(records) => {
                records
                    .detach(mapping, &detach.clone().stamp(stamp.clone()))
                    .await
            }
            None => Ok(Recorded::NotKept),
        };
        let recorded = match recorded {
            // The sink keeps no records: nothing was written.
            Ok(Recorded::NotKept) => Ok(Recorded::NotKept),
            recorded => {
                self.settled(mapping, &stamp, recorded, |_| Some(Recorded::Kept))
                    .await
            }
        };
        Ok(recorded)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;

    use super::*;

    /// Held every read answers with, and every gated write sent.
    #[derive(Debug, Default)]
    struct Held {
        found: Mutex<Detachment>,
        sent: Mutex<Vec<&'static str>>,
        /// Reads of the records fail.
        unreadable: Mutex<bool>,
        /// The next detach fails before it writes anything.
        detach_fails: Mutex<bool>,
        /// Reads answered before every read fails (`None`: no limit).
        reads_left: Mutex<Option<usize>>,
        /// Every read and gated write, in order.
        log: Mutex<Vec<&'static str>>,
    }

    impl Held {
        fn sent(&self, request: &'static str) {
            self.log.lock().unwrap().push(request);
            self.sent.lock().unwrap().push(request);
        }
    }

    #[async_trait]
    impl Sink for Held {
        async fn write(&self, _: &[Envelope], _: bool) -> sink::Result<WriteReport> {
            Ok(WriteReport::clean())
        }

        async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
            Ok(true)
        }

        fn records(&self) -> Option<&dyn sink::Records> {
            Some(self)
        }
    }

    #[async_trait]
    impl sink::Records for Held {
        async fn ensure_index_as(
            &self,
            mapping: &IndexMapping,
            _: &sink::Stamp,
        ) -> sink::Result<sink::Ensured> {
            sink::Sink::ensure_index(self, mapping).await
        }

        async fn detachment(&self, _: &IndexMapping, _: &Stamp) -> sink::Result<Detachment> {
            self.log.lock().unwrap().push("read");
            let mut left = self.reads_left.lock().unwrap();
            if *self.unreadable.lock().unwrap() || *left == Some(0) {
                return Err(sink::SinkError::Write(
                    "the meta index timed out".to_owned(),
                ));
            }
            if let Some(left) = left.as_mut() {
                *left -= 1;
            }
            Ok(self.found.lock().unwrap().clone())
        }

        async fn detach(&self, _: &IndexMapping, _: &Detach) -> sink::Result<Recorded> {
            self.sent("detach");
            if std::mem::take(&mut *self.detach_fails.lock().unwrap()) {
                return Err(sink::SinkError::Write("the detach timed out".to_owned()));
            }
            Ok(Recorded::Kept)
        }

        async fn forget_detachment(
            &self,
            _: &IndexMapping,
            _: &RecordVersion,
            _: &Stamp,
        ) -> sink::Result<()> {
            self.sent("forget_detachment");
            Ok(())
        }

        async fn record_gaps(
            &self,
            _: &IndexMapping,
            _: &sink::DecideGaps<'_>,
            _: &sink::Stamp,
        ) -> sink::Result<Vec<sink::Gap>> {
            self.sent("record_gaps");
            Ok(Vec::new())
        }

        async fn begin_rebuild(&self, _: &IndexMapping, _: &Stamp) -> sink::Result<u64> {
            self.sent("begin_rebuild");
            Ok(1)
        }

        async fn demote(&self, _: &IndexMapping, _: bool, _: &Stamp) -> sink::Result<()> {
            self.sent("demote");
            Ok(())
        }

        async fn mark_seeded_as(&self, _: &IndexName, _: &Stamp) -> sink::Result<()> {
            self.sent("mark_seeded");
            Ok(())
        }

        async fn start_empty_as(&self, _: &IndexMapping, _: &Stamp) -> sink::Result<bool> {
            self.sent("start_empty");
            Ok(false)
        }

        async fn reindex_as(&self, _: &IndexMapping, _: &Stamp) -> sink::Result<()> {
            self.sent("reindex");
            Ok(())
        }
    }

    fn mapping() -> IndexMapping {
        IndexMapping {
            index: IndexName::try_new("users").unwrap(),
            hash: kernel::ContentHash::new(1),
            fields: Vec::new(),
        }
    }

    fn detached(by: &str, version: &str) -> Detachment {
        let mut found = Detachment::recorded(
            DetachRecord::Detached { live_only: true },
            Some(MarkerAt::Serving { seeded: true }),
            Some(RecordVersion::new(version)),
        );
        found.record_stamp = Some(Stamp::new(by, 1));
        found
    }

    const GATED: [&str; 7] = [
        "mark_seeded",
        "forget_detachment",
        "reindex",
        "begin_rebuild",
        "demote",
        "detach",
        "record_gaps",
    ];

    /// Send `request` through `erasing`: the gate's refusal, if any.
    async fn send(
        erasing: Erasing<'_>,
        request: &str,
        mapping: &IndexMapping,
    ) -> Result<(), NotHeld> {
        let version = RecordVersion::new("1:1");
        match request {
            "mark_seeded" => erasing.mark_seeded(&mapping.index).await.map(drop),
            "forget_detachment" => erasing.forget_detachment(mapping, &version).await.map(drop),
            "reindex" => erasing.reindex(mapping).await.map(drop),
            "begin_rebuild" => erasing.begin_rebuild(mapping).await.map(drop),
            "demote" => erasing.demote(mapping, true).await.map(drop),
            "record_gaps" => erasing
                .record_gaps(mapping, &|kept: &[Gap]| Some(kept.to_vec()))
                .await
                .map(drop),
            _ => erasing
                .detach(mapping, &Detach::new("asked"))
                .await
                .map(drop),
        }
    }

    /// The review of round 10, S-4: every gated write stands on records read
    /// under the opening held now. Read under an earlier stream, they are
    /// read again first: changed by another process, nothing is sent and the
    /// change is the deployment's stop; unchanged, the write goes out.
    #[tokio::test]
    async fn every_gated_write_reads_records_from_an_earlier_stream_first() {
        for changed in [true, false] {
            for request in GATED {
                let sink = Arc::new(Held::default());
                *sink.found.lock().unwrap() = detached("another process", "1:1");
                let known = Arc::new(KnownRecords::default());
                let plain = Plain::new(Arc::clone(&sink) as Arc<dyn Sink>, Arc::clone(&known));
                let rereads = Rereads::default();
                rereads.will_open();
                rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();
                let mapping = mapping();
                let at = rereads.read_begins();
                let found = plain.detachment(&mapping).await.unwrap();
                known.judge(&mapping.index, &found, at, true);

                rereads.closed();
                if changed {
                    *sink.found.lock().unwrap() = detached("yet another process", "2:1");
                }
                rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();

                let mappings = std::slice::from_ref(&mapping);
                let let_out = send(plain.erasing(&rereads, mappings), request, &mapping)
                    .await
                    .is_ok();
                let sent = sink.sent.lock().unwrap().clone();
                if changed {
                    assert!(!let_out && sent.is_empty(), "{request}: sent {sent:?}");
                    assert!(known.foreign().is_some(), "{request}: no stop");
                } else {
                    assert!(let_out && sent == [request], "{request}: sent {sent:?}");
                    assert!(known.foreign().is_none(), "{request}");
                }
            }
        }
    }

    /// The review of round 10, m-2: a gated write refused because the
    /// records could not be read again says so, not that the slot isn't
    /// held; with no slot held it says that; another's change says the
    /// deployment stops.
    #[tokio::test]
    async fn a_refused_gated_write_names_why() {
        for request in GATED {
            let mapping = mapping();
            let sink = Arc::new(Held::default());
            *sink.found.lock().unwrap() = detached("another process", "1:1");
            let known = Arc::new(KnownRecords::default());
            let plain = Plain::new(Arc::clone(&sink) as Arc<dyn Sink>, Arc::clone(&known));
            let rereads = Rereads::default();
            rereads.will_open();
            rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();
            let at = rereads.read_begins();
            let found = plain.detachment(&mapping).await.unwrap();
            known.judge(&mapping.index, &found, at, true);
            rereads.closed();
            let mappings = std::slice::from_ref(&mapping);
            let refused = send(plain.erasing(&rereads, mappings), request, &mapping).await;
            assert_eq!(refused.as_ref().err(), Some(&NotHeld::Slot), "{request}");
            assert!(
                refused
                    .unwrap_err()
                    .to_string()
                    .contains("doesn't hold the slot"),
                "{request}"
            );

            rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();
            *sink.unreadable.lock().unwrap() = true;
            let refused = send(plain.erasing(&rereads, mappings), request, &mapping).await;
            let Err(NotHeld::Unread(why)) = &refused else {
                panic!("{request}: {refused:?}");
            };
            assert!(why.contains("timed out"), "{request}: {why}");
            assert!(
                !refused.unwrap_err().to_string().contains("slot"),
                "{request}"
            );

            *sink.unreadable.lock().unwrap() = false;
            *sink.found.lock().unwrap() = detached("yet another process", "2:1");
            let refused = send(plain.erasing(&rereads, mappings), request, &mapping).await;
            assert_eq!(refused.err(), Some(NotHeld::Changed), "{request}");
            assert!(sink.sent.lock().unwrap().is_empty(), "{request}");
        }
    }

    /// A sink that keeps records, whose unstamped `ensure_index` would write
    /// its marker unstamped: the engine must never call it on such a sink.
    #[derive(Debug, Default)]
    struct Unstamped {
        found: Mutex<Detachment>,
    }

    #[async_trait]
    impl Sink for Unstamped {
        async fn write(&self, _: &[Envelope], _: bool) -> sink::Result<WriteReport> {
            Ok(WriteReport::clean())
        }

        async fn is_seeded(&self, _: &IndexName) -> sink::Result<bool> {
            Ok(true)
        }

        async fn ensure_index(&self, _: &IndexMapping) -> sink::Result<Ensured> {
            self.found.lock().unwrap().marker_stamp = None;
            Ok(Ensured::default())
        }

        async fn start_empty(&self, _: &IndexMapping) -> sink::Result<bool> {
            self.found.lock().unwrap().marker_stamp = None;
            Ok(true)
        }

        fn records(&self) -> Option<&dyn sink::Records> {
            Some(self)
        }
    }

    #[async_trait]
    impl sink::Records for Unstamped {
        async fn ensure_index_as(&self, _: &IndexMapping, stamp: &Stamp) -> sink::Result<Ensured> {
            self.found.lock().unwrap().marker_stamp = Some(stamp.clone());
            Ok(Ensured::default())
        }

        async fn detachment(&self, _: &IndexMapping, _: &Stamp) -> sink::Result<Detachment> {
            Ok(self.found.lock().unwrap().clone())
        }

        async fn detach(&self, _: &IndexMapping, _: &Detach) -> sink::Result<Recorded> {
            Ok(Recorded::NotKept)
        }

        async fn forget_detachment(
            &self,
            _: &IndexMapping,
            _: &RecordVersion,
            _: &Stamp,
        ) -> sink::Result<()> {
            Ok(())
        }

        async fn begin_rebuild(&self, _: &IndexMapping, _: &Stamp) -> sink::Result<u64> {
            Ok(1)
        }

        async fn record_gaps(
            &self,
            _: &IndexMapping,
            _: &DecideGaps<'_>,
            _: &Stamp,
        ) -> sink::Result<Vec<Gap>> {
            Ok(Vec::new())
        }

        async fn demote(&self, _: &IndexMapping, _: bool, _: &Stamp) -> sink::Result<()> {
            Ok(())
        }

        async fn mark_seeded_as(&self, _: &IndexName, _: &Stamp) -> sink::Result<()> {
            Ok(())
        }

        async fn reindex_as(&self, _: &IndexMapping, _: &Stamp) -> sink::Result<()> {
            Ok(())
        }

        async fn start_empty_as(&self, _: &IndexMapping, stamp: &Stamp) -> sink::Result<bool> {
            self.found.lock().unwrap().marker_stamp = Some(stamp.clone());
            Ok(true)
        }
    }

    /// The review of round 11, m-2: a sink that keeps records has every
    /// marker write stamped. The engine writes through [`sink::Records`]
    /// alone on such a sink, which has no unstamped `ensure_index_as`, so
    /// its own marker write is read back as its own at a later opening.
    #[tokio::test]
    async fn a_record_keeping_sink_has_its_marker_writes_stamped() {
        let sink = Arc::new(Unstamped::default());
        sink.found.lock().unwrap().marker_stamp = Some(Stamp::new("an earlier start", 4));
        let known = Arc::new(KnownRecords::default());
        let plain = Plain::new(Arc::clone(&sink) as Arc<dyn Sink>, Arc::clone(&known));
        let rereads = Rereads::default();
        rereads.will_open();
        rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();
        let mapping = mapping();
        let at = rereads.read_begins();
        let found = plain.detachment(&mapping).await.unwrap();
        assert_eq!(known.judge(&mapping.index, &found, at, true), Change::Same);
        plain.ensure_index(&mapping).await.unwrap();
        rereads.closed();
        rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();
        let at = rereads.read_begins();
        let found = plain.detachment(&mapping).await.unwrap();
        assert_eq!(
            known.judge(&mapping.index, &found, at, false),
            Change::Same,
            "this process's own unstamped marker write is taken for another process's"
        );
        // The marker `start_empty` moves is stamped the same way.
        let mappings = std::slice::from_ref(&mapping);
        assert!(
            plain
                .erasing(&rereads, mappings)
                .start_empty_at_a_fresh_start(&mapping)
                .await
                .unwrap()
        );
        rereads.closed();
        rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();
        let at = rereads.read_begins();
        let found = plain.detachment(&mapping).await.unwrap();
        assert_eq!(
            known.judge(&mapping.index, &found, at, false),
            Change::Same,
            "this process's own marker move to an empty target is taken for another process's"
        );
    }

    /// The review of round 11, m-3: a gated write with nothing read of its
    /// index yet reads the records first, so this process always knows what
    /// it wrote over. Its write failing before it landed, with its read back
    /// lost, never stops one process: the next read finds the records as the
    /// first read found them.
    #[tokio::test]
    async fn a_gated_write_with_nothing_read_reads_first_and_never_stops_one_process() {
        let mapping = mapping();
        let sink = Arc::new(Held::default());
        *sink.found.lock().unwrap() = detached("an earlier start", "1:1");
        *sink.detach_fails.lock().unwrap() = true;
        let known = Arc::new(KnownRecords::default());
        let plain = Plain::new(Arc::clone(&sink) as Arc<dyn Sink>, Arc::clone(&known));
        // Before any opening, on its own: the one place a gated write could
        // go out with nothing read. One read answers; the read back fails.
        let rereads = Rereads::default();
        *sink.reads_left.lock().unwrap() = Some(1);
        sink.log.lock().unwrap().clear();
        let mappings = std::slice::from_ref(&mapping);
        let detached_now = plain
            .erasing(&rereads, mappings)
            .detach(&mapping, &Detach::new("asked"))
            .await;
        assert!(matches!(detached_now, Ok(Err(_))), "{detached_now:?}");
        assert_eq!(
            *sink.log.lock().unwrap(),
            ["read", "detach", "read"],
            "read before the write"
        );
        *sink.reads_left.lock().unwrap() = None;
        rereads.will_open();
        rereads.open(async { Ok::<(), ()>(()) }).await.unwrap();
        let at = rereads.read_begins();
        let found = plain.detachment(&mapping).await.unwrap();
        assert_eq!(known.judge(&mapping.index, &found, at, false), Change::Same);
    }
}
