#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::*;
use crate::sql::ServerError;

/// A statement that counts how many of its kind were dropped.
#[derive(Debug, Clone)]
struct Counted {
    name: &'static str,
    drops: Arc<AtomicUsize>,
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::Relaxed);
    }
}

#[test]
fn a_hit_is_found_by_text_and_types() {
    let mut cache = StatementCache::new(10);
    assert_eq!(cache.insert("SELECT $1", &[Type::INT4], 1), None);
    assert_eq!(cache.get("SELECT $1", &[Type::INT4]), Some(1));
    assert_eq!(cache.get("SELECT $2", &[Type::INT4]), None);
}

#[test]
fn the_same_text_with_other_types_is_another_statement() {
    let mut cache = StatementCache::new(10);
    cache.insert("SELECT $1", &[Type::INT4], 1);
    cache.insert("SELECT $1", &[Type::TEXT], 2);
    assert_eq!(cache.get("SELECT $1", &[Type::INT4]), Some(1));
    assert_eq!(cache.get("SELECT $1", &[Type::TEXT]), Some(2));
    assert_eq!(cache.get("SELECT $1", &[]), None);
    assert_eq!(cache.len(), 2);
}

#[test]
fn the_hundred_and_first_statement_evicts_the_least_recently_used() {
    let drops = Arc::new(AtomicUsize::new(0));
    let mut cache = StatementCache::new(100);
    let texts: Vec<String> = (0..=100).map(|n| format!("SELECT {n}")).collect();
    for text in &texts[..100] {
        let statement = Counted {
            name: "kept",
            drops: Arc::clone(&drops),
        };
        assert!(cache.insert(text, &[], statement).is_none());
    }
    let newest = Counted {
        name: "newest",
        drops: Arc::clone(&drops),
    };
    let evicted = cache.insert(&texts[100], &[], newest).unwrap();
    assert_eq!(evicted.name, "kept");
    assert_eq!(cache.len(), 100);
    assert!(cache.get("SELECT 0", &[]).is_none());
    assert_eq!(drops.load(Ordering::Relaxed), 0);
    drop(evicted);
    assert_eq!(drops.load(Ordering::Relaxed), 1);
}

#[test]
fn a_use_moves_a_statement_to_the_back_of_the_eviction_order() {
    let mut cache = StatementCache::new(2);
    cache.insert("a", &[], "a");
    cache.insert("b", &[], "b");
    assert_eq!(cache.get("a", &[]), Some("a"));
    assert_eq!(cache.insert("c", &[], "c"), Some("b"));
}

#[test]
fn a_zero_capacity_cache_keeps_nothing() {
    let mut cache = StatementCache::new(0);
    assert_eq!(cache.insert("a", &[], 1), Some(1));
    assert_eq!(cache.get("a", &[]), None);
    assert_eq!(cache.len(), 0);
}

#[test]
fn stale_is_a_lost_statement_or_a_changed_result_type_by_routine_or_message() {
    let server = |code: SqlState, routine: Option<&str>| {
        let error = ServerError::new(code, "refused");
        SqlError::Server(match routine {
            Some(routine) => error.with_routine(routine),
            None => error,
        })
    };
    let table = [
        (
            server(
                SqlState::FEATURE_NOT_SUPPORTED,
                Some("RevalidateCachedQuery"),
            ),
            Some(Stale::ResultType),
        ),
        (
            server(SqlState::FEATURE_NOT_SUPPORTED, Some("ExecSecLabelStmt")),
            None,
        ),
        (server(SqlState::FEATURE_NOT_SUPPORTED, None), None),
        (
            SqlError::Server(ServerError::new(
                SqlState::FEATURE_NOT_SUPPORTED,
                "cached plan must not change result type",
            )),
            Some(Stale::ResultType),
        ),
        (
            SqlError::Server(
                ServerError::new(
                    SqlState::FEATURE_NOT_SUPPORTED,
                    "cached plan must not change result type",
                )
                .with_routine("ExecSecLabelStmt"),
            ),
            None,
        ),
        (
            server(SqlState::INVALID_SQL_STATEMENT_NAME, None),
            Some(Stale::Missing),
        ),
        (server(SqlState::UNDEFINED_TABLE, None), None),
        (SqlError::NoRow, None),
        (SqlError::Closed { ending: None }, None),
    ];
    for (error, expected) in table {
        assert_eq!(stale(&error), expected, "{error:?}");
    }
}
