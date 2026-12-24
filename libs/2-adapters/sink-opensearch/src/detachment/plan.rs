//! What the OpenSearch sink does to its meta documents, as pure functions
//! over the documents' values (the review of the closing round, item 1): the
//! seed marker (`{hash_alias}`), the detach record (`detach:{hash_alias}`,
//! or its tombstone) and the generations behind the hash alias. Each
//! operation reads what is kept and answers a [`Plan`]: the writes to make,
//! in order, and the generations to delete. The sink's HTTP code reads the
//! documents, asks for the plan and sends it, each write conditional on the
//! version read; `meta::memory` (feature `testing`) runs the same plans over an
//! in-memory meta index for the tests of the engine and the daemon, so the
//! stand-ins can never decide differently from the sink.
//!
//! Stamps are not part of a plan: the writer of each document adds the
//! caller's, so no whole write can go out without one.
//!
//! Five rules hold for every plan (the review of the closing round, A and E;
//! of round 13, F; of #498, round 2, B1; issue #515):
//!
//! - **A gap is dropped only by the seed of a generation created after it**
//!   (the review of round 14, B-1): a marker on serving keeps its gaps; a
//!   marker moved off it keeps them in `detaching_from`; every write that
//!   rewrites the marker whole carries them. A seed of a generation created
//!   since holds everything and drops them ([`seeded`]); a seed of the
//!   generation the alias already served keeps them, since a backfill writes
//!   only the rows that exist and a row deleted in a gap keeps its document
//!   there. So a gap on the generation reads see is cleared by a rebuild into
//!   a new generation ([`reindex_moves`]), never by a backfill in place.
//! - **A backfill never goes in place into a generation reads saw while the
//!   lane dropped changes** (issue #515): the rule above, for a detach on a
//!   sink that can rebuild, whose rebuild goes into a generation created
//!   after the drop. So a record names where reads stand: a rebuild and a
//!   demotion write its `serving` from the generation the alias serves
//!   ([`begin_rebuild`], [`demote`]), never a copy of the field read, since
//!   a seed killed past its alias move dropped the generation it named. And
//!   a marker the record doesn't place is judged against the alias
//!   ([`may_be_on_serving_beside_a_record`]): on the generation reads see it
//!   is on serving, never a rebuild's own, so a rebuilding record beside it
//!   is detached again.
//! - **No plan deletes the generation the hash alias serves**, whatever the
//!   record says it served: a seed since may have moved the alias.
//! - **The marker's `uuid` always names the generation in its
//!   `active_generation`, or is absent**, and so do its `seeded` and `walked`:
//!   they describe that generation alone. A marker put on another generation
//!   than the one they were read for (a put-back, a live-only demotion) takes
//!   them only from a place that names that generation: the marker itself
//!   standing there, or a `detaching_from` whose uuid is that generation's
//!   live one (a number is taken again once a detach or a hand deletion
//!   freed it, so a number alone proves nothing). A uuid naming another
//!   generation reads as "not the one flusso created" at the next
//!   `ensure_index`, which deletes the generation: the one reads see, for a
//!   demotion.
//! - **What a read reports describes the documents as the read left them**
//!   ([`reading`]): a read that puts the marker back answers as a second
//!   read of what it put back would, so nothing a read does hides what the
//!   documents now say (a marker put back on a rebuild's generation is a
//!   rebuild nothing recorded).
//!
//! ```
//! use serde_json::json;
//! use sink_opensearch::meta::{Kept, Step, detach};
//!
//! let marker = json!({ "active_generation": 3, "seeded": true, "uuid": "u3" });
//! let kept = Kept { marker: Some(&marker), record: None, serving: Some(3), serving_uuid: None, generations: &[3], now: "t" };
//! let plan = detach(&kept, &sink::Detach::new("blocked")).unwrap();
//! assert!(matches!(plan.steps.first(), Some(Step::Marker(_))));
//! ```

use serde_json::{Value, json};
use sink::{Detach, Detachment, MarkerAt, RecordVersion};

use super::{FORGOTTEN, gaps_value, generation_of, marker_at, read_gaps, read_record, read_stamp};

/// What a plan reads: the documents kept and the generations behind the hash
/// alias.
#[derive(Debug, Clone, Copy)]
pub struct Kept<'a> {
    /// The seed marker, as read.
    pub marker: Option<&'a Value>,
    /// The detach record, or its tombstone, as read.
    pub record: Option<&'a Value>,
    /// The generation the hash alias holds, which reads see.
    pub serving: Option<u64>,
    /// The `index.uuid` of `serving`, when the plan needs it (a live-only
    /// demotion puts the marker back there): what proves a document read
    /// describes that generation, since a number can be taken again.
    pub serving_uuid: Option<&'a str>,
    /// Every generation that exists.
    pub generations: &'a [u64],
    /// The wall clock now, as the record's `since` and `last_attempt` keep it.
    pub now: &'a str,
}

/// One write of a plan.
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// Delete this generation; a refusal fails the plan.
    Delete(u64),
    /// Write the marker whole, conditional on the marker read.
    Marker(Value),
    /// Write the record (or its tombstone) whole, conditional on the record
    /// read.
    Record(Value),
}

/// The writes an operation makes, in order, then the generations it deletes
/// best effort (one left behind is deleted by a later rebuild, R9).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// The writes, in order: a failed one stops the plan, and the writes
    /// before it stay.
    pub steps: Vec<Step>,
    /// The generations deleted once every step is done, each failure only
    /// warned about.
    pub best_effort: Vec<u64>,
}

impl Kept<'_> {
    /// The record read, unless it is a tombstone.
    fn live_record(&self) -> Option<&Value> {
        self.record.filter(|record| !is_tombstone(record))
    }

    /// Every generation but `keep` and the one the alias serves: what a
    /// rebuild or a demotion deletes.
    fn unserved_but(&self, keep: Option<u64>) -> Vec<u64> {
        self.generations
            .iter()
            .copied()
            .filter(|generation| Some(*generation) != keep && Some(*generation) != self.serving)
            .collect()
    }

    /// One past every generation left once `deleted` are gone.
    fn next_after(&self, deleted: &[u64]) -> u64 {
        self.generations
            .iter()
            .filter(|generation| !deleted.contains(generation))
            .max()
            .map_or(1, |highest| highest + 1)
    }
}

/// Whether `record` is a forgotten record's tombstone.
pub fn is_tombstone(record: &Value) -> bool {
    record.get("state").and_then(Value::as_str) == Some(FORGOTTEN)
}

/// The documents read, as a [`Detachment`]: the record (a tombstone reads
/// as none, its stamp and version kept), where the marker stands against
/// it, the gaps, both stamps. `version` is the record's as read.
pub fn read(marker: Option<&Value>, record: Option<&Value>, version: Option<&str>) -> Detachment {
    let mut kept = Detachment::default();
    if let Some(found) = record {
        kept.record_stamp = read_stamp(found);
        kept.version = version.map(RecordVersion::new);
    }
    kept.marker_stamp = marker.and_then(read_stamp);
    if let Some(record) = record.filter(|record| !is_tombstone(record)) {
        let serving = record.get("serving").and_then(Value::as_u64);
        kept.marker = marker
            .and_then(|marker| marker_at(marker, serving))
            .map(|at| {
                // A marker carrying `detaching_from` was moved off what reads
                // saw, whatever its number: a generation deleted from under it
                // lets the next one take the same number (the closing round's
                // sweep). Never on serving, so no reattach adds a gap beside it.
                match (at, marker.is_some_and(is_moved)) {
                    (MarkerAt::Serving { seeded }, true) => MarkerAt::Newer { seeded },
                    _ => at,
                }
            });
        kept.attempts = record.get("attempts").and_then(Value::as_u64);
        kept.through = record
            .get("through")
            .and_then(Value::as_str)
            .map(str::to_owned);
        kept.record = Some(read_record(record));
    }
    kept.gaps = marker.map(read_gaps).unwrap_or_default();
    kept
}

/// A read of the records, decided on the documents as it leaves them: the
/// marker put back ([`put_back`]) when a detach left it half moved, else as
/// read. The sink asks the alias only when [`Reading::asks_serving`] says,
/// writes [`Reading::put_back`], and completes the read with
/// [`Reading::serving`].
#[derive(Debug)]
pub struct Reading {
    detachment: Detachment,
    /// The marker to write back, conditionally on the marker read.
    pub put_back: Option<Value>,
    asks: Option<Ask>,
}

/// Why a read needs the generation the alias serves, and the generation the
/// marker it left names.
#[derive(Debug, Clone, Copy)]
enum Ask {
    /// The marker may be a rebuild nothing recorded
    /// ([`may_be_unrecorded_rebuild`]).
    Unrecorded(u64),
    /// The marker is off the generation the record names
    /// ([`may_be_on_serving_beside_a_record`]).
    BesideRecord(u64),
}

impl Reading {
    /// The generation the marker left names, when the read needs the
    /// generation the alias serves: a rebuild nothing recorded
    /// ([`may_be_unrecorded_rebuild`]), or a marker a record doesn't place
    /// ([`may_be_on_serving_beside_a_record`]). Otherwise the read costs no
    /// alias request.
    pub fn asks_serving(&self) -> Option<u64> {
        self.asks.map(|ask| match ask {
            Ask::Unrecorded(generation) | Ask::BesideRecord(generation) => generation,
        })
    }

    /// What the read reports, given the generation the alias serves (`None`
    /// when it was not asked, or serves nothing).
    pub fn serving(mut self, serving: Option<u64>) -> Detachment {
        match self.asks {
            Some(Ask::Unrecorded(marker)) => {
                self.detachment.unrecorded_rebuild =
                    serving.is_some_and(|serving| serving != marker);
            }
            // On the generation reads see: a rebuild's own generation never
            // is one, whatever the record says it served (#515).
            Some(Ask::BesideRecord(marker)) if serving == Some(marker) => {
                self.detachment.marker = Some(MarkerAt::Serving { seeded: false });
            }
            _ => {}
        }
        self.detachment
    }
}

/// The records read (`marker`, `record`, the record's `version`), as a read
/// leaves them: see [`Reading`].
pub fn reading(marker: Option<&Value>, record: Option<&Value>, version: Option<&str>) -> Reading {
    let mut detachment = read(marker, record, version);
    let shape = Kept {
        marker,
        record,
        serving: None,
        serving_uuid: None,
        generations: &[],
        now: "",
    };
    let mut doc = None;
    match put_back(&shape) {
        Ok(None) => {}
        Ok(Some((back, generation))) => {
            detachment.restored = Some(generation);
            detachment.gaps = read_gaps(&back);
            doc = Some(back);
        }
        Err(why) => detachment.unreadable_marker = Some(why),
    }
    let left = doc.as_ref().or(marker);
    let generation =
        left.and_then(|marker| marker.get("active_generation").and_then(Value::as_u64));
    let asks = if may_be_unrecorded_rebuild(left, record) {
        generation.map(Ask::Unrecorded)
    } else if may_be_on_serving_beside_a_record(left, record) {
        generation.map(Ask::BesideRecord)
    } else {
        None
    };
    Reading {
        detachment,
        put_back: doc,
        asks,
    }
}

/// The read's put-back (H5): a marker a detach moved (`detaching_from`)
/// with no record beside it goes back on the generation it came from, as it
/// was. `Ok(None)`: nothing to put back; `Err`: a `detaching_from` this
/// version can't read, put back nowhere (O24). The marker, and the
/// generation it is put back on.
pub fn put_back(kept: &Kept<'_>) -> Result<Option<(Value, u64)>, String> {
    if kept.live_record().is_some() {
        return Ok(None);
    }
    let Some(from) = kept
        .marker
        .and_then(|marker| marker.get("detaching_from"))
        .filter(|from| !from.is_null())
    else {
        return Ok(None);
    };
    let generation = generation_of(from)?;
    let mut doc = json!({
        "active_generation": generation,
        "seeded": from.get("seeded").and_then(Value::as_bool).unwrap_or(false),
    });
    if let Some(fields) = doc.as_object_mut() {
        if let Some(uuid) = from.get("uuid").and_then(Value::as_str) {
            fields.insert("uuid".to_owned(), Value::from(uuid));
        }
        if let Some(walked) = from.get("walked").filter(|walked| !walked.is_null()) {
            fields.insert("walked".to_owned(), walked.clone());
        }
        if let Some(loading) = loading_of(from) {
            fields.insert("loading".to_owned(), loading);
        }
        if let Some(gaps) = kept.marker.and_then(gaps_to_restore) {
            fields.insert("gaps".to_owned(), gaps);
        }
    }
    Ok(Some((doc, generation)))
}

/// A detach (R4): d2b, the marker moved past every generation unless the
/// detach is live only or a detach moved it already; d2a, the record; d2c,
/// every generation but the serving one, best effort.
pub fn detach(kept: &Kept<'_>, detach: &Detach) -> Result<Plan, String> {
    let mut plan = Plan::default();
    if !detach.live_only
        && let Some(marker) = kept.marker
        && marker.get("detaching_from").is_none_or(Value::is_null)
    {
        plan.steps.push(Step::Marker(json!({
            "active_generation": kept.next_after(&[]),
            "seeded": false,
            "walked": null,
            "uuid": null,
            "detaching_from": detaching_from(marker),
        })));
    }
    plan.steps.push(Step::Record(record_body(
        detach,
        kept.serving,
        kept.record,
        kept.now,
    )?));
    if let Some(serving) = kept.serving {
        plan.best_effort = kept
            .generations
            .iter()
            .copied()
            .filter(|generation| *generation != serving)
            .collect();
    }
    Ok(plan)
}

/// r1 of a rebuild: every generation but the record's `serving` (and the one
/// the alias serves) deleted, the marker moved past every generation left
/// (`detaching_from` kept, or made from the marker with its gaps), and the
/// record `rebuilding`, not live only, with one more attempt, which is
/// answered, naming the generation the alias serves.
pub fn begin_rebuild(kept: &Kept<'_>) -> Result<(Plan, u64), String> {
    let Some(record) = kept.live_record() else {
        return Err("it has no detach record to rebuild from".to_owned());
    };
    let serving = record.get("serving").and_then(Value::as_u64);
    let deleted = kept.unserved_but(serving);
    let mut steps: Vec<Step> = deleted.iter().copied().map(Step::Delete).collect();
    steps.push(Step::Marker(moved_past(kept, &deleted)));
    let attempts = record.get("attempts").and_then(Value::as_u64).unwrap_or(0) + 1;
    let mut body = record.clone();
    if let Some(fields) = body.as_object_mut() {
        name_serving(fields, kept);
        fields.insert("state".to_owned(), Value::from("rebuilding"));
        // A rebuild is begun only where the sink can rebuild: whatever the
        // detach said, the record is no longer live only (E).
        fields.insert("live_only".to_owned(), Value::from(false));
        fields.insert("attempts".to_owned(), Value::from(attempts));
        fields.insert("last_attempt".to_owned(), Value::from(kept.now));
    }
    steps.push(Step::Record(body));
    Ok((
        Plan {
            steps,
            best_effort: Vec::new(),
        },
        attempts,
    ))
}

/// A rebuild put back to detached (O26, R14): every generation but the
/// record's `serving` (and the one the alias serves) deleted, the marker
/// moved past every generation, or, `live_only`, back on the generation the
/// alias serves as `detaching_from` says it was, its gaps with it; the record
/// `detached`, naming the generation the alias serves. `None` with no
/// record: nothing to demote.
pub fn demote(kept: &Kept<'_>, live_only: bool) -> Option<Plan> {
    let record = kept.live_record()?;
    let recorded = record.get("serving").and_then(Value::as_u64);
    let deleted = recorded
        .map(|recorded| kept.unserved_but(Some(recorded)))
        .unwrap_or_default();
    let mut steps: Vec<Step> = deleted.iter().copied().map(Step::Delete).collect();
    if live_only {
        // Back on what reads see: the alias's generation, or the record's
        // when no alias was read.
        if let Some(serving) = kept.serving.or(recorded) {
            steps.push(Step::Marker(restored(kept, serving)));
        }
    } else {
        steps.push(Step::Marker(moved_past(kept, &deleted)));
    }
    let mut body = record.clone();
    if let Some(fields) = body.as_object_mut() {
        name_serving(fields, kept);
        fields.insert("state".to_owned(), Value::from("detached"));
        if live_only {
            fields.insert("live_only".to_owned(), Value::from(true));
        }
    }
    steps.push(Step::Record(body));
    Some(Plan {
        steps,
        best_effort: Vec::new(),
    })
}

/// The record's `serving` set to the generation the alias serves, when it
/// was read: a seed may have moved the alias since the record was written,
/// dropping the generation it named (#515). With no alias read, the record
/// keeps what it said.
fn name_serving(fields: &mut serde_json::Map<String, Value>, kept: &Kept<'_>) {
    if let Some(serving) = kept.serving {
        fields.insert("serving".to_owned(), Value::from(serving));
    }
}

/// A record's tombstone, written over it on the version read.
pub fn tombstone() -> Value {
    json!({ "state": FORGOTTEN })
}

/// The marker written whole: `generation`, seeded or not, its `uuid` once
/// the generation exists.
pub fn whole_marker(generation: u64, seeded: bool, uuid: Option<&str>) -> Value {
    let mut doc = json!({ "active_generation": generation, "seeded": seeded });
    if let (Some(uuid), Some(fields)) = (uuid, doc.as_object_mut()) {
        fields.insert("uuid".to_owned(), Value::from(uuid));
    }
    doc
}

/// The marker written whole on `generation`, unseeded, for a write that is
/// not a seed (a generation created, a reindex): it keeps the gaps and the
/// `detaching_from` of `current`, the marker read (A).
pub fn rewritten(current: Option<&Value>, generation: u64, uuid: Option<&str>) -> Value {
    let mut doc = whole_marker(generation, false, uuid);
    if let (Some(current), Some(fields)) = (current, doc.as_object_mut()) {
        for key in ["gaps", "gap", "detaching_from"] {
            if let Some(value) = current.get(key).filter(|value| !value.is_null()) {
                fields.insert(key.to_owned(), value.clone());
            }
        }
    }
    doc
}

/// The marker the seed of `generation` writes, seeded, with its `uuid`.
/// `in_place`: the alias already served `generation`, which existed during
/// the gaps `current` keeps, so they stay (B-1); else none (a generation
/// created after them holds everything).
pub fn seeded(
    current: Option<&Value>,
    generation: u64,
    uuid: Option<&str>,
    in_place: bool,
) -> Value {
    let mut doc = whole_marker(generation, true, uuid);
    if in_place && let (Some(current), Some(fields)) = (current, doc.as_object_mut()) {
        for key in ["gaps", "gap"] {
            if let Some(value) = current.get(key).filter(|value| !value.is_null()) {
                fields.insert(key.to_owned(), value.clone());
            }
        }
    }
    doc
}

/// Whether a reindex moves `marker` to a new generation: a seeded one
/// always; an unseeded one only when it keeps a gap on the generation the
/// alias serves (`serving`), which a backfill in place would seed over (B-1).
/// Otherwise a rebuild is already pending (or the first backfill is under
/// way), and staging another generation would orphan it.
pub fn reindex_moves(marker: Option<&Value>, serving: Option<u64>) -> bool {
    let Some(marker) = marker else {
        return false;
    };
    let seeded = marker
        .get("seeded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let on_serving =
        serving.is_some() && marker.get("active_generation").and_then(Value::as_u64) == serving;
    seeded || (on_serving && !read_gaps(marker).is_empty())
}

/// Whether the documents read may be a rebuild nothing recorded, before the
/// alias is asked: no record (a tombstone counts as none), and an unseeded
/// marker no detach moved, past the first generation. A rebuild's marker
/// names a generation past every one that existed (the reindex's
/// `next_after`), so past the one reads see; a marker on the first
/// generation names no rebuild. Only then does a read ([`Reading`]) need
/// the generation the alias serves: a seeded index, or one on its first
/// generation (a first backfill, a `backfill = false` sink that was never
/// rebuilt), costs no read of it (the review of #498, M1).
pub fn may_be_unrecorded_rebuild(marker: Option<&Value>, record: Option<&Value>) -> bool {
    let Some(marker) = marker else {
        return false;
    };
    let seeded = marker
        .get("seeded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let past_the_first = marker
        .get("active_generation")
        .and_then(Value::as_u64)
        .is_some_and(|generation| generation > 1);
    record.is_none_or(is_tombstone) && !seeded && !is_moved(marker) && past_the_first
}

/// Whether the documents read may be a marker on the generation reads see
/// that the record places elsewhere, before the alias is asked (issue
/// #515): a record, and an unseeded marker no detach moved, off the
/// generation the record names. A record's `serving` is where reads stood
/// when it was written; a seed killed past its alias move moves them, and a
/// live-only demotion killed after its put-back leaves such a marker on the
/// generation they moved to. Judged against the record alone, that marker
/// reads as a rebuild's own generation, which a backfill seeds in place.
/// A seeded marker (a finished rebuild, by the marker alone), a moved one
/// (still a rebuild's, wherever its number stands) and one on the record's
/// generation cost no read of the alias.
pub fn may_be_on_serving_beside_a_record(marker: Option<&Value>, record: Option<&Value>) -> bool {
    let (Some(marker), Some(record)) = (marker, record.filter(|record| !is_tombstone(record)))
    else {
        return false;
    };
    let seeded = marker
        .get("seeded")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let generation = marker.get("active_generation").and_then(Value::as_u64);
    let named = record.get("serving").and_then(Value::as_u64);
    !seeded && !is_moved(marker) && generation.is_some() && generation != named
}

/// The partial update of the marker's gaps (an earlier single `gap` nulled).
pub fn gaps_update(gaps: &[sink::Gap]) -> Value {
    json!({ "gaps": gaps_value(gaps), "gap": null })
}

/// The marker moved past every generation left once `deleted` are gone,
/// unseeded, with no checkpoint and no uuid, keeping its `detaching_from`,
/// or, over a marker no detach moved, making it (the gaps go with it, A).
fn moved_past(kept: &Kept<'_>, deleted: &[u64]) -> Value {
    let detaching_from = match kept.marker {
        Some(marker) => match marker.get("detaching_from").filter(|from| !from.is_null()) {
            // Kept, with every gap the marker keeps in either place (m-1).
            Some(from) => {
                let mut from = from.clone();
                if let (Some(fields), Some(gaps)) = (from.as_object_mut(), gaps_to_restore(marker))
                {
                    fields.insert("gaps".to_owned(), gaps);
                }
                from
            }
            None => detaching_from(marker),
        },
        None => Value::Null,
    };
    json!({
        "active_generation": kept.next_after(deleted),
        "seeded": false,
        "walked": null,
        "uuid": null,
        "detaching_from": detaching_from,
    })
}

/// The marker back on `serving` (R14, rule 3): with the seeded state and
/// uuid of a place that provably describes `serving`, else unseeded with no
/// uuid. The marker itself standing on `serving` is that place, unless its
/// uuid names another generation than the live one; a `detaching_from`
/// naming `serving` is that place only when its uuid is the live one (its
/// number may have been taken again since: a detach deletes the generation
/// it moved off, a rebuild takes the number; the review of #498, round 3).
/// The next `ensure_index` records the live uuid; unseeded costs a
/// `backfill = false` sink nothing, and a sink turned back to
/// `backfill = true` backfills the generation the gaps hole. The gaps come
/// back from both places (A): they are positions of the index's own source,
/// whichever generation held them, so keeping them only refuses more.
fn restored(kept: &Kept<'_>, serving: u64) -> Value {
    let names = |doc: &Value, key: &str| doc.get(key).and_then(Value::as_u64) == Some(serving);
    fn uuid(doc: &Value) -> Option<&str> {
        doc.get("uuid").and_then(Value::as_str)
    }
    let live = kept.serving_uuid;
    let own = kept
        .marker
        .filter(|marker| names(marker, "active_generation"))
        .filter(|marker| match (uuid(marker), live) {
            (Some(recorded), Some(live)) => recorded == live,
            _ => true,
        });
    let from = own.or_else(|| {
        kept.marker
            .and_then(|marker| marker.get("detaching_from"))
            .filter(|from| !from.is_null() && names(from, "generation"))
            .filter(|from| live.is_some() && uuid(from) == live)
    });
    let mut doc = json!({
        "active_generation": serving,
        "seeded": from.and_then(|from| from.get("seeded")).and_then(Value::as_bool).unwrap_or(false),
    });
    if let Some(fields) = doc.as_object_mut() {
        if let Some(uuid) = from.and_then(uuid) {
            fields.insert("uuid".to_owned(), Value::from(uuid));
        }
        if let Some(loading) = from.and_then(loading_of) {
            fields.insert("loading".to_owned(), loading);
        }
        if let Some(gaps) = kept.marker.and_then(gaps_to_restore) {
            fields.insert("gaps".to_owned(), gaps);
        }
    }
    doc
}

/// What a marker, or a `detaching_from`, keeps of its generation's loading
/// settings (`backfill_tuning`). It goes wherever the marker goes back on
/// that generation: a generation whose baseline is gone would be seeded with
/// its loading settings on and no check of its shards.
fn loading_of(doc: &Value) -> Option<Value> {
    doc.get("loading")
        .filter(|loading| !loading.is_null())
        .cloned()
}

/// Every gap a marker keeps, in `detaching_from` and its own, each once.
/// One drop kept in both places, open in one (`to` unknown) and settled in
/// the other, is kept open (m-2): an open gap refuses everything from its
/// start, a superset of the settled one, and the next read while the slot is
/// held settles it again at where the lane stands, which still covers what
/// was dropped. Two settled ends of one start are both kept: positions are
/// the source's text, which a plan can't order. `None` for none.
fn gaps_to_restore(marker: &Value) -> Option<Value> {
    let mut gaps = marker
        .get("detaching_from")
        .filter(|from| !from.is_null())
        .map(read_gaps)
        .unwrap_or_default();
    for gap in read_gaps(marker) {
        let same_start = gaps
            .iter()
            .position(|kept| kept.from == gap.from && (kept.to.is_none() || gap.to.is_none()));
        match same_start {
            Some(at) => {
                if let Some(kept) = gaps.get_mut(at) {
                    kept.to = None;
                }
            }
            None if !gaps.contains(&gap) => gaps.push(gap),
            None => {}
        }
    }
    (!gaps.is_empty()).then(|| gaps_value(&gaps))
}

/// Whether `marker` carries a `detaching_from`: a detach moved it.
fn is_moved(marker: &Value) -> bool {
    marker
        .get("detaching_from")
        .is_some_and(|from| !from.is_null())
}

/// What a marker moved off the serving generation keeps of itself, to come
/// back as it was: generation, seeded, uuid, checkpoint, gaps.
fn detaching_from(marker: &Value) -> Value {
    let mut from = json!({
        "generation": marker.get("active_generation"),
        "seeded": marker.get("seeded").and_then(Value::as_bool).unwrap_or(false),
        "uuid": marker.get("uuid"),
        "walked": marker.get("walked"),
        "gaps": gaps_value(&read_gaps(marker)),
    });
    if let (Some(loading), Some(fields)) = (loading_of(marker), from.as_object_mut()) {
        fields.insert("loading".to_owned(), loading);
    }
    from
}

/// The detach record to write: a fresh one, or `read` brought to `detached`,
/// keeping its attempts and its `through`, and its `since` when it was
/// already detached. A tombstone read keeps nothing.
pub(crate) fn record_body(
    detach: &Detach,
    serving: Option<u64>,
    read: Option<&Value>,
    now: &str,
) -> Result<Value, String> {
    let read = read.filter(|found| !is_tombstone(found));
    let kept = |key: &str| {
        read.and_then(|found| found.get(key))
            .cloned()
            .unwrap_or(Value::Null)
    };
    let was_detached = read
        .and_then(|found| found.get("state"))
        .and_then(Value::as_str)
        == Some("detached");
    let since = if was_detached && !kept("since").is_null() {
        kept("since")
    } else {
        Value::from(now)
    };
    let refused_keys = serde_json::to_string(&detach.refused_keys)
        .map_err(|e| format!("the refused keys can't be written: {e}"))?;
    // A record already there, detached or rebuilding, keeps where its first
    // detach began: the serving generation lacks every change from there, so
    // a reattach's gap starts there (round 12's sweep; a rebuild given up is
    // no seed, this round's).
    let through = match &detach.through {
        Some(through) if read.is_none() => Value::from(through.as_str()),
        _ => kept("through"),
    };
    Ok(json!({
        "state": "detached",
        "live_only": detach.live_only,
        "serving": serving,
        "why": detach.why,
        "refused_keys": refused_keys,
        "attempts": kept("attempts").as_u64().unwrap_or(0),
        "last_attempt": kept("last_attempt"),
        "since": since,
        "through": through,
    }))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    const GAPS: &str = r#"[{"from": "0/10", "to": "0/20"}]"#;

    fn gaps() -> Value {
        serde_json::from_str(GAPS).unwrap()
    }

    fn kept<'a>(
        marker: &'a Value,
        record: Option<&'a Value>,
        serving: u64,
        generations: &'a [u64],
    ) -> Kept<'a> {
        Kept {
            marker: Some(marker),
            record,
            serving: Some(serving),
            serving_uuid: None,
            generations,
            now: "now",
        }
    }

    fn record(state: &str, live_only: bool, serving: u64) -> Value {
        json!({ "state": state, "live_only": live_only, "serving": serving, "attempts": 0 })
    }

    fn markers(plan: &Plan) -> Vec<&Value> {
        plan.steps
            .iter()
            .filter_map(|step| match step {
                Step::Marker(doc) => Some(doc),
                _ => None,
            })
            .collect()
    }

    fn records(plan: &Plan) -> Vec<&Value> {
        plan.steps
            .iter()
            .filter_map(|step| match step {
                Step::Record(doc) => Some(doc),
                _ => None,
            })
            .collect()
    }

    /// Every gap the marker `doc` keeps, wherever it keeps them.
    fn kept_gaps(doc: &Value) -> Vec<sink::Gap> {
        let mut found = read_gaps(doc);
        if let Some(from) = doc.get("detaching_from").filter(|from| !from.is_null()) {
            found.extend(read_gaps(from));
        }
        found
    }

    /// The review of the closing round, A: every marker a plan writes keeps
    /// the gaps of the marker read, on serving or in `detaching_from`; only
    /// the seed's [`whole_marker`] has none.
    #[test]
    fn only_the_seed_drops_the_gaps() {
        let on_serving =
            json!({ "active_generation": 3, "seeded": true, "uuid": "u3", "gaps": gaps() });
        let moved = json!({
            "active_generation": 4, "seeded": false,
            "detaching_from": { "generation": 3, "seeded": true, "uuid": "u3", "gaps": gaps() },
        });
        let want = read_gaps(&json!({ "gaps": gaps() }));
        for (name, marker) in [("on serving", &on_serving), ("moved", &moved)] {
            for live_only in [false, true] {
                let detached = record("detached", live_only, 3);
                let rebuilding = record("rebuilding", live_only, 3);
                let generations = [3, 4];
                let plans = [
                    (
                        "detach",
                        detach(
                            &kept(marker, None, 3, &generations),
                            &Detach::new("x").live_only(live_only),
                        )
                        .unwrap(),
                    ),
                    (
                        "rebuild",
                        begin_rebuild(&kept(marker, Some(&detached), 3, &generations))
                            .unwrap()
                            .0,
                    ),
                    (
                        "demotion",
                        demote(&kept(marker, Some(&rebuilding), 3, &generations), live_only)
                            .unwrap(),
                    ),
                ];
                for (what, plan) in plans {
                    for doc in markers(&plan) {
                        assert_eq!(
                            kept_gaps(doc),
                            want,
                            "{what} over a marker {name}, live only {live_only}: {doc}"
                        );
                    }
                }
            }
            assert_eq!(kept_gaps(&rewritten(Some(marker), 5, None)), want, "{name}");
        }
        let (put, _) = put_back(&kept(&moved, None, 3, &[3, 4])).unwrap().unwrap();
        assert_eq!(read_gaps(&put), want);
        assert!(kept_gaps(&whole_marker(5, true, None)).is_empty());
    }

    /// A marker that goes back on a generation that loads (`backfill_tuning`)
    /// keeps its baseline: a detach carries it in `detaching_from`, the
    /// put-back and a live-only demotion restore it. A generation created
    /// anew gets none of an earlier one's.
    #[test]
    fn a_marker_put_back_on_a_loading_generation_keeps_its_baseline() {
        let loading = json!({ "generation": 1, "primary_terms": [1], "lost": false });
        let marker = json!({
            "active_generation": 1, "seeded": false, "uuid": "u1", "loading": loading,
        });
        let plan = detach(&kept(&marker, None, 1, &[1]), &Detach::new("x")).unwrap();
        let moved = markers(&plan)[0].clone();
        assert_eq!(moved["detaching_from"]["loading"], loading);
        assert_eq!(
            moved.get("loading"),
            None,
            "the generation it moved to has none"
        );

        let (put, generation) = put_back(&kept(&moved, None, 1, &[1])).unwrap().unwrap();
        assert_eq!((generation, &put["loading"]), (1, &loading));

        let detached = record("detached", false, 1);
        let mut demoting = kept(&moved, Some(&detached), 1, &[1]);
        demoting.serving_uuid = Some("u1");
        let demoted = demote(&demoting, true).unwrap();
        assert_eq!(markers(&demoted)[0]["loading"], loading);
        let own = demote(&kept(&marker, Some(&detached), 1, &[1]), true).unwrap();
        assert_eq!(markers(&own)[0]["loading"], loading);

        assert_eq!(rewritten(Some(&marker), 1, None).get("loading"), None);
        let plain = json!({ "active_generation": 1, "seeded": false, "uuid": "u1" });
        let plan = detach(&kept(&plain, None, 1, &[1]), &Detach::new("x")).unwrap();
        assert_eq!(markers(&plan)[0]["detaching_from"].get("loading"), None);
    }

    /// This round's sweep: a detach over a `rebuilding` record (its lane
    /// parked and detached again) keeps where the first detach began; the
    /// serving generation lacks every change from there.
    #[test]
    fn a_detach_over_a_rebuilding_record_keeps_where_the_first_began() {
        let marker = json!({ "active_generation": 4, "seeded": false, "detaching_from": { "generation": 3, "seeded": true } });
        let mut rebuilding = record("rebuilding", false, 3);
        rebuilding["through"] = json!("14");
        let plan = detach(
            &kept(&marker, Some(&rebuilding), 3, &[3, 4]),
            &Detach::new("x").through(Some("34".to_owned())),
        )
        .unwrap();
        assert_eq!(records(&plan)[0]["through"], "14");
        let fresh = detach(
            &kept(&marker, None, 3, &[3, 4]),
            &Detach::new("x").through(Some("34".to_owned())),
        )
        .unwrap();
        assert_eq!(records(&fresh)[0]["through"], "34");
    }

    /// The closing round's sweep (seed `17611438872220405175`): the serving
    /// generation deleted from under a moved marker, the rebuild's generation
    /// takes its number. The marker still carries `detaching_from`, so it
    /// reads as moved, never on serving; and gaps kept beside
    /// `detaching_from` come back with it.
    #[test]
    fn a_marker_carrying_detaching_from_is_never_on_serving() {
        let marker = json!({
            "active_generation": 1, "seeded": false,
            "detaching_from": { "generation": 1, "seeded": true, "gaps": gaps() },
            "gaps": [{ "from": "0/30", "to": "0/40" }],
        });
        let detached = record("detached", true, 1);
        let found = read(Some(&marker), Some(&detached), Some("1:1"));
        assert_eq!(found.marker, Some(MarkerAt::Newer { seeded: false }));
        let (put, _) = put_back(&kept(&marker, None, 1, &[1])).unwrap().unwrap();
        assert_eq!(read_gaps(&put).len(), 2, "{put}");
        let demoted = demote(&kept(&marker, Some(&detached), 1, &[1]), true).unwrap();
        assert_eq!(read_gaps(markers(&demoted)[0]).len(), 2, "{demoted:?}");
    }

    /// The review of the closing round, E: a rebuild begun from a live-only
    /// record is not live only.
    #[test]
    fn a_rebuild_begun_from_a_live_only_record_is_not_live_only() {
        let marker = json!({ "active_generation": 3, "seeded": true });
        let detached = record("detached", true, 3);
        let (plan, _) = begin_rebuild(&kept(&marker, Some(&detached), 3, &[3])).unwrap();
        let written = records(&plan);
        assert_eq!(written.len(), 1);
        assert_eq!(written[0]["state"], "rebuilding");
        assert_eq!(written[0]["live_only"], false);
    }

    /// The review of the closing round, E: a record naming a generation the
    /// alias left (a seed moved it, its forget failed) never has a rebuild
    /// or a demotion delete the generation the alias serves now.
    #[test]
    fn no_plan_deletes_the_generation_the_alias_serves() {
        let marker = json!({ "active_generation": 4, "seeded": true });
        let generations = [4];
        for live_only in [false, true] {
            let rebuilding = record("rebuilding", live_only, 3);
            let begun = begin_rebuild(&kept(&marker, Some(&rebuilding), 4, &generations))
                .unwrap()
                .0;
            let demoted = demote(
                &kept(&marker, Some(&rebuilding), 4, &generations),
                live_only,
            )
            .unwrap();
            for plan in [&begun, &demoted] {
                assert!(
                    !plan.steps.contains(&Step::Delete(4)),
                    "live only {live_only}: {plan:?}"
                );
            }
            if live_only {
                assert_eq!(markers(&demoted)[0]["active_generation"], 4);
            }
        }
    }

    /// The review of round 13, m-1: a rebuild over a marker carrying both
    /// `detaching_from` and gaps of its own keeps all of them.
    #[test]
    fn moving_a_moved_marker_keeps_the_gaps_of_both_places() {
        let marker = json!({
            "active_generation": 4, "seeded": false,
            "detaching_from": { "generation": 3, "seeded": true, "gaps": gaps() },
            "gaps": [{ "from": "0/30", "to": "0/40" }],
        });
        let detached = record("detached", false, 3);
        let (plan, _) = begin_rebuild(&kept(&marker, Some(&detached), 3, &[3, 4])).unwrap();
        assert_eq!(kept_gaps(markers(&plan)[0]).len(), 2, "{plan:?}");
    }

    /// The review of round 13, m-2: one drop kept settled in one place and
    /// open in the other comes back once, open; two distinct gaps both.
    #[test]
    fn a_gap_kept_settled_and_open_comes_back_once_open() {
        let marker = json!({
            "active_generation": 4, "seeded": false,
            "detaching_from": { "generation": 3, "seeded": true, "gaps": [{ "from": "0/10", "to": "0/20" }] },
            "gaps": [{ "from": "0/10", "to": null }, { "from": "0/30", "to": "0/40" }],
        });
        let (put, _) = put_back(&kept(&marker, None, 3, &[3, 4])).unwrap().unwrap();
        assert_eq!(
            read_gaps(&put),
            [
                sink::Gap {
                    from: Some("0/10".to_owned()),
                    to: None
                },
                sink::Gap {
                    from: Some("0/30".to_owned()),
                    to: Some("0/40".to_owned())
                },
            ]
        );
    }

    /// The review of round 13, F: a detach during a reindex keeps the
    /// reindex's generation (4, its uuid) in `detaching_from`; the live-only
    /// demotion puts the marker back on the alias's generation (3) with no
    /// uuid and unseeded, never generation 4's details.
    #[test]
    fn a_demotion_carries_no_details_of_another_generation() {
        let marker = json!({
            "active_generation": 5, "seeded": false,
            "detaching_from": { "generation": 4, "seeded": false, "uuid": "u4", "walked": { "mark": "9", "generation": 4 } },
        });
        let detached = record("detached", false, 3);
        let plan = demote(&kept(&marker, Some(&detached), 3, &[3, 5]), true).unwrap();
        let written = markers(&plan);
        assert_eq!(written[0]["active_generation"], 3);
        assert!(written[0].get("uuid").is_none(), "{}", written[0]);
        assert!(written[0].get("walked").is_none(), "{}", written[0]);
        assert_eq!(written[0]["seeded"], false);
        // Named the serving generation under its live uuid, `detaching_from`
        // is taken as it was; under another, or with no live uuid read, its
        // number was taken again and it describes another generation (the
        // review of #498, round 3, m2).
        let from_serving = json!({
            "active_generation": 5, "seeded": false,
            "detaching_from": { "generation": 3, "seeded": true, "uuid": "u3" },
        });
        for (live, taken) in [(Some("u3"), true), (Some("u9"), false), (None, false)] {
            let mut read = kept(&from_serving, Some(&detached), 3, &[3, 5]);
            read.serving_uuid = live;
            let written = markers(&demote(&read, true).unwrap())[0].clone();
            assert_eq!(written["seeded"], taken, "{live:?}: {written}");
            assert_eq!(written.get("uuid").is_some(), taken, "{live:?}: {written}");
        }
    }

    /// The review of #498, round 3, m2: a generation number taken again
    /// (a detach deleted the generation it moved off, a rebuild took the
    /// number, its seed died after its alias move) leaves the marker on the
    /// served number beside a `detaching_from` of the same number. The
    /// marker standing there is the current one and is kept; a marker or a
    /// `detaching_from` whose uuid isn't the live one describes another
    /// generation and gives nothing. Every combination of the marker's own
    /// uuid and `detaching_from`'s against the live one.
    #[test]
    fn a_demotion_over_a_number_taken_again_takes_only_what_names_the_live_generation() {
        let detached = record("detached", false, 1);
        for own in [Some("u5"), Some("u3"), None] {
            for from in [Some("u3"), Some("u5"), None] {
                for live in [Some("u5"), None] {
                    let mut marker = json!({ "active_generation": 2, "seeded": false });
                    if let Some(own) = own {
                        marker["uuid"] = Value::from(own);
                    }
                    let mut detaching = json!({ "generation": 2, "seeded": true });
                    if let Some(from) = from {
                        detaching["uuid"] = Value::from(from);
                    }
                    marker["detaching_from"] = detaching;
                    let mut read = kept(&marker, Some(&detached), 2, &[2]);
                    read.serving_uuid = live;
                    let written = markers(&demote(&read, true).unwrap())[0].clone();
                    let case =
                        format!("own {own:?}, detaching_from {from:?}, live {live:?}: {written}");
                    assert_eq!(written["active_generation"], 2, "{case}");
                    let own_kept = live.is_none() || own.is_none() || own == live;
                    if own_kept {
                        // The marker itself, unseeded as it stands.
                        assert_eq!(written["seeded"], false, "{case}");
                        assert_eq!(written.get("uuid").and_then(Value::as_str), own, "{case}");
                    } else if from == live {
                        assert_eq!(written["seeded"], true, "{case}");
                        assert_eq!(written["uuid"], "u5", "{case}");
                    } else {
                        assert_eq!(written["seeded"], false, "{case}");
                        assert!(written.get("uuid").is_none(), "{case}");
                    }
                    if let (Some(uuid), Some(live)) = (written.get("uuid"), live) {
                        assert_eq!(uuid, live, "rule 3: {case}");
                    }
                }
            }
        }
    }

    /// The review of the closing round, m-d: a live-only demotion over a
    /// marker on the serving generation with no `detaching_from` keeps its
    /// uuid and its seeded state.
    #[test]
    fn a_live_only_demotion_keeps_the_uuid_of_a_marker_on_serving() {
        let marker = json!({ "active_generation": 3, "seeded": true, "uuid": "u3" });
        let rebuilding = record("rebuilding", true, 3);
        let plan = demote(&kept(&marker, Some(&rebuilding), 3, &[3]), true).unwrap();
        let written = markers(&plan);
        assert_eq!(written[0]["uuid"], "u3");
        assert_eq!(written[0]["seeded"], true);
    }

    /// Whether the read of `marker` and `record`, the alias serving
    /// `serving`, reports a rebuild nothing recorded.
    fn rebuild(marker: &Value, record: Option<&Value>, serving: Option<u64>) -> bool {
        reading(Some(marker), record, None)
            .serving(serving)
            .unrecorded_rebuild
    }

    /// Issue #493: a rebuild nothing recorded is an unseeded marker no detach
    /// moved, with no record (a tombstone is none), off the generation the
    /// alias serves; anything else is not. A marker a detach left half moved
    /// is judged as the read puts it back (the review of #498, round 2, B1).
    #[test]
    fn a_rebuild_nothing_recorded_is_an_unseeded_unmoved_marker_off_serving() {
        let marker = json!({ "active_generation": 2, "seeded": false });
        let tombstone = tombstone();
        let record = json!({ "state": "detached", "serving": 1 });
        assert!(rebuild(&marker, None, Some(1)));
        assert!(rebuild(&marker, Some(&tombstone), Some(1)));
        assert!(!rebuild(&marker, Some(&record), Some(1)));
        assert!(!rebuild(&marker, None, Some(2)), "on serving");
        assert!(!rebuild(&marker, None, None), "nothing serves");
        let seeded = json!({ "active_generation": 2, "seeded": true });
        assert!(!may_be_unrecorded_rebuild(Some(&seeded), None));
        assert!(!rebuild(&seeded, None, Some(1)));
        let moved_from = |generation: u64, seeded: bool| {
            json!({
                "active_generation": 3, "seeded": false,
                "detaching_from": { "generation": generation, "seeded": seeded },
            })
        };
        assert!(
            !may_be_unrecorded_rebuild(Some(&moved_from(1, true)), None),
            "moved, as read"
        );
        assert!(
            !rebuild(&moved_from(1, true), None, Some(1)),
            "a detach from serving, put back on it"
        );
        assert!(
            rebuild(&moved_from(2, false), None, Some(1)),
            "a detach of a rebuild, put back on it"
        );
        assert!(!rebuild(&moved_from(2, false), None, Some(2)));
        assert!(
            !rebuild(&moved_from(2, false), Some(&record), Some(1)),
            "not put back beside a record"
        );
        assert!(!may_be_unrecorded_rebuild(None, None));
        let first = json!({ "active_generation": 1, "seeded": false });
        assert!(
            !may_be_unrecorded_rebuild(Some(&first), None),
            "a marker on the first generation names no rebuild"
        );
        assert!(!rebuild(&first, None, Some(2)));
    }

    /// Where the read of `marker` beside `record` says the marker stands,
    /// the alias serving `serving` when the read asks for it.
    fn standing(marker: &Value, record: &Value, serving: Option<u64>) -> Option<MarkerAt> {
        let read = reading(Some(marker), Some(record), Some("7:1"));
        let asked = read.asks_serving().and(serving);
        read.serving(asked).marker
    }

    /// Issue #515: a record's `serving` is only where reads stood when it was
    /// first written. An unseeded marker no detach moved, off that
    /// generation, is judged against the generation the alias serves: on it,
    /// the marker is on serving (a rebuild's own generation is never one
    /// reads see), so the rebuilding record beside it is detached again, not
    /// backfilled in place.
    #[test]
    fn a_marker_on_the_generation_the_alias_serves_beside_a_record_naming_another_is_on_serving() {
        let put_back = json!({ "active_generation": 2, "seeded": false });
        let rebuilding = record("rebuilding", false, 1);
        let detached = record("detached", false, 1);
        for record in [&rebuilding, &detached] {
            assert_eq!(
                standing(&put_back, record, Some(2)),
                Some(MarkerAt::Serving { seeded: false }),
                "{record}"
            );
            assert_eq!(
                standing(&put_back, record, Some(1)),
                Some(MarkerAt::Newer { seeded: false }),
                "a rebuild's own generation, reads still on the record's: {record}"
            );
            assert_eq!(
                standing(&put_back, record, None),
                Some(MarkerAt::Newer { seeded: false }),
                "nothing serves: {record}"
            );
        }
        assert_eq!(
            reading(Some(&put_back), Some(&rebuilding), None).asks_serving(),
            Some(2)
        );
        // No alias read where the record already places the marker.
        let on_the_record = record("rebuilding", false, 2);
        assert_eq!(
            reading(Some(&put_back), Some(&on_the_record), None).asks_serving(),
            None
        );
        let seeded = json!({ "active_generation": 2, "seeded": true });
        assert_eq!(
            reading(Some(&seeded), Some(&rebuilding), None).asks_serving(),
            None,
            "seeded: a finished rebuild, by the marker alone"
        );
        // A rebuild's marker, moved by its detach, keeps reading as moved
        // wherever the alias stands: the first start after its seed was
        // killed past the alias move resumes the complete rebuild in place.
        let killed_seed = json!({
            "active_generation": 2, "seeded": false,
            "detaching_from": { "generation": 1, "seeded": true, "uuid": "u1" },
        });
        assert_eq!(
            reading(Some(&killed_seed), Some(&rebuilding), None).asks_serving(),
            None
        );
        assert_eq!(
            standing(&killed_seed, &rebuilding, Some(2)),
            Some(MarkerAt::Newer { seeded: false })
        );
    }

    /// Issue #515: a rebuild and a demotion write the record's `serving` from
    /// the generation the alias serves, never a copy of the field read: a
    /// seed killed past its alias move dropped the generation it named.
    #[test]
    fn a_rebuild_or_a_demotion_records_the_generation_the_alias_serves() {
        let killed_seed = json!({
            "active_generation": 2, "seeded": false, "uuid": "u2",
            "detaching_from": { "generation": 1, "seeded": true, "uuid": "u1" },
        });
        let rebuilding = record("rebuilding", false, 1);
        let detached = record("detached", false, 1);
        let records_of = |plan: &Plan| -> Vec<Value> {
            plan.steps
                .iter()
                .filter_map(|step| match step {
                    Step::Record(doc) => Some(doc["serving"].clone()),
                    _ => None,
                })
                .collect()
        };
        let read = kept(&killed_seed, Some(&rebuilding), 2, &[2]);
        for live_only in [false, true] {
            let plan = demote(&read, live_only).unwrap();
            assert_eq!(records_of(&plan), [json!(2)], "live only {live_only}");
            assert!(
                !plan.steps.contains(&Step::Delete(2)),
                "live only {live_only}"
            );
        }
        let (plan, _) = begin_rebuild(&kept(&killed_seed, Some(&detached), 2, &[2])).unwrap();
        assert_eq!(records_of(&plan), [json!(2)]);
        // The alias unknown: the record keeps what it said.
        let unknown = Kept {
            serving: None,
            ..kept(&killed_seed, Some(&rebuilding), 2, &[2])
        };
        assert_eq!(records_of(&demote(&unknown, false).unwrap()), [json!(1)]);
    }

    /// The review of #498, round 2, B1: what a read reports describes the
    /// documents as it left them. Over every marker, record and generation
    /// the alias serves the plan tests use, a read that puts the marker back
    /// answers as a read of the marker it put back.
    #[test]
    fn a_read_answers_as_a_read_of_what_it_left() {
        let mut markers = Vec::new();
        for generation in 1..=3 {
            for seeded in [true, false] {
                markers.push(
                    json!({ "active_generation": generation, "seeded": seeded, "uuid": "u" }),
                );
                markers.push(json!({
                    "active_generation": 4, "seeded": false, "gaps": gaps(),
                    "detaching_from": { "generation": generation, "seeded": seeded, "uuid": "u", "gaps": gaps() },
                }));
            }
        }
        markers.push(json!({ "active_generation": 4, "detaching_from": { "generation": "x" } }));
        let records = [
            None,
            Some(tombstone()),
            Some(record("detached", false, 1)),
            Some(record("detached", true, 2)),
            Some(record("rebuilding", false, 1)),
        ];
        let mut put_back = 0;
        for marker in &markers {
            for record in &records {
                for serving in [None, Some(1), Some(2), Some(3)] {
                    let mut first = reading(Some(marker), record.as_ref(), Some("7:1"));
                    let Some(left) = first.put_back.take() else {
                        continue;
                    };
                    put_back += 1;
                    let again = reading(Some(&left), record.as_ref(), Some("7:1"));
                    assert!(again.put_back.is_none(), "{marker} {record:?}");
                    let mut first = first.serving(serving);
                    first.restored = None;
                    assert_eq!(
                        first,
                        again.serving(serving),
                        "{marker} {record:?} served {serving:?}"
                    );
                }
            }
        }
        assert!(put_back > 0);
    }
}
