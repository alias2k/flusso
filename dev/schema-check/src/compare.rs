//! The schema's verdict beside flusso's, document by document.
//!
//! The two directions are not equal. A schema that refuses what flusso loads
//! puts a false error in the editor: always a failure. A schema that accepts
//! what flusso refuses misses an error the loader still reports: a failure
//! unless a [`Gap`] names it with the reason a schema cannot say it.
//!
//! # Not here
//!
//! Producing the documents ([`mutate`](crate::mutate),
//! [`corpus`](crate::corpus)) and flusso's verdict, which each caller gives.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::mutate::Case;
use crate::schema::Schema;

/// How many disagreements of one kind a failure message spells out.
const SHOWN_PER_KIND: usize = 40;

/// A mutation flusso refuses and the schema is known to accept.
#[derive(Debug, Clone, Copy)]
pub struct Gap {
    /// The [`Case::id`]s it covers; `*` stands for any run of characters.
    pub pattern: &'static str,
    /// Why a schema cannot refuse it.
    pub reason: &'static str,
}

/// What comparing a set of cases found.
#[derive(Debug, Default)]
pub struct Comparison {
    /// Cases both accept.
    pub both_accept: usize,
    /// Cases both refuse.
    pub both_refuse: usize,
    /// Cases flusso refuses and the schema accepts, covered by a [`Gap`].
    pub known_gaps: usize,
    /// What the schema refuses and flusso accepts, by case id.
    false_errors: BTreeMap<String, String>,
    /// What flusso refuses and the schema accepts with no [`Gap`], by case id.
    missed_errors: BTreeMap<String, String>,
    /// Gaps that covered no case.
    unused_gaps: Vec<&'static str>,
}

impl Comparison {
    /// Compares the schema's verdict on each case with `flusso`'s, which
    /// returns why flusso refuses a document.
    #[must_use]
    pub fn of(
        schema: &Schema,
        cases: &[Case],
        flusso: &dyn Fn(&Value) -> Result<(), String>,
        gaps: &[Gap],
    ) -> Self {
        let mut comparison = Self::default();
        let mut used = BTreeSet::new();
        for case in cases {
            match (flusso(&case.instance), schema.refusal(&case.instance)) {
                (Ok(()), None) => comparison.both_accept += 1,
                (Err(_), Some(_)) => comparison.both_refuse += 1,
                (Ok(()), Some(reason)) => {
                    let detail = format!("from {}: {reason}", case.origin);
                    comparison.false_errors.entry(case.id.clone()).or_insert(detail);
                }
                (Err(reason), None) => {
                    match gaps.iter().position(|gap| matches(gap.pattern, &case.id)) {
                        Some(gap) => {
                            used.insert(gap);
                            comparison.known_gaps += 1;
                        }
                        None => {
                            let detail = format!("from {}: {reason}", case.origin);
                            comparison.missed_errors.entry(case.id.clone()).or_insert(detail);
                        }
                    }
                }
            }
        }
        comparison.unused_gaps = gaps
            .iter()
            .enumerate()
            .filter(|(position, _)| !used.contains(position))
            .map(|(_, gap)| gap.pattern)
            .collect();
        comparison
    }

    /// Every disagreement that is a failure, or `None` when there is none.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        let mut report = String::new();
        let mut section = |title: &str, found: &BTreeMap<String, String>| {
            if found.is_empty() {
                return;
            }
            report.push_str(&format!("\n{title} ({}):\n", found.len()));
            for (id, detail) in found.iter().take(SHOWN_PER_KIND) {
                report.push_str(&format!("  {id}\n    {detail}\n"));
            }
        };
        section(
            "the schema refuses what flusso accepts",
            &self.false_errors,
        );
        section(
            "flusso refuses what the schema accepts, and no gap names it",
            &self.missed_errors,
        );
        if !self.unused_gaps.is_empty() {
            report.push_str(&format!(
                "\ngaps that cover no case (the schema now refuses them, or the mutation is gone):\n  {}\n",
                self.unused_gaps.join("\n  ")
            ));
        }
        (!report.is_empty()).then_some(report)
    }

    /// How many cases were compared.
    #[must_use]
    pub fn total(&self) -> usize {
        self.both_accept
            + self.both_refuse
            + self.known_gaps
            + self.false_errors.len()
            + self.missed_errors.len()
    }
}

/// Whether `text` matches `pattern`, in which `*` stands for any run of
/// characters.
fn matches(pattern: &str, text: &str) -> bool {
    let Some((head, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(text) = text.strip_prefix(head) else {
        return false;
    };
    (0..=text.len())
        .filter(|start| text.is_char_boundary(*start))
        .any(|start| matches(rest, text.get(start..).unwrap_or("")))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::schema::DRAFT_07;

    fn case(id: &str, instance: Value) -> Case {
        Case { id: id.to_owned(), origin: "base".to_owned(), instance }
    }

    fn schema() -> Schema {
        Schema::draft07(json!({ "$schema": DRAFT_07, "type": "object", "required": ["a"] }))
            .unwrap_or_else(|error| panic!("{error}"))
    }

    fn refuses_b(instance: &Value) -> Result<(), String> {
        match instance.get("b") {
            Some(_) => Err("no b".to_owned()),
            None => Ok(()),
        }
    }

    #[test]
    fn a_pattern_matches_with_a_star_for_any_run() {
        assert!(matches("/definitions/field[*] remove:*", "/definitions/field[geo] remove:lat"));
        assert!(matches("exact", "exact"));
        assert!(!matches("/definitions/field[*] remove:lat", "/definitions/field[geo] remove:lon"));
        assert!(!matches("exact", "exact and more"));
    }

    #[test]
    fn a_false_error_and_an_unnamed_missed_error_are_failures() {
        let cases = [
            case("agree", json!({ "a": 1 })),
            case("false error", json!({})),
            case("missed error", json!({ "a": 1, "b": 1 })),
        ];

        let comparison = Comparison::of(&schema(), &cases, &refuses_b, &[]);

        let failure = comparison.failure().unwrap_or_default();
        assert!(failure.contains("the schema refuses what flusso accepts (1)"), "{failure}");
        assert!(failure.contains("no gap names it (1)"), "{failure}");
        assert_eq!(comparison.total(), 3);
    }

    #[test]
    fn a_gap_covers_a_missed_error_and_an_unused_gap_is_a_failure() {
        let cases = [case("missed error", json!({ "a": 1, "b": 1 }))];
        let named = Gap { pattern: "missed*", reason: "a test" };
        let stale = Gap { pattern: "gone", reason: "a test" };

        let covered = Comparison::of(&schema(), &cases, &refuses_b, &[named]);
        let with_stale = Comparison::of(&schema(), &cases, &refuses_b, &[named, stale]);

        assert_eq!(covered.failure(), None);
        assert_eq!(covered.known_gaps, 1);
        assert!(with_stale.failure().unwrap_or_default().contains("gone"));
    }
}
