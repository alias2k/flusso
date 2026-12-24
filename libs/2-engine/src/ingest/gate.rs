//! The build gate: `builds` permits shared by every build of the ingest side
//! (ADR 0012 §5), live first, with a waiting line per kind (stage 8a §3.5).
//!
//! **The rules** (G1–G9 of the stage note):
//!
//! - **G1.** At most `builds` permits are out; a [`Permit`] gives itself back
//!   when dropped, so a build that fails or is aborted still frees its permit.
//! - **G2.** One FIFO line per kind (live, backfill): a waiter
//!   ([`Gate::acquire`]) joins the back of its kind's line and keeps its place
//!   until it is granted or dropped.
//! - **G3.** A waiter is *eligible* unless the budget refused it at the
//!   budget's current generation; a refusal made while behind (G6) stands
//!   only while the waiter still is behind. While a waiter is in a line, the
//!   budget moves its generation on every change of what it holds
//!   ([`Budget::watch`]: a release, a grant, a settle larger than its
//!   estimate), so a refusal at the current generation is what the budget
//!   would answer now. Standing is read from every waiter's refusal and the
//!   generation at the moment of asking, under the lock: no mark another
//!   waiter has to refresh, so none is out of date after a release, an add,
//!   a grant or a drop.
//! - **G4.** A free permit goes to the oldest eligible live waiter, except
//!   every fourth time both lines have an eligible waiter (*contested*), when
//!   it goes to the oldest eligible backfill waiter: a steady trickle can't
//!   starve a backfill, and `builds = 1` still runs one. A grant only one
//!   kind could take doesn't move the count.
//! - **G4′.** Within the live line, a waiter whose batch holds a change of
//!   its index's own root table ([`Waiter::set_first`]) goes ahead of older
//!   live waiters (issue #547): what a writer reads back doesn't wait for
//!   the builds of the indexes that embed the row. Every fourth time such a
//!   waiter stands behind an older eligible one, the permit goes to the
//!   oldest instead, so a steady stream of root changes can't starve the
//!   rest. Budget standing stays in line order: a waiter is "behind" (G6)
//!   by its place in the line whichever waiter is asked first, and a root
//!   waiter passes neither an ineligible waiter's claim (it is behind it) nor
//!   an older waiter still holding a refusal by the limit, of any generation,
//!   until that one was asked again: room a release brought is offered to
//!   the waiter that waited for it first.
//! - **G4″.** Within the backfill line, the waiter with the least *rank*
//!   ([`Waiter::set_rank`]: the documents its walk has left to build, as far
//!   as its builder knows) goes ahead of older backfill waiters (issue
//!   #666): of several indexes backfilling together, the one closest to its
//!   end is built first, so each is seeded as early as it can be and a small
//!   index doesn't take turns with a large one. Waiters of one rank, and
//!   waiters without one, keep line order: they take turns as before. Every
//!   fourth time such a waiter stands behind an older eligible one, the
//!   permit goes to the oldest instead, so every walk keeps a share however
//!   many smaller ones arrive. Budget standing stays in line order, as
//!   under G4′: a ranked waiter is behind (G6) by its place, and passes no
//!   older waiter the limit refused the last time it was asked.
//! - **G5.** The gate's own budget is asked at grant, under the gate's lock
//!   (gate, then budget): refused, the waiter keeps its place, becomes
//!   ineligible, and the permit goes on. The gate makes every refusal itself,
//!   so each carries its budget's generation, and reserves only at the
//!   generation it chose the waiter at ([`Budget::reserve_at`]): a release or
//!   an add in between makes it choose again.
//! - **G6.** A waiter is *behind* while an older waiter of its kind is
//!   ineligible with a refusal by the limit at the current generation; it
//!   reserves behind it ([`Budget::reserve_behind`]): it takes no room by the
//!   limit, so small batches can't starve a large one. A refusal by an
//!   index's share, or one the budget has changed since, holds no one back.
//!   A waiter refused while behind is eligible again as soon as nothing holds
//!   it back (the one ahead left or was refused by its share, or the budget
//!   changed).
//! - **G7.** Every change of the gate's state wakes every waiter, after the
//!   gate's lock is let go (a grant's add wakes the budget's waiters with it
//!   held: that only schedules them). A change of the budget wakes only the
//!   waiters holding a refusal, the only ones whose standing it changes: it
//!   makes refused waiters eligible, which can take an offer away from a
//!   waiter without a refusal but never give it one. A waiter registers its
//!   wake-ups before reading the state, so none is lost. A dropped permit
//!   wakes only while someone waits.
//! - **G8.** A waiter dropped before its grant leaves its line and wakes the
//!   others; a permit dropped gives itself back, once.
//! - **G9.** Every build goes through the lines (ADR 0012 stage 8a, 6a): a
//!   task's grant pass ([`Gate::pass`]) puts each batch it has ready, with a
//!   slot to run it, in its kind's line, asks once, and leaves before the
//!   pass ends, so it holds a place only while it can use a permit now, and
//!   every reservation obeys G5 and G6. With both kinds ready it is in both
//!   lines at once, so G4's count moves as it did. With no waiter in either
//!   line the pass is decided in one hold of the lock, as joining at the
//!   front of empty lines would decide it.
//!
//! ```text
//! both kinds ready, one permit at a time:  live, live, live, backfill, live, …
//! ```

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

use kernel::IndexName;

use crate::budget::{Budget, Refusal, Reservation};
use crate::observer::Work;

// How many waiters this thread's gates took in, for a test that pins one
// builder to G9's pass (it never joins a line).
#[cfg(test)]
thread_local! {
    pub(crate) static JOINS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many of every kind of contested grant go to backfill.
const BACKFILL_EVERY: u64 = 4;

/// How many of every live grant with a root waiter behind an older one go to
/// the oldest (G4′).
const OLDEST_EVERY: u64 = 4;

/// How many of every backfill grant with a waiter of a lesser rank behind an
/// older one go to the oldest (G4″).
const OLDEST_BACKFILL_EVERY: u64 = 4;

/// The rank of a waiter that has none: it goes ahead of no one (G4″).
pub(crate) const UNRANKED: u64 = u64::MAX;

/// The permits of every build of the ingest side.
#[derive(Debug)]
pub(crate) struct Gate {
    state: Mutex<State>,
    /// What every waiter reserves from, asked at grant (G5).
    budget: Arc<Budget>,
    /// Every change of the state (G7).
    changed: Notify,
    /// Moves with every change of the state: a waiter that asked at one
    /// generation and looks again at another was changed in between.
    generation: AtomicU64,
    #[cfg(test)]
    before_reserve: BeforeReserve,
}

/// A test's hook run once between choosing a waiter and its reservation,
/// with the gate's lock held: where a release racing a grant lands.
#[cfg(test)]
#[derive(Default)]
struct BeforeReserve(Mutex<Option<Box<dyn FnOnce() + Send>>>);

#[cfg(test)]
impl std::fmt::Debug for BeforeReserve {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BeforeReserve")
    }
}

#[derive(Debug)]
struct State {
    free: usize,
    contested: u64,
    /// How many live grants were made with a root waiter behind an older
    /// eligible one (G4′).
    passed: u64,
    /// How many backfill grants were made with a waiter of a lesser rank
    /// behind an older eligible one (G4″).
    passed_backfill: u64,
    /// The waiters of each kind, oldest first.
    live: VecDeque<Waiting>,
    backfill: VecDeque<Waiting>,
    next_id: u64,
}

#[derive(Debug)]
struct Waiting {
    id: u64,
    /// Its batch holds a change of its index's root table (G4′).
    first: bool,
    /// How much its walk has left, for a backfill waiter that knows (G4″);
    /// [`UNRANKED`] otherwise.
    rank: u64,
    /// Its last refusal: standing only at that generation (G3).
    refused: Option<Refusal>,
    /// The refusal came while it was behind (G6): standing only while it
    /// still is.
    behind: bool,
    /// The limit refused it the last time it was asked: the room a release
    /// brings is its to be asked for before a root waiter passes it (G4′).
    /// Apart from `refused`, which a shrinking batch clears: the estimate
    /// moves on every settle, and the claim lasts until the next ask.
    claims: bool,
}

/// A build's permit; dropping it gives it back.
#[derive(Debug)]
pub(crate) struct Permit {
    gate: Arc<Gate>,
}

impl Drop for Permit {
    /// Gives the permit back, and wakes the waiters if any is in a line:
    /// decided under the lock, so a waiter joining after it sees the permit
    /// free, and one that joined before is woken (G7). With no one waiting
    /// (today's one task) it costs no wake-up.
    fn drop(&mut self) {
        let waiting = {
            let mut state = self.gate.state();
            state.free += 1;
            state.is_waiting()
        };
        if waiting {
            self.gate.notify_changed();
        }
    }
}

impl State {
    fn line(&self, work: Work) -> &VecDeque<Waiting> {
        match work {
            Work::Live => &self.live,
            Work::Backfill => &self.backfill,
        }
    }

    fn line_mut(&mut self, work: Work) -> &mut VecDeque<Waiting> {
        match work {
            Work::Live => &mut self.live,
            Work::Backfill => &mut self.backfill,
        }
    }

    /// Each waiter of `work`'s line, oldest first, with whether it is eligible
    /// (G3) and whether it is behind (G6), read from every waiter's refusal
    /// as it stands at the budget's generation `now`.
    fn standing(&self, work: Work, now: u64) -> impl Iterator<Item = Standing> + '_ {
        self.line(work)
            .iter()
            .scan(false, move |held_back, waiting| {
                let behind = *held_back;
                let eligible = match waiting.refused {
                    Some(refusal) if refusal.generation == now => {
                        let eligible = waiting.behind && !behind;
                        if !eligible && refusal.by_limit {
                            *held_back = true;
                        }
                        eligible
                    }
                    _ => true,
                };
                Some(Standing {
                    id: waiting.id,
                    eligible,
                    behind,
                    first: waiting.first,
                    rank: waiting.rank,
                    claims: waiting.claims,
                })
            })
    }

    /// The oldest eligible waiter of `work`'s line, and the oldest eligible
    /// one whose batch holds a root change when that is another (G4′). No
    /// waiter is passed while the limit refused it the last time it was
    /// asked, whatever the generation and whatever its batch is now: the
    /// room a release brought is its to be asked for first (G6), and once
    /// asked it is granted, refused again (the root waiter is then behind
    /// it) or refused by its share (passed).
    ///
    /// In the backfill line the second is the eligible waiter of the least
    /// rank, when that is not the oldest (G4″), under the same rule: it
    /// passes no waiter holding a refusal by the limit.
    fn fronts(&self, work: Work, now: u64) -> (Option<u64>, Option<u64>) {
        if work == Work::Backfill {
            return self.backfill_fronts(now);
        }
        let mut oldest = None;
        let mut first = None;
        for standing in self
            .standing(work, now)
            .filter(|standing| standing.eligible)
        {
            if standing.first {
                first = Some(standing.id);
                break;
            }
            oldest.get_or_insert(standing.id);
            if standing.claims {
                break;
            }
        }
        match oldest {
            None => (first, None),
            Some(_) => (oldest, first),
        }
    }

    /// [`fronts`](Self::fronts) of the backfill line: the oldest eligible
    /// waiter, and the one of the least rank among it and the eligible
    /// waiters after it, up to the first holding a refusal by the limit,
    /// when that is another. Of equal ranks the older stands.
    fn backfill_fronts(&self, now: u64) -> (Option<u64>, Option<u64>) {
        let mut oldest = None;
        let mut least: Option<(u64, u64)> = None;
        for standing in self
            .standing(Work::Backfill, now)
            .filter(|standing| standing.eligible)
        {
            oldest.get_or_insert(standing.id);
            if least.is_none_or(|(rank, _)| standing.rank < rank) {
                least = Some((standing.rank, standing.id));
            }
            if standing.claims {
                break;
            }
        }
        let least = least.map(|(_, id)| id).filter(|id| Some(*id) != oldest);
        (oldest, least)
    }

    /// The waiter of `work`'s line the next permit is offered to: the oldest
    /// eligible one, or the waiter that goes ahead of it (a root waiter, G4′;
    /// the backfill waiter of the least rank, G4″), except every fourth time.
    fn front(&self, work: Work, now: u64) -> Option<u64> {
        let (passed, every) = match work {
            Work::Live => (self.passed, OLDEST_EVERY),
            Work::Backfill => (self.passed_backfill, OLDEST_BACKFILL_EVERY),
        };
        match self.fronts(work, now) {
            (_, Some(ahead)) if !(passed + 1).is_multiple_of(every) => Some(ahead),
            (oldest, _) => oldest,
        }
    }

    /// Whether a waiter of `work`'s line that goes ahead (G4′, G4″) stands
    /// behind an older eligible one.
    fn is_passing(&self, work: Work, now: u64) -> bool {
        self.fronts(work, now).1.is_some()
    }

    /// Whether both lines have an eligible waiter.
    fn is_contested(&self, now: u64) -> bool {
        self.front(Work::Live, now).is_some() && self.front(Work::Backfill, now).is_some()
    }

    /// The kind G4 gives the next permit to, among `live` and `backfill`
    /// ready, without moving the count.
    fn turn(&self, live: bool, backfill: bool) -> Option<Work> {
        match (live, backfill) {
            (true, true) if (self.contested + 1).is_multiple_of(BACKFILL_EVERY) => {
                Some(Work::Backfill)
            }
            (true, _) => Some(Work::Live),
            (false, true) => Some(Work::Backfill),
            (false, false) => None,
        }
    }

    /// The waiter G4 offers the next permit to.
    fn selected(&self, now: u64) -> Option<(Work, u64)> {
        let live = self.front(Work::Live, now);
        let backfill = self.front(Work::Backfill, now);
        match self.turn(live.is_some(), backfill.is_some())? {
            Work::Live => live.map(|id| (Work::Live, id)),
            Work::Backfill => backfill.map(|id| (Work::Backfill, id)),
        }
    }

    /// Whether waiter `id` of `work` is behind (G6).
    fn is_behind(&self, work: Work, id: u64, now: u64) -> bool {
        self.standing(work, now)
            .find(|standing| standing.id == id)
            .is_some_and(|standing| standing.behind)
    }

    fn waiting_mut(&mut self, work: Work, id: u64) -> Option<&mut Waiting> {
        self.line_mut(work)
            .iter_mut()
            .find(|waiting| waiting.id == id)
    }

    fn is_waiting(&self) -> bool {
        !self.live.is_empty() || !self.backfill.is_empty()
    }
}

/// A waiter's standing at one moment (G3, G6).
struct Standing {
    id: u64,
    eligible: bool,
    behind: bool,
    first: bool,
    rank: u64,
    /// It holds a refusal by the limit, current or not.
    claims: bool,
}

/// A waiter in a line ([`Gate::join`]): dropped before its grant, it leaves
/// the line and wakes the others (G8).
pub(crate) struct Waiter {
    gate: Arc<Gate>,
    work: Work,
    id: u64,
    /// What it reserves from the gate's budget when offered a permit.
    parts: Vec<(IndexName, usize)>,
    first: bool,
    rank: u64,
    granted: bool,
}

impl std::fmt::Debug for Waiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Waiter")
            .field("work", &self.work)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl Drop for Waiter {
    fn drop(&mut self) {
        if !self.granted {
            self.gate
                .state()
                .line_mut(self.work)
                .retain(|waiting| waiting.id != self.id);
        }
        self.gate.budget.unwatch();
        if !self.granted {
            self.gate.notify_changed();
        }
    }
}

/// What a grant pass got ([`Gate::pass`]).
#[derive(Debug, Default)]
pub(crate) struct Passed {
    /// The kind granted, its permit and the reservation of its batch.
    pub(crate) granted: Option<(Work, Permit, Vec<Reservation>)>,
    /// Every refusal of the pass, with its kind.
    pub(crate) refused: Vec<(Work, Refusal)>,
}

/// What one ask of a waiter got ([`Waiter::try_grant`]).
pub(crate) enum Asked {
    /// The permit, and the reservation of the waiter's parts.
    Granted(Permit, Vec<Reservation>),
    /// Offered the permit, refused by the budget now: it keeps its place.
    Refused(Refusal),
    /// Not offered: no permit is free, or another waiter goes first. Carries
    /// the generation of a refusal it still holds, if any.
    NotNow(Option<u64>),
}

impl Waiter {
    /// Its batch holds a change of its index's root table, or no longer
    /// (G4′): it keeps its place in the line, and its refusal.
    pub(crate) fn set_first(&mut self, first: bool) {
        if std::mem::replace(&mut self.first, first) == first {
            return;
        }
        if let Some(waiting) = self.gate.state().waiting_mut(self.work, self.id) {
            waiting.first = first;
        }
        self.gate.notify_changed();
    }

    /// Its walk has `rank` documents left to build, as far as its builder
    /// knows (G4″): it keeps its place in the line, and its refusal. The
    /// others are woken only when it changed.
    pub(crate) fn set_rank(&mut self, rank: u64) {
        if std::mem::replace(&mut self.rank, rank) == rank {
            return;
        }
        if let Some(waiting) = self.gate.state().waiting_mut(self.work, self.id) {
            waiting.rank = rank;
        }
        self.gate.notify_changed();
    }

    /// Its batch is now `parts` (G9′, round 2): it keeps its place, and its
    /// refusal while the batch grows (a refusal is monotone in size); a
    /// batch that shrinks has its refusal cleared, or a stale refusal by the
    /// limit would hold younger waiters behind it (G6). Its claim on the
    /// room it was refused stays until it is asked again (G4′).
    pub(crate) fn set_parts(&mut self, parts: Vec<(IndexName, usize)>) {
        let total =
            |parts: &[(IndexName, usize)]| -> usize { parts.iter().map(|(_, bytes)| *bytes).sum() };
        let shrinks = total(&parts) < total(&self.parts);
        self.parts = parts;
        if shrinks {
            let cleared = {
                let mut state = self.gate.state();
                state
                    .waiting_mut(self.work, self.id)
                    .and_then(|waiting| waiting.refused.take())
                    .is_some()
            };
            if cleared {
                self.gate.notify_changed();
            }
        }
    }

    /// Ask once, under the gate's lock: granted when a permit is free, this
    /// waiter is the one G4 offers it to, and the budget has room by G5–G6.
    /// Never waits.
    pub(crate) fn try_grant(&mut self) -> Asked {
        loop {
            let gate = Arc::clone(&self.gate);
            let mut state = gate.state();
            let now = gate.budget.generation();
            if state.free == 0 || state.selected(now) != Some((self.work, self.id)) {
                return Asked::NotNow(
                    state
                        .waiting_mut(self.work, self.id)
                        .and_then(|waiting| waiting.refused)
                        .map(|refusal| refusal.generation)
                        .filter(|&generation| generation == now),
                );
            }
            let behind = state.is_behind(self.work, self.id, now);
            #[cfg(test)]
            if let Some(hook) = gate
                .before_reserve
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take()
            {
                hook();
            }
            match gate.budget.reserve_at(self.work, &self.parts, behind, now) {
                None => continue,
                Some(Ok(reserved)) => {
                    if state.is_contested(now) {
                        state.contested += 1;
                    }
                    if state.is_passing(self.work, now) {
                        match self.work {
                            Work::Live => state.passed += 1,
                            Work::Backfill => state.passed_backfill += 1,
                        }
                    }
                    state.free -= 1;
                    let id = self.id;
                    state.line_mut(self.work).retain(|waiting| waiting.id != id);
                    self.granted = true;
                    drop(state);
                    gate.notify_changed();
                    return Asked::Granted(
                        Permit {
                            gate: Arc::clone(&gate),
                        },
                        reserved,
                    );
                }
                Some(Err(refusal)) => {
                    if let Some(waiting) = state.waiting_mut(self.work, self.id) {
                        waiting.refused = Some(refusal);
                        waiting.behind = behind;
                        waiting.claims = refusal.by_limit;
                    }
                    drop(state);
                    gate.notify_changed();
                    return Asked::Refused(refusal);
                }
            }
        }
    }
}

impl Gate {
    /// A gate of `permits` (at least one) whose waiters reserve from
    /// `budget`.
    pub(crate) fn new(permits: usize, budget: Arc<Budget>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                free: permits.max(1),
                contested: 0,
                passed: 0,
                passed_backfill: 0,
                live: VecDeque::new(),
                backfill: VecDeque::new(),
                next_id: 0,
            }),
            budget,
            changed: Notify::new(),
            generation: AtomicU64::new(0),
            #[cfg(test)]
            before_reserve: BeforeReserve::default(),
        })
    }

    /// A change of the state: every waiter is woken (G7).
    fn notify_changed(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.changed.notify_waiters();
    }

    /// The state's generation now: what [`changed_since`](Self::changed_since)
    /// waits past.
    pub(crate) fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Ready once the state changed since `generation` (G9′: a builder's
    /// waiter asks again then). Registered before the generation is read, so
    /// a change between the two still wakes it.
    pub(crate) async fn changed_since(&self, generation: u64) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.generation() != generation {
                return;
            }
            changed.await;
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Run `hook` once, between choosing the next waiter and its reservation.
    #[cfg(test)]
    pub(crate) fn before_reserve(&self, hook: impl FnOnce() + Send + 'static) {
        *self
            .before_reserve
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Box::new(hook));
    }

    /// How many waiters are in the lines.
    #[cfg(test)]
    pub(crate) fn waiters(&self) -> usize {
        let state = self.state();
        state.live.len() + state.backfill.len()
    }

    /// One grant pass of a task with a batch of each kind it has ready and a
    /// slot to run (G9): the permit and the reservation of the batch G4 gives
    /// it, if any, and every refusal the budget gave it. With no waiter in
    /// either line (one task, as in slice 6a) this is one hold of the gate's
    /// lock: the pass's own batches stand where joining would put them, at
    /// the front of empty lines, so G4 picks between them, G5 asks the
    /// budget (a refusal hands the permit to the other kind, without moving
    /// the count), and no one is behind (G6); nothing joins, watches or
    /// wakes. Otherwise each batch joins its line, is asked once, and leaves.
    pub(crate) fn pass(
        self: &Arc<Self>,
        live: Option<Vec<(IndexName, usize)>>,
        backfill: Option<Vec<(IndexName, usize)>>,
    ) -> Passed {
        let mut state = self.state();
        if state.is_waiting() {
            drop(state);
            return self.pass_in_lines(live, backfill);
        }
        let mut passed = Passed::default();
        let (mut live, mut backfill) = (live, backfill);
        while state.free > 0 {
            let contested = live.is_some() && backfill.is_some();
            let Some(work) = state.turn(live.is_some(), backfill.is_some()) else {
                break;
            };
            let parts = match work {
                Work::Live => live.take(),
                Work::Backfill => backfill.take(),
            }
            .unwrap_or_default();
            // Nothing to reserve (no budget counts these documents) is
            // always admitted and adds nothing: no budget lock for it.
            let reserved = if parts.is_empty() {
                Ok(Vec::new())
            } else {
                self.budget.reserve_behind(work, &parts, false)
            };
            match reserved {
                Ok(reserved) => {
                    if contested {
                        state.contested += 1;
                    }
                    state.free -= 1;
                    drop(state);
                    passed.granted = Some((
                        work,
                        Permit {
                            gate: Arc::clone(self),
                        },
                        reserved,
                    ));
                    return passed;
                }
                Err(refusal) => passed.refused.push((work, refusal)),
            }
        }
        passed
    }

    /// [`pass`](Self::pass) beside waiters: each batch joins its line, is
    /// asked once (the live one again after the backfill one, should a
    /// refusal of the backfill batch have moved the offer on to it), and
    /// leaves before the pass returns.
    fn pass_in_lines(
        self: &Arc<Self>,
        live: Option<Vec<(IndexName, usize)>>,
        backfill: Option<Vec<(IndexName, usize)>>,
    ) -> Passed {
        let mut live = live.map(|parts| self.join(Work::Live, parts));
        let mut backfill = backfill.map(|parts| self.join(Work::Backfill, parts));
        let mut passed = Passed::default();
        for work in [Work::Live, Work::Backfill, Work::Live] {
            let waiter = match work {
                Work::Live => live.as_mut(),
                Work::Backfill => backfill.as_mut(),
            };
            let Some(waiter) = waiter else { continue };
            match waiter.try_grant() {
                Asked::Granted(permit, reserved) => {
                    passed.granted = Some((work, permit, reserved));
                    return passed;
                }
                Asked::Refused(refusal) => passed.refused.push((work, refusal)),
                Asked::NotNow(_) => {}
            }
        }
        passed
    }

    /// Join the back of `work`'s line, to reserve `parts` from the gate's
    /// budget when offered a permit (G2). The waiter watches the budget until
    /// it leaves the line, granted or dropped (G3, G8).
    pub(crate) fn join(self: &Arc<Self>, work: Work, parts: Vec<(IndexName, usize)>) -> Waiter {
        self.join_ranked(work, parts, UNRANKED)
    }

    /// [`join`](Self::join) with a rank from the start (G4″).
    pub(crate) fn join_ranked(
        self: &Arc<Self>,
        work: Work,
        parts: Vec<(IndexName, usize)>,
        rank: u64,
    ) -> Waiter {
        #[cfg(test)]
        JOINS.with(|joins| joins.set(joins.get() + 1));
        let id = {
            let mut state = self.state();
            let id = state.next_id;
            state.next_id += 1;
            self.budget.watch();
            state.line_mut(work).push_back(Waiting {
                id,
                first: false,
                rank,
                refused: None,
                behind: false,
                claims: false,
            });
            id
        };
        self.notify_changed();
        Waiter {
            gate: Arc::clone(self),
            work,
            id,
            parts,
            first: false,
            rank,
            granted: false,
        }
    }

    /// Wait in `work`'s line for a permit and a reservation of `parts` from
    /// the gate's budget (G2–G8), asked when the permit is offered, behind an
    /// older waiter the limit refused if there is one (G6). Refused, the
    /// waiter keeps its place until a release or the waiters ahead let it be
    /// asked again (G3, G5). Dropping the future leaves the line (G8).
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the index tasks of ADR 0012 stage 8a's 6b wait here"
        )
    )]
    pub(crate) async fn acquire(
        self: &Arc<Self>,
        work: Work,
        parts: &[(IndexName, usize)],
    ) -> (Permit, Vec<Reservation>) {
        let mut waiter = self.join(work, parts.to_vec());
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let standing = match waiter.try_grant() {
                Asked::Granted(permit, reserved) => return (permit, reserved),
                Asked::Refused(refusal) => Some(refusal.generation),
                Asked::NotNow(standing) => standing,
            };
            match standing {
                Some(generation) => {
                    tokio::select! {
                        () = &mut changed => {}
                        () = self.budget.released_since(generation) => {}
                    }
                }
                None => changed.await,
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
