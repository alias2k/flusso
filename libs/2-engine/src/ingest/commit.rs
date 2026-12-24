//! Granting builds and publishing them: live batches to every lane, snapshot
//! batches to the lanes that asked, each in the order it was granted
//! (see [`Builds`]).
//!
//! The loop calls [`grant`](IngestEngine::grant) whenever a batch may have
//! become ready or a slot free: after buffering live changes, after the
//! snapshot took keys or finished its walk, after a build landed. It grants
//! what the gate allows and publishes every slot that is ready, in order.
//!
//! The reader marks each run's documents pending on their indexes in the
//! [`Progress`](crate::Progress) before handing the run over; the live batch
//! is the runs a grant may join ([`Runs::candidate`]), offered only while
//! none of its documents is in a running build (ADR 0012 stage 8a, R3–R4). A
//! grant takes, from each index the budget admits, the documents marked
//! through the batch's last change into one build; until each lane registers
//! its item (or is told it was skipped), that build holds the lane's
//! confirmation and fences before its oldest change.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::task::Poll;

use chrono::Utc;
use futures::future::try_join_all;
use kernel::{Envelope, IndexName, Position, SinkName};
use source::document::{BuildFailure, Document, DocumentId};
use stream::{Batch, Hold, ItemKey, LaneItem, LaneKey, Producer, Substitute};
use tokio::time::Instant;

use super::builds::{Builds, Built, Grant, Job, LiveCandidate};
use super::confirm::CONFIRM_TICK;
use super::live::{Candidate, Runs};
use super::snapshot::Snapshot;
use super::{IngestEngine, Lanes, document_id};
use crate::error::{EngineError, Result};
use crate::observer::{BuildStats, Stage, StageTiming, Wake, Work};
use crate::policy::FailurePolicy;
use crate::progress::{Holds, Step, Token};

impl IngestEngine {
    /// Grant every batch the gate allows and publish every slot that is
    /// ready, until neither moves.
    pub(super) async fn grant(
        &self,
        runs: &mut Runs,
        snapshot: &mut Option<Snapshot>,
        builds: &mut Builds,
        lanes: &Lanes,
    ) -> Result<()> {
        loop {
            if let Some(active) = snapshot.as_mut()
                && active.done
                && active.batch.count == 0
            {
                self.report_page(active);
                if let Some(finished) = snapshot.take() {
                    builds.complete(finished);
                }
            }
            // The live batch is every index's documents waiting through the
            // candidate's last change, offered only once none of them is in
            // a running build: `main`'s admission, checked before a permit is
            // taken. Its estimate counts distinct documents.
            // Beside a running live build only a full batch may start, so a
            // hand-over that can't fill one costs no walk.
            let folding = builds.folding();
            let candidate = if folding {
                self.backlog(runs, builds)
            } else if builds.live_running() {
                runs.full_candidate()
                    .or_else(|| self.full_leftover(runs, builds))
            } else {
                runs.candidate(true)
            };
            let first = candidate.is_some() && !folding && self.reaches_root_change(runs, builds);
            let live = candidate.and_then(|candidate| {
                Some(LiveCandidate {
                    live: candidate,
                    documents: self.waiting(builds, candidate.position)?,
                    full: candidate.full,
                    first,
                })
            });
            let backfill = snapshot
                .as_ref()
                .filter(|active| active.batch.count > 0 && (active.batch.is_full() || active.done))
                .map(|active| active.batch.ids.as_slice());
            if let Some(active) = snapshot.as_ref().filter(|_| builds.several()) {
                builds.rank_backfill(active.left().unwrap_or(super::gate::UNRANKED));
            }
            if self.stop.is_requested() {
                builds.drop_rebuilds();
            }
            match builds.choose(live, backfill) {
                Some(Grant::Live(candidate, admitted)) => {
                    self.start_live(runs, builds, candidate, &admitted).await;
                }
                Some(Grant::Backfill) => {
                    if let Some(active) = snapshot.as_mut() {
                        self.start_backfill(active, builds).await;
                    }
                }
                // A parked lane's fresh build: one item, which its lane waits
                // on (stage 9, F3).
                Some(Grant::Rebuild(ids, rebuild)) => {
                    builds
                        .start(&self.documents, ids, Job::Rebuild(rebuild), &|built| {
                            self.halts(built)
                        })
                        .await;
                }
                None => {
                    let published = self.publish_ready(builds, lanes, Some(&mut *runs)).await?;
                    // The walk in progress failed: the failure keeps its
                    // requests, and no more of it is granted.
                    if let Some(failure) = builds.walk_failure_mut()
                        && let Some(active) = snapshot
                            .take_if(|active| Arc::ptr_eq(&active.reached, &failure.reached))
                    {
                        failure.requests.extend(active.into_requests());
                    }
                    if !published {
                        return Ok(());
                    }
                }
            }
        }
    }

    /// Record a spawned build that finished, then grant and publish what
    /// that allows.
    pub(super) async fn landed(
        &self,
        landed: Option<(u64, Option<super::builds::Output>)>,
        runs: &mut Runs,
        snapshot: &mut Option<Snapshot>,
        builds: &mut Builds,
        lanes: &Lanes,
    ) -> Result<()> {
        if let Some((seq, output)) = landed {
            builds.land(seq, output, &|built| self.halts(built));
        }
        self.grant(runs, snapshot, builds, lanes).await
    }

    /// The end of a run, once the reader ended: grant every run it handed
    /// over, in `main`'s batches, once their documents are free, finish
    /// every build, and publish everything in order. A snapshot batch not
    /// yet granted is not built.
    pub(super) async fn settle(
        &self,
        runs: &mut Runs,
        builds: &mut Builds,
        lanes: &Lanes,
    ) -> Result<()> {
        builds.woke(Wake::Settle);
        loop {
            self.publish_ready(builds, lanes, None).await?;
            let live = if builds.folding() {
                builds
                    .index()
                    .and_then(|index| self.progress.newest_waiting(index))
                    .map(|position| runs.backlog(position, true))
            } else {
                runs.candidate(false)
            };
            let documents = live.and_then(|candidate| self.waiting(builds, candidate.position));
            match &documents {
                Some(documents) => {
                    if let (Some(candidate), Some(admitted)) =
                        (live, builds.can_take_last(documents))
                    {
                        self.start_live(runs, builds, candidate, &admitted).await;
                        continue;
                    }
                }
                // Nothing this pass could ask for: no place in a line, or a
                // turn would wake it to ask for nothing, again and again.
                None => builds.leave_lines(),
            }
            if builds.running() == 0 {
                // Nothing builds: what holds the last batch back is the
                // budget, which the sinks' acknowledgements free.
                match (live.is_some(), builds.refused(), self.budget.as_deref()) {
                    (true, Some(_), Some(budget)) => {
                        // The release wakes this, or its turn at the gate
                        // (a waiter that can't ask holds a freed permit
                        // back); the timeout is a backstop should either go
                        // unheard.
                        let since = builds.refused_since();
                        let turn = turn_or_never(builds);
                        let _ = tokio::time::timeout(CONFIRM_TICK, async {
                            tokio::select! {
                                () = budget.released_since(since) => {}
                                () = turn => {}
                            }
                        })
                        .await;
                        continue;
                    }
                    // Another builder holds the permits: its turn comes when
                    // one is freed (G9′). The tick is a backstop should a
                    // change of the gate ever go unheard.
                    (true, _, _) if builds.in_line() => {
                        let _ = tokio::time::timeout(CONFIRM_TICK, builds.turn()).await;
                        continue;
                    }
                    _ => return Ok(()),
                }
            }
            // Its turn at the gate is heard while a build runs: a waiter
            // that doesn't ask would hold a freed permit back from every
            // other builder until this build lands (G9′).
            let turn = turn_or_never(builds);
            tokio::select! {
                landed = builds.next() => match landed {
                    Some((seq, output)) => builds.land(seq, output, &|built| self.halts(built)),
                    None => return Ok(()),
                },
                () = turn => {}
            }
        }
    }

    /// Each index's documents waiting through `through` (the builder's own
    /// index alone), oldest waiting first, or `None` while a running build
    /// holds one of them: a take now would leave it behind, so the live
    /// batch waits, as `main`'s did.
    ///
    /// A builder of one index takes at most `max_changes` of them (O2), so
    /// that is what its grant counts and reserves.
    fn waiting(&self, builds: &Builds, through: Position) -> Option<Vec<(IndexName, usize)>> {
        let held = |index: &IndexName, found: &mut dyn FnMut(&source::RowKey) -> bool| {
            builds.held_by_backfill(index, found)
        };
        let held: Option<Holds<'_>> = builds.backfill_holds_some().then_some(&held);
        self.progress
            .waiting_of(builds.index(), through, held, self.most(builds))
    }

    /// The most documents one of `builds`' takes may take: `max_changes` for
    /// a builder of one index (O2), all for a lone `Builds` of every index.
    fn most(&self, builds: &Builds) -> usize {
        if builds.index().is_some() {
            self.batch.max_changes
        } else {
            usize::MAX
        }
    }

    /// Whether a document of the builder's index still waits at or before
    /// the newest change of its own root table handed over (G4′). Takes are
    /// oldest first, so those are the documents a build must take to reach
    /// the root row's own; what waits past that change goes in line order.
    fn reaches_root_change(&self, runs: &mut Runs, builds: &Builds) -> bool {
        let Some(read) = runs.own() else {
            return false;
        };
        let reaches = builds
            .index()
            .is_some_and(|index| self.progress.waits_at_or_before(index, read));
        if !reaches {
            runs.passed_own();
        }
        reaches
    }

    /// What the last grant's cap left waiting, as a full candidate while
    /// `max_changes` or more of its documents are left (F2): its parts
    /// build beside one another, up to `builds`. `None` with no leftover,
    /// for a builder of every index (it takes all), or while fewer wait.
    fn full_leftover(&self, runs: &Runs, builds: &Builds) -> Option<Candidate> {
        let kept = runs.kept()?;
        let index = builds.index()?;
        let left: usize = self
            .progress
            .waiting_of(Some(index), kept.position, None, self.batch.max_changes)?
            .iter()
            .map(|(_, count)| count)
            .sum();
        (left >= self.batch.max_changes).then(|| kept.filled())
    }

    /// While the builder folds (§3.9 I7), its standing candidate: the
    /// documents waiting on its index, through the newest of them, full
    /// once `max_changes` wait (a full one may start beside a running live
    /// build). `None` with nothing waiting.
    fn backlog(&self, runs: &Runs, builds: &Builds) -> Option<Candidate> {
        let index = builds.index()?;
        let waiting = self.progress.waiting_on(index);
        let position = self.progress.newest_waiting(index)?;
        let full = waiting >= self.batch.max_changes;
        (!builds.live_running() || full).then(|| runs.backlog(position, full))
    }

    /// Take the documents waiting through `candidate`'s last change of every
    /// index in `admitted` (the ones the budget has room for) into one
    /// build, as one batch over those indexes (the grant checked none is in
    /// a running build). A batch whose changes touched no document any lane
    /// receives is an empty build, as on `main`: its slot settles those
    /// changes in grant order. The batch carries the candidate's newest
    /// change, and its index's frontier at the take, so a newer run's
    /// change, whose documents it doesn't take, is not counted through it
    /// (R4). One index's build takes at most `max_changes` documents (O2):
    /// what a capped take leaves keeps the candidate, so a later grant takes
    /// it whether or not a change comes.
    async fn start_live(
        &self,
        runs: &mut Runs,
        builds: &mut Builds,
        candidate: Candidate,
        admitted: &[IndexName],
    ) {
        let position = candidate.position;
        runs.raise_floor(position);
        let backlog = builds.folding();
        // A live grant ends the hold (§3.9 §5).
        runs.lead().hold(runs.slot(), false);
        let (ids, taken, mut frontiers) = self.take_all(builds, admitted, position, backlog);
        if !backlog {
            // Documents a capped take left behind keep the candidate: a later
            // grant takes them whether or not a change comes (F2).
            let left = self.progress.waits_through(builds.index(), position);
            runs.granted(candidate, left);
        } else {
            // Fewer documents wait on the index: the reader may be waiting
            // at its cap.
            runs.lead().wake();
        }
        // Every other index this builder builds is registered with its
        // frontier now, at the grant: computed at publish, it could cover
        // documents a later grant takes, whose item comes after this one
        // (§3.9 I5). A builder of one index registers only its own.
        for index in self.progress.indexes() {
            if builds.index().is_none_or(|own| own == index)
                && !frontiers.iter().any(|(taken, _)| taken == index)
            {
                frontiers.push((index.clone(), self.progress.frontier(index)));
            }
        }
        let steps = self.progress.close_steps(frontiers);
        let job = Job::Live {
            taken,
            position,
            changes: candidate.changes,
            steps,
        };
        builds
            .start(&self.documents, ids, job, &|built| self.halts(built))
            .await;
    }

    /// The waiting documents of each index in `admitted`: the ids, each
    /// index's build, and each index's frontier after its take.
    #[allow(clippy::type_complexity)]
    fn take_all(
        &self,
        builds: &mut Builds,
        admitted: &[IndexName],
        through: Position,
        backlog: bool,
    ) -> (
        Vec<DocumentId>,
        Vec<(IndexName, Token, Position)>,
        Vec<(IndexName, u64)>,
    ) {
        let mut ids = builds.spare(self.batch.max_changes);
        let mut taken = Vec::new();
        let mut frontiers = Vec::new();
        for index in self
            .progress
            .indexes()
            .filter(|index| admitted.contains(index))
        {
            let held = |key: &source::RowKey| builds.holds(index, key);
            let most = self.most(builds);
            let take = if backlog {
                self.progress.take(index, most, &held)
            } else {
                self.progress
                    .take_through_at_most(index, through, most, &held)
            };
            if let Some(take) = take {
                ids.extend(take.ids);
                taken.push((index.clone(), take.token, take.oldest));
                frontiers.push((index.clone(), take.frontier));
            }
        }
        (ids, taken, frontiers)
    }

    async fn start_backfill(&self, snapshot: &mut Snapshot, builds: &mut Builds) {
        self.report_page(snapshot);
        let ids = std::mem::replace(
            &mut snapshot.batch.ids,
            builds.spare(self.batch.max_changes),
        );
        snapshot.batch.clear();
        let marking = std::time::Instant::now();
        let read = std::mem::take(&mut snapshot.read);
        let marks = {
            let marks = self.walk_marks(&ids, &read);
            tokio::pin!(marks);
            match futures::poll!(marks.as_mut()) {
                Poll::Ready(marks) => marks,
                Poll::Pending => {
                    // A database read outside the builder's loop: no place
                    // in a line while it can't ask (§3.9 §6).
                    builds.leave_lines();
                    marks.await
                }
            }
        };
        kernel::profile::add(
            "ingest.walk_marks",
            ids.first().map_or("", |id| id.index.as_ref()),
            marking.elapsed(),
        );
        let job = Job::Backfill {
            requested: snapshot.lanes_now(),
            marks,
            reached: Arc::clone(&snapshot.reached),
        };
        builds
            .start(&self.documents, ids, job, &|built| self.halts(built))
            .await;
    }

    /// Each index's mark for this batch, as the source writes it: where its
    /// walk had read to with every key buffered (`read`), which may be past
    /// the batch's keys, or for none of the index's; else its greatest key,
    /// the last of the index's ids (a walk buffers them in key order). An
    /// index the source can't mark gets none, and its lanes record nothing
    /// for this batch.
    async fn walk_marks(
        &self,
        ids: &[source::document::DocumentId],
        read: &BTreeMap<IndexName, source::RowKey>,
    ) -> BTreeMap<IndexName, stream::WalkMark> {
        let mut last: BTreeMap<&IndexName, &source::RowKey> = BTreeMap::new();
        for id in ids {
            last.insert(&id.index, &id.key);
        }
        last.extend(read);
        let mut marks = BTreeMap::new();
        for (index, key) in last {
            match self.documents.walk_mark(index, key).await {
                Ok(Some(mark)) => {
                    marks.insert(index.clone(), stream::WalkMark::new(mark));
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%index, %error, "could not mark how far this backfill batch got; its lanes record nothing for it")
                }
            }
        }
        marks
    }

    /// The time the snapshot spent getting keys since its last batch.
    fn report_page(&self, snapshot: &mut Snapshot) {
        let page = std::mem::take(&mut snapshot.page_wait);
        if !page.is_zero() {
            self.observer
                .on_stage(StageTiming::new(Stage::Page, page).work(Work::Backfill));
        }
    }

    /// The error a failed backfill build stands for: its build's, or its
    /// first document failed under `on_error = "stop"` (reported as any).
    fn walk_error(&self, built: Built) -> EngineError {
        match built.documents {
            Err(error) => error,
            Ok(documents) => documents
                .into_iter()
                .find_map(|document| match document {
                    Document::Failed { id, failure }
                        if self.failure_policies.resolve(id.index.as_ref())
                            == FailurePolicy::Stop =>
                    {
                        self.document_failed(&id, failure).err()
                    }
                    _ => None,
                })
                .unwrap_or_else(|| {
                    EngineError::Source(source::SourceError::Query(
                        "a backfill batch failed".to_owned(),
                    ))
                }),
        }
    }

    /// Whether a build's result ends the run once it is published: the build
    /// failed, or a document failed under `on_error = "stop"`. Nothing more
    /// is granted from the moment it lands.
    fn halts(&self, built: &Built) -> bool {
        match &built.documents {
            Err(_) => true,
            Ok(documents) => documents.iter().any(|document| match document {
                Document::Failed { id, .. } => {
                    self.failure_policies.resolve(id.index.as_ref()) == FailurePolicy::Stop
                }
                _ => false,
            }),
        }
    }

    /// Publish every slot at the front that is ready, in order. Returns
    /// whether it published any. A failed build's slot returns its error,
    /// with nothing after it published.
    ///
    /// Each slot's publish is polled once before it is awaited: one that
    /// pends is blocked on a full lane, so the builder leaves every line
    /// (it can't ask while it waits) and, given its `runs`, is held and
    /// folds (§3.9 §5, §6). Its builds' permits went back as they ended.
    async fn publish_ready(
        &self,
        builds: &mut Builds,
        lanes: &Lanes,
        mut runs: Option<&mut Runs>,
    ) -> Result<bool> {
        let mut published = false;
        while let Some((job, built, charges)) = builds.pop_ready() {
            published = true;
            // Beside other builders a failed backfill batch is its walk's
            // failure (slice 8, fix round 2): nothing of it is published,
            // its walk's later slots are discarded, and the live ones go on.
            let (job, built) = match (job, built) {
                (Job::Backfill { reached, .. }, Some(built))
                    if builds.several() && self.halts(&built) =>
                {
                    builds.fail_walk(self.walk_error(built), &reached);
                    continue;
                }
                other => other,
            };
            let publishing = self.publish_slot(job, built, charges, lanes);
            tokio::pin!(publishing);
            if let Poll::Ready(result) = futures::poll!(publishing.as_mut()) {
                result?;
                continue;
            }
            builds.leave_lines();
            if let Some(runs) = runs.as_deref_mut() {
                // Held by a full lane until the publish goes through.
                runs.lead().hold(runs.slot(), true);
                super::builder::enter_fold(runs, builds);
            }
            publishing.await?;
            if let Some(runs) = runs.as_deref_mut() {
                runs.lead().hold(runs.slot(), false);
            }
        }
        Ok(published)
    }

    /// Publish one slot: its live or snapshot batch, or its snapshot's end.
    async fn publish_slot(
        &self,
        job: Job,
        built: Option<Built>,
        charges: super::builds::Charges,
        lanes: &Lanes,
    ) -> Result<()> {
        let build = matches!(
            job,
            Job::Live { .. } | Job::Backfill { .. } | Job::Rebuild(_)
        )
        .then(|| {
            self.build_numbers
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        });
        match (job, built) {
            (Job::Rebuild(rebuild), Some(built)) => {
                self.publish_rebuild(built, rebuild, build).await?;
            }
            (Job::Complete(mut finished), _) => {
                let started = Instant::now();
                self.finish_snapshot(&mut finished, lanes).await?;
                self.observer.on_stage(
                    StageTiming::new(Stage::Snapshot, started.elapsed()).work(Work::Backfill),
                );
            }
            (
                Job::Live {
                    taken,
                    position,
                    changes,
                    steps,
                },
                Some(built),
            ) => {
                let granted = Granted {
                    position,
                    changes,
                    steps,
                };
                self.publish_live(built, &taken, granted, charges, lanes, build)
                    .await?;
            }
            (
                Job::Backfill {
                    requested,
                    marks,
                    reached,
                },
                Some(built),
            ) => {
                self.publish_backfill(built, &requested, &marks, charges, lanes, build)
                    .await?;
                // Its lanes' resume points moved (a batch the source marked:
                // one that can't mark walks starts each retry from the first
                // key, which is no progress): what starts the walk failure's
                // waits over.
                for index in marks.keys() {
                    if let Some(batches) = self.walk_batches.get(index) {
                        batches.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                // Every lane sent this batch has the walk through its mark.
                let mut reached = reached
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (sink, indexes) in &requested {
                    for index in indexes.keys() {
                        if let Some(mark) = marks.get(index) {
                            reached.insert(LaneKey::new(index.clone(), sink.clone()), mark.clone());
                        }
                    }
                }
            }
            (_, None) | (Job::Discarded, _) => {}
        }
        Ok(())
    }

    /// A live batch to every lane with the batch's position, concurrently,
    /// so a full lane delays only its own copy. A batch that built no
    /// document is still published (empty), so the lanes acknowledge its
    /// position.
    #[tracing::instrument(name = "ingest.commit", level = "debug", skip_all, fields(changes = granted.changes))]
    async fn publish_live(
        &self,
        built: Built,
        taken: &[(IndexName, Token, Position)],
        granted: Granted,
        charges: super::builds::Charges,
        lanes: &Lanes,
        build: Option<u64>,
    ) -> Result<()> {
        let Granted {
            position,
            changes,
            steps,
        } = granted;
        let ids = built.ids;
        let (envelopes, by_index) = self.envelopes(built.documents?, Some(position))?;
        self.observer
            .on_stage(StageTiming::new(Stage::Build, built.took).work(Work::Live));
        // From here a lane that hasn't taken its index's item answers for it.
        for (index, token, _) in taken {
            self.progress.build_sending(index, *token);
        }
        let started = Instant::now();
        let stats = BuildStats {
            changes,
            documents: envelopes.len(),
            documents_by_index: by_index.into_iter().collect(),
            build: built.took,
        };
        // One item per lane of an index the batch built something for: the
        // envelopes of that index, in build order, under the index's next key
        // (the same on each of its lanes; lanes are ordered by index, so an
        // index's lanes are adjacent). Every lane, with an item or not, is
        // registered with its index's step (what a sink's committed count
        // follows).
        let mut by_lane: Vec<Item<'_>> = Vec::new();
        let mut skipped: Vec<(&LaneKey, Step)> = Vec::new();
        let mut keyed: Option<(&IndexName, ItemKey)> = None;
        let groups = group_by_index(envelopes);
        let holds = self.holds(&groups, charges);
        // R7: a detached lane gets no item, only the skip; one atomic load
        // while none is.
        let detached = self.progress.any_detached();
        for (lane, producer) in lanes {
            let Some(step) = steps.get(&lane.index).copied() else {
                continue;
            };
            if detached && self.progress.is_detached(lane) {
                skipped.push((lane, step));
                continue;
            }
            match groups.get(&lane.index) {
                Some(group) => {
                    let item_key = match keyed {
                        Some((index, item_key)) if *index == lane.index => item_key,
                        _ => {
                            let item_key = self
                                .progress
                                .next_key(&lane.index)
                                .ok_or_else(|| EngineError::LaneNotInProgress(lane.to_string()))?;
                            keyed = Some((&lane.index, item_key));
                            item_key
                        }
                    };
                    // Every document of the batch came from one of its
                    // takes, so its index has a pending build to register
                    // under; an item without one would land unregistered.
                    let Some((_, token, oldest)) =
                        taken.iter().find(|(index, _, _)| *index == lane.index)
                    else {
                        return Err(EngineError::UnregisteredLiveItem(lane.to_string()));
                    };
                    by_lane.push((
                        lane,
                        producer,
                        Some((*oldest, position, *token, step)),
                        LaneItem::Batch(Batch {
                            key: Some(item_key),
                            position: Some(position),
                            envelopes: Arc::clone(group),
                            hold: holds.get(&lane.index).cloned().unwrap_or_default(),
                            walked: None,
                            ticket: None,
                            build,
                            ids: ids.clone(),
                            published: stream::Published::default(),
                        }),
                    ));
                }
                None => skipped.push((lane, step)),
            }
        }
        // Each lane is registered as its own send succeeds, so a full lane
        // holds back only itself among its index's items; until every lane
        // of the index has it, the index's pending build holds all of them
        // back. A lane that lands the item first leaves its mark for the
        // registration to find.
        for (key, step) in &skipped {
            let token = taken
                .iter()
                .find(|(index, _, _)| *index == key.index)
                .map(|(_, token, _)| *token);
            self.progress.skipped_build(key, position, token, *step);
        }
        self.publish(by_lane, Work::Live, started).await?;
        // Registered on every lane of each index: the builds no longer hold
        // anything back, whether or not they gave the index a document.
        for (index, token, _) in taken {
            self.progress.release(index, *token);
        }
        self.observer.on_batch_built(stats);
        tracing::debug!("batch built and published");
        Ok(())
    }

    /// A snapshot batch: each `(index, sink)` lane that asked for its index
    /// that index's envelopes, with no position.
    async fn publish_backfill(
        &self,
        built: Built,
        requested: &BTreeMap<SinkName, BTreeMap<IndexName, stream::Ticket>>,
        marks: &BTreeMap<IndexName, stream::WalkMark>,
        charges: super::builds::Charges,
        lanes: &Lanes,
        build: Option<u64>,
    ) -> Result<()> {
        let ids = built.ids;
        let label: String = ids
            .as_ref()
            .and_then(|ids| ids.first())
            .map_or_else(String::new, |id| id.index.to_string());
        let enveloping = std::time::Instant::now();
        let (envelopes, by_index) = self.envelopes(built.documents?, None)?;
        kernel::profile::add("ingest.publish.envelopes", &label, enveloping.elapsed());
        self.observer
            .on_stage(StageTiming::new(Stage::Build, built.took).work(Work::Backfill));
        let started = Instant::now();
        let sending = std::time::Instant::now();
        let groups = group_by_index(envelopes);
        let backfill_holds = self.holds(&groups, charges);
        let documents: usize = groups.values().map(|group| group.len()).sum();
        let mut publishes = Vec::new();
        let detached = self.progress.any_detached();
        // A batch that built nothing of an index still carries its mark:
        // the walk read a stretch of rows that are no document, and a lane
        // that records the mark resumes past it.
        let nothing: Arc<[kernel::Envelope]> = Arc::from(Vec::new());
        for (sink, indexes) in requested {
            for (index, ticket) in indexes {
                let group = match groups.get(index) {
                    Some(group) => group,
                    None if marks.contains_key(index) => &nothing,
                    None => continue,
                };
                let key = LaneKey::new(index.clone(), sink.clone());
                // R7: nothing of a walk reaches a detached lane.
                if detached && self.progress.is_detached(&key) {
                    continue;
                }
                let Some((key, producer)) = lanes.get_key_value(&key) else {
                    tracing::warn!(%sink, %index, "snapshot requested for a lane that does not exist; dropping its slice");
                    continue;
                };
                publishes.push((
                    key,
                    producer,
                    None,
                    LaneItem::Batch(Batch {
                        key: None,
                        position: None,
                        envelopes: Arc::clone(group),
                        hold: backfill_holds.get(index).cloned().unwrap_or_default(),
                        walked: marks.get(index).cloned(),
                        ticket: Some(*ticket),
                        build,
                        ids: ids.clone(),
                        published: stream::Published::now(),
                    }),
                ));
            }
        }
        let cut = sending.elapsed();
        self.publish(publishes, Work::Backfill, started).await?;
        kernel::profile::add("ingest.publish.cut_items", &label, cut);
        kernel::profile::add(
            "ingest.publish.send",
            &label,
            sending.elapsed().saturating_sub(cut),
        );
        kernel::profile::mark("backfill.published", &label);
        self.observer.on_batch_built(BuildStats {
            changes: 0,
            documents,
            documents_by_index: by_index.into_iter().collect(),
            build: built.took,
        });
        Ok(())
    }

    /// A parked lane's fresh build (stage 9, F3–F4): its documents, keys and
    /// build number as a [`Substitute`] on its sink's substitute lane, then
    /// the request acknowledged. Nothing is registered: the parked item
    /// stays the one its position waits on, and no budget counts it (one per
    /// parked lane, granted with no budget part).
    async fn publish_rebuild(
        &self,
        built: Built,
        rebuild: super::builds::Rebuild,
        build: Option<u64>,
    ) -> Result<()> {
        let ids = built.ids;
        let (envelopes, _) = self.envelopes(built.documents?, None)?;
        self.observer
            .on_stage(StageTiming::new(Stage::Build, built.took).work(Work::Live));
        let super::builds::Rebuild {
            lane,
            ticket,
            handle,
        } = rebuild;
        let substitutes = self.stream.substitutes(&lane.sink)?;
        tracing::info!(%lane, %ticket, documents = envelopes.len(), "a parked lane's documents built again; sending them in its item's place");
        substitutes
            .producer
            .publish(Substitute {
                lane,
                ticket,
                batch: Batch {
                    envelopes: envelopes.into(),
                    build,
                    ids,
                    ..Batch::default()
                },
            })
            .await?;
        handle.ack().await?;
        Ok(())
    }

    /// Publish each item to its lane, all at once, so a full lane delays only
    /// its own copy, and register each live item (under its key, with its
    /// oldest and last position) in the progress as its own lane takes it.
    /// Times each lane ([`Stage::LaneWait`]) and the whole
    /// ([`Stage::Publish`]) from `started`, the moment publishing began, so
    /// cutting the items is publishing too.
    pub(super) async fn publish<'a>(
        &self,
        items: impl IntoIterator<Item = Item<'a>>,
        work: Work,
        started: Instant,
    ) -> Result<()> {
        try_join_all(
            items
                .into_iter()
                .map(|(lane, producer, routed, item)| async move {
                    let key = item.key();
                    self.publish_to(lane, producer.as_ref(), item).await?;
                    if let (Some((oldest, last, token, step)), Some(key)) = (routed, key) {
                        self.progress
                            .published_build(lane, key, oldest, last, token, step);
                    }
                    self.observer.on_stage(
                        StageTiming::new(Stage::LaneWait, started.elapsed())
                            .work(work)
                            .sink(&lane.sink),
                    );
                    Ok::<_, EngineError>(())
                }),
        )
        .await?;
        self.observer
            .on_stage(StageTiming::new(Stage::Publish, started.elapsed()).work(work));
        Ok(())
    }

    /// Publish `item` to `lane`. A full lane holds the index until it takes
    /// the item: what `/status` names (slice 7). Every publish of the
    /// engine's goes through here, a snapshot's end included, so a hold has
    /// one rule.
    pub(super) async fn publish_to(
        &self,
        lane: &LaneKey,
        producer: &dyn stream::Producer<LaneItem>,
        item: LaneItem,
    ) -> Result<()> {
        let publishing = producer.publish(item);
        tokio::pin!(publishing);
        match futures::poll!(publishing.as_mut()) {
            Poll::Ready(published) => published?,
            Poll::Pending => {
                let _full = self.index_states.lane_full(&lane.index, &lane.sink);
                publishing.await?;
            }
        }
        Ok(())
    }

    /// What every lane's item of each index in `groups` keeps alive until
    /// the last copy is dropped (every lane of the index acknowledged it, and
    /// no ledger can redeliver it): the index's one budget charge, whose
    /// bytes then come back, and the item's place among the index's
    /// outstanding items (whether the index is free, for the exemption).
    fn holds(
        &self,
        groups: &BTreeMap<IndexName, Arc<[Envelope]>>,
        mut charges: super::builds::Charges,
    ) -> BTreeMap<IndexName, Hold> {
        let Some(exemption) = &self.exemption else {
            // One index keeps no record: its hold is the charge's.
            return charges
                .into_iter()
                .map(|(index, charge)| (index, Hold::new(charge)))
                .collect();
        };
        groups
            .keys()
            .map(|index| {
                let charge = charges.remove(index);
                let hold = match exemption.outstanding.publish(index) {
                    Some(outstanding) => Hold::new(Arc::new(PublishedItem {
                        _charge: charge,
                        _outstanding: outstanding,
                    })),
                    None => charge.map_or_else(Hold::default, |charge| Hold::new(charge)),
                };
                (index.clone(), hold)
            })
            .collect()
    }

    /// The built documents as envelopes tagged with `position`, counted per
    /// index. A failed document is decided by its index's `on_error`.
    fn envelopes(&self, documents: Vec<Document>, position: Option<Position>) -> Result<Envelopes> {
        let mut by_index: BTreeMap<IndexName, usize> = BTreeMap::new();
        let mut envelopes = Vec::with_capacity(documents.len());
        let ts = Utc::now();
        for document in documents {
            let envelope = match document {
                Document::Upsert { id, body } => {
                    Envelope::upsert(id.index.clone(), document_id(&id), body, position, ts)
                }
                Document::Delete { id } => {
                    Envelope::delete(id.index.clone(), document_id(&id), position, ts)
                }
                Document::Failed { id, failure } => {
                    self.document_failed(&id, failure)?;
                    continue;
                }
            };
            *by_index.entry(envelope.index.clone()).or_insert(0) += 1;
            envelopes.push(envelope);
        }
        Ok((envelopes, by_index))
    }

    /// Report a document that could not be built, then apply its policy: `stop`
    /// fails the batch (nothing in it is published, so the change is retried),
    /// `skip` leaves every sink's indexed version alone.
    pub(super) fn document_failed(&self, id: &DocumentId, failure: BuildFailure) -> Result<()> {
        let rendered = document_id(id);
        let policy = self.failure_policies.resolve(id.index.as_ref());
        self.observer
            .on_document_failed(&id.index, &rendered, &failure, policy);
        match policy {
            FailurePolicy::Stop => Err(EngineError::DocumentFailed {
                index: id.index.to_string(),
                id: rendered,
                failure: Box::new(failure),
            }),
            FailurePolicy::Skip => Ok(()),
        }
    }
}

/// Ready on `builds`' turn at the gate while it waits in a line; never
/// otherwise.
fn turn_or_never(builds: &Builds) -> impl std::future::Future<Output = ()> + Send + 'static {
    let turn = builds.in_line().then(|| builds.turn());
    async move {
        match turn {
            Some(turn) => turn.await,
            None => std::future::pending().await,
        }
    }
}

/// What one index's lane items of a published batch keep alive.
struct PublishedItem {
    _charge: Option<Arc<crate::budget::Charge>>,
    _outstanding: super::outstanding::Published,
}

/// A live build's grant: its live run's newest position, how many changes
/// the run read, and each index's step.
#[derive(Debug, Clone)]
struct Granted {
    position: Position,
    changes: usize,
    steps: BTreeMap<IndexName, Step>,
}

/// One lane's item of a batch, with its lane, its producer and, for a live
/// item, the oldest and last position it registers under and the pending
/// build it carries.
type Item<'a> = (
    &'a LaneKey,
    &'a Box<dyn Producer<LaneItem>>,
    Option<(Position, Position, Token, Step)>,
    LaneItem,
);

/// The envelopes of each index, in build order, each group shared by every
/// lane of its index.
fn group_by_index(envelopes: Vec<Envelope>) -> BTreeMap<IndexName, Arc<[Envelope]>> {
    // One index, as every build of a builder since 8a: the vector is the
    // group as it is, nothing moved or cloned per envelope.
    if let Some(first) = envelopes.first()
        && envelopes
            .iter()
            .all(|envelope| envelope.index == first.index)
    {
        let index = first.index.clone();
        return BTreeMap::from([(index, envelopes.into())]);
    }
    let mut groups: BTreeMap<IndexName, Vec<Envelope>> = BTreeMap::new();
    for envelope in envelopes {
        groups
            .entry(envelope.index.clone())
            .or_default()
            .push(envelope);
    }
    groups
        .into_iter()
        .map(|(index, envelopes)| (index, envelopes.into()))
        .collect()
}

/// A build's envelopes and how many of each index.
type Envelopes = (Vec<Envelope>, BTreeMap<IndexName, usize>);
