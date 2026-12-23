//! A process-wide step recorder for the backfill profile (issue #654).
//!
//! A measurement aid on a branch that is never merged. Each call takes one
//! lock and adds to a running total, so it is used once per batch, request
//! or operation, never per document.
//!
//! ```
//! use std::time::Duration;
//!
//! kernel::profile::start();
//! kernel::profile::add("ingest.build.query", "users", Duration::from_millis(3));
//! kernel::profile::mark("write.sent", "users");
//! assert!(kernel::profile::json().contains("ingest.build.query"));
//! ```

use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Default, Clone, Copy)]
struct Cell {
    nanos: u64,
    count: u64,
    units: u64,
    max_nanos: u64,
}

#[derive(Debug, Clone, Copy)]
struct Event {
    first: u64,
    last: u64,
    count: u64,
}

#[derive(Debug, Default)]
struct Tables {
    steps: BTreeMap<&'static str, BTreeMap<String, Cell>>,
    events: BTreeMap<&'static str, BTreeMap<String, Event>>,
}

#[derive(Debug)]
struct Recorder {
    epoch: Instant,
    epoch_unix_nanos: u128,
    tables: Mutex<Tables>,
}

static RECORDER: OnceLock<Recorder> = OnceLock::new();

fn recorder() -> &'static Recorder {
    RECORDER.get_or_init(|| Recorder {
        epoch: Instant::now(),
        epoch_unix_nanos: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos()),
        tables: Mutex::new(Tables::default()),
    })
}

fn nanos(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
}

fn cell(step: &'static str, label: &str, change: impl FnOnce(&mut Cell)) {
    let mut tables = recorder()
        .tables
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let labels = tables.steps.entry(step).or_default();
    match labels.get_mut(label) {
        Some(found) => change(found),
        None => change(labels.entry(label.to_owned()).or_default()),
    }
}

/// Set the epoch every event is timed from: call first thing in `main`.
pub fn start() {
    let _ = recorder();
}

/// One occurrence of `step` under `label` (an index, or `""`) that took `elapsed`.
pub fn add(step: &'static str, label: &str, elapsed: Duration) {
    add_units(step, label, elapsed, 0);
}

/// As [`add`], also adding `units` (documents, bytes) to the step's total.
pub fn add_units(step: &'static str, label: &str, elapsed: Duration, units: u64) {
    let elapsed = nanos(elapsed);
    cell(step, label, |found| {
        found.nanos = found.nanos.saturating_add(elapsed);
        found.count += 1;
        found.units = found.units.saturating_add(units);
        found.max_nanos = found.max_nanos.max(elapsed);
    });
}

/// Time accumulated over `count` occurrences measured elsewhere as one sum.
pub fn add_sum(step: &'static str, label: &str, elapsed: Duration, count: u64) {
    let elapsed = nanos(elapsed);
    cell(step, label, |found| {
        found.nanos = found.nanos.saturating_add(elapsed);
        found.count += count;
    });
}

/// A moment on the timeline: the first and last time `event` happened under
/// `label`, and how often.
pub fn mark(event: &'static str, label: &str) {
    let recorder = recorder();
    let at = nanos(recorder.epoch.elapsed());
    let mut tables = recorder
        .tables
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let labels = tables.events.entry(event).or_default();
    match labels.get_mut(label) {
        Some(found) => {
            found.last = at;
            found.count += 1;
        }
        None => {
            labels.insert(
                label.to_owned(),
                Event {
                    first: at,
                    last: at,
                    count: 1,
                },
            );
        }
    }
}

/// Everything recorded so far, as JSON: seconds for times, counts as they are.
pub fn json() -> String {
    let recorder = recorder();
    let tables = recorder
        .tables
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let seconds = |nanos: u64| nanos as f64 / 1e9;
    let steps: Vec<serde_json::Value> = tables
        .steps
        .iter()
        .flat_map(|(step, labels)| {
            labels.iter().map(move |(label, found)| {
                serde_json::json!({
                    "step": step,
                    "label": label,
                    "seconds": seconds(found.nanos),
                    "count": found.count,
                    "units": found.units,
                    "max_seconds": seconds(found.max_nanos),
                })
            })
        })
        .collect();
    let events: Vec<serde_json::Value> = tables
        .events
        .iter()
        .flat_map(|(event, labels)| {
            labels.iter().map(move |(label, found)| {
                serde_json::json!({
                    "event": event,
                    "label": label,
                    "first": seconds(found.first),
                    "last": seconds(found.last),
                    "count": found.count,
                })
            })
        })
        .collect();
    serde_json::json!({
        "epoch_unix_nanos": recorder.epoch_unix_nanos.to_string(),
        "now": seconds(nanos(recorder.epoch.elapsed())),
        "steps": steps,
        "events": events,
    })
    .to_string()
}
