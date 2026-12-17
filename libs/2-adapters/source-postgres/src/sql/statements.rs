//! The statements a connection keeps prepared.
//!
//! A statement is keyed by its text and the types its parameters are declared
//! with, so one text bound with other types is another statement. Past the
//! capacity the least recently used one is handed back to be dropped, which
//! sends Postgres its `Close`.
//!
//! What a cache does is counted in [`StatementCounters`], which every
//! connection of a pool shares: relaxed atomics, no lock on the query path.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use source::cdc::StatementCounts;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;

use super::error::SqlError;

/// What the statement caches of one pool did, summed over its connections.
#[derive(Debug, Default)]
pub(crate) struct StatementCounters {
    hits: AtomicU64,
    prepares: AtomicU64,
    evictions: AtomicU64,
    stale_missing: AtomicU64,
    stale_result_type: AtomicU64,
}

impl StatementCounters {
    /// The counts so far.
    pub(crate) fn read(&self) -> StatementCounts {
        StatementCounts {
            hits: self.hits.load(Ordering::Relaxed),
            prepares: self.prepares.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            stale_missing: self.stale_missing.load(Ordering::Relaxed),
            stale_result_type: self.stale_result_type.load(Ordering::Relaxed),
        }
    }

    fn count(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }
}

/// A connection's prepared statements, the least recently used evicted past
/// the capacity.
#[derive(Debug)]
pub(crate) struct StatementCache<S> {
    capacity: usize,
    counters: Arc<StatementCounters>,
    /// Looked up by `&str`, so a hit allocates nothing.
    by_text: HashMap<Box<str>, Vec<Entry<S>>>,
    len: usize,
    /// Counts uses; an entry's `used` is the count at its last use.
    clock: u64,
}

#[derive(Debug)]
struct Entry<S> {
    types: Box<[Type]>,
    statement: S,
    used: u64,
}

impl<S: Clone> StatementCache<S> {
    /// An empty cache keeping at most `capacity` statements, counting into
    /// `counters`.
    pub(crate) fn new(capacity: usize, counters: Arc<StatementCounters>) -> Self {
        Self {
            capacity,
            counters,
            by_text: HashMap::new(),
            len: 0,
            clock: 0,
        }
    }

    /// The statement prepared for `sql` with `types`, now the most recently
    /// used.
    pub(crate) fn get(&mut self, sql: &str, types: &[Type]) -> Option<S> {
        self.clock += 1;
        let clock = self.clock;
        let entry = self
            .by_text
            .get_mut(sql)?
            .iter_mut()
            .find(|entry| *entry.types == *types)?;
        entry.used = clock;
        StatementCounters::count(&self.counters.hits);
        Some(entry.statement.clone())
    }

    /// Keep `statement`, just prepared for `sql` with `types`; the statement
    /// evicted to make room, for the caller to drop. With no capacity,
    /// `statement` itself.
    pub(crate) fn insert(&mut self, sql: &str, types: &[Type], statement: S) -> Option<S> {
        StatementCounters::count(&self.counters.prepares);
        if self.capacity == 0 {
            return Some(statement);
        }
        self.clock += 1;
        self.by_text.entry(sql.into()).or_default().push(Entry {
            types: types.into(),
            statement,
            used: self.clock,
        });
        self.len += 1;
        if self.len > self.capacity {
            return self.evict();
        }
        None
    }

    /// Forget the statement prepared for `sql` with `types`.
    pub(crate) fn remove(&mut self, sql: &str, types: &[Type]) -> Option<S> {
        let entries = self.by_text.get_mut(sql)?;
        let at = entries.iter().position(|entry| *entry.types == *types)?;
        let entry = entries.swap_remove(at);
        if entries.is_empty() {
            self.by_text.remove(sql);
        }
        self.len -= 1;
        Some(entry.statement)
    }

    /// Count a `stale` report from the server for `sql` with `types`, and
    /// forget its statement if one is kept. Counted whether or not one was:
    /// with no capacity, or behind a pooler that moved the session between
    /// the prepare and the run, the statement was never kept, and the report
    /// is what an operator needs to see.
    pub(crate) fn remove_stale(&mut self, sql: &str, types: &[Type], stale: Stale) -> Option<S> {
        let counter = match stale {
            Stale::Missing => &self.counters.stale_missing,
            Stale::ResultType => &self.counters.stale_result_type,
        };
        StatementCounters::count(counter);
        self.remove(sql, types)
    }

    /// How many statements are kept.
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    fn evict(&mut self) -> Option<S> {
        let (text, types) = self
            .by_text
            .iter()
            .flat_map(|(text, entries)| entries.iter().map(move |entry| (text, entry)))
            .min_by_key(|(_, entry)| entry.used)
            .map(|(text, entry)| (text.clone(), entry.types.clone()))?;
        StatementCounters::count(&self.counters.evictions);
        self.remove(&text, &types)
    }
}

/// Why a cached statement no longer runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stale {
    /// Its result type changed since it was prepared.
    ResultType,
    /// The server no longer has it: a `DEALLOCATE`, or a pooler that moved
    /// the session to another server connection.
    Missing,
}

/// The message Postgres raises a [`Stale::ResultType`] with, read where a
/// server or a proxy sends no routine.
const RESULT_TYPE_CHANGED: &str = "cached plan must not change result type";

/// Whether `error` says a cached statement went stale. A `0A000` is
/// [`Stale::ResultType`] when `RevalidateCachedQuery` raised it, or, with no
/// routine sent, when its message says so: Postgres always names the routine,
/// a server or proxy speaking its protocol may not.
pub(crate) fn stale(error: &SqlError) -> Option<Stale> {
    let server = error.server()?;
    if *server.code() == SqlState::INVALID_SQL_STATEMENT_NAME {
        return Some(Stale::Missing);
    }
    if *server.code() != SqlState::FEATURE_NOT_SUPPORTED {
        return None;
    }
    let result_type_changed = match server.routine() {
        Some(routine) => routine == "RevalidateCachedQuery",
        None => server.message().contains(RESULT_TYPE_CHANGED),
    };
    result_type_changed.then_some(Stale::ResultType)
}

#[cfg(test)]
mod tests;
