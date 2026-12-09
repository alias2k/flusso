//! The schema's verdict beside flusso's, document by document.
//!
//! The two directions are not equal. A schema that refuses what flusso loads
//! puts a false error in the editor: a failure, unless the caller names it as
//! something flusso should not load either ([`Known::quirks`]). A schema that
//! accepts what flusso refuses misses an error the loader still reports: a
//! failure unless a gap names it with the reason a schema cannot say it
//! ([`Known::gaps`]).
//!
//! ```
//! use schema_check::{Case, Comparison, Gap, Known, Schema};
//! use serde_json::{Value, json};
//!
//! let schema = Schema::draft07(json!({
//!     "$schema": "http://json-schema.org/draft-07/schema#",
//!     "type": "object",
//!     "properties": { "low": { "type": "integer" }, "high": { "type": "integer" } },
//! }))?;
//! // A loader that also wants `low` below `high`, which a schema cannot say.
//! let loads = |instance: &Value| match instance["low"].as_i64() < instance["high"].as_i64() {
//!     true => Ok(()),
//!     false => Err("`low` must be below `high`".to_owned()),
//! };
//! let cases = [Case {
//!     id: "(root) set:low=number:9".to_owned(),
//!     origin: "an example".to_owned(),
//!     instance: json!({ "low": 9, "high": 5 }),
//! }];
//! let known = Known {
//!     gaps: &[Gap { pattern: "(root) set:low=*", saying: "", reason: "a rule between two keys" }],
//!     quirks: &[],
//! };
//!
//! let comparison = Comparison::of(&schema, cases, &loads, known);
//!
//! assert_eq!(comparison.failure(), None);
//! assert_eq!(comparison.known_gaps, 1);
//! # Ok::<(), String>(())
//! ```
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

/// Set to any value, a failure message spells out every disagreement: for
/// working through a schema change that moves many verdicts at once.
pub const SHOW_ALL_VAR: &str = "SCHEMA_CHECK_SHOW_ALL";

/// A set of cases on which the two verdicts are known to differ.
#[derive(Debug, Clone, Copy)]
pub struct Gap {
    /// The [`Case::id`]s it covers; `*` stands for any run of characters.
    pub pattern: &'static str,
    /// A phrase the one refusal holds (flusso's for a gap, the schema's for a
    /// quirk), so a case refused for another reason is not covered. Empty
    /// takes any refusal, which [`Known::unspoken`] reports.
    pub saying: &'static str,
    /// Why the verdicts differ, and why that stands.
    pub reason: &'static str,
}

/// The disagreements a caller has written down.
#[derive(Debug, Clone, Copy, Default)]
pub struct Known<'a> {
    /// What flusso refuses and no schema can refuse.
    pub gaps: &'a [Gap],
    /// What flusso loads and the schema is right to refuse.
    pub quirks: &'a [Gap],
}

impl Known<'_> {
    /// The patterns listed with no phrase: each covers every refusal of the
    /// mutations it matches, so a rule the schema states beside the listed
    /// one could go with no test failing.
    #[must_use]
    pub fn unspoken(&self) -> Vec<&'static str> {
        let listed = self.gaps.iter().chain(self.quirks);
        listed
            .filter(|gap| gap.saying.is_empty())
            .map(|gap| gap.pattern)
            .collect()
    }
}

/// What comparing a set of cases found.
#[derive(Debug, Default)]
pub struct Comparison {
    /// Cases both accept.
    pub both_accept: usize,
    /// Cases both refuse.
    pub both_refuse: usize,
    /// Cases flusso refuses and the schema accepts, covered by a gap.
    pub known_gaps: usize,
    /// Cases flusso accepts and the schema refuses, covered by a quirk.
    pub known_quirks: usize,
    /// How many cases were compared.
    pub compared: usize,
    /// What the schema refuses and flusso accepts, by case id.
    false_errors: BTreeMap<String, String>,
    /// What flusso refuses and the schema accepts with no gap, by case id.
    missed_errors: BTreeMap<String, String>,
    /// Gaps and quirks that covered no case.
    unused: Vec<&'static str>,
}

impl Comparison {
    /// Compares the schema's verdict on each case with `flusso`'s, which
    /// returns why flusso refuses a document.
    #[must_use]
    pub fn of(
        schema: &Schema,
        cases: impl IntoIterator<Item = Case>,
        flusso: &dyn Fn(&Value) -> Result<(), String>,
        known: Known<'_>,
    ) -> Self {
        let mut comparison = Self::default();
        let mut used_gaps = BTreeSet::new();
        let mut used_quirks = BTreeSet::new();
        for case in cases {
            comparison.compared += 1;
            let detail = |reason: &str| format!("from {}: {}", case.origin, one_line(reason));
            match (flusso(&case.instance), schema.refusal(&case.instance)) {
                (Ok(()), None) => comparison.both_accept += 1,
                (Err(_), Some(_)) => comparison.both_refuse += 1,
                (Ok(()), Some(reason)) => match covering(known.quirks, &case.id, &reason) {
                    Some(quirk) => {
                        used_quirks.insert(quirk);
                        comparison.known_quirks += 1;
                    }
                    None => {
                        let found = comparison.false_errors.entry(case.id.clone());
                        found.or_insert_with(|| detail(&reason));
                    }
                },
                (Err(reason), None) => match covering(known.gaps, &case.id, &reason) {
                    Some(gap) => {
                        used_gaps.insert(gap);
                        comparison.known_gaps += 1;
                    }
                    None => {
                        let found = comparison.missed_errors.entry(case.id.clone());
                        found.or_insert_with(|| detail(&reason));
                    }
                },
            }
        }
        comparison.unused = unused(known.gaps, &used_gaps)
            .chain(unused(known.quirks, &used_quirks))
            .collect();
        comparison
    }

    /// Every disagreement that is a failure, or `None` when there is none.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        let mut report = String::new();
        let shown = match std::env::var_os(SHOW_ALL_VAR) {
            Some(_) => usize::MAX,
            None => SHOWN_PER_KIND,
        };
        let mut section = |title: &str, found: &BTreeMap<String, String>| {
            if found.is_empty() {
                return;
            }
            report.push_str(&format!("\n{title} ({}):\n", found.len()));
            for (id, detail) in found.iter().take(shown) {
                report.push_str(&format!("  {id}\n    {detail}\n"));
            }
            if found.len() > shown {
                report.push_str(&format!("  … set {SHOW_ALL_VAR} to see the rest\n"));
            }
        };
        section("the schema refuses what flusso accepts", &self.false_errors);
        section(
            "flusso refuses what the schema accepts, and no gap names it",
            &self.missed_errors,
        );
        if !self.unused.is_empty() {
            report.push_str(&format!(
                "\nlisted disagreements that cover no case (the verdicts now agree, or the mutation is gone):\n  {}\n",
                self.unused.join("\n  ")
            ));
        }
        (!report.is_empty()).then_some(report)
    }
}

/// The position of the first of `listed` that covers `id`.
fn covering(listed: &[Gap], id: &str, refusal: &str) -> Option<usize> {
    listed
        .iter()
        .position(|gap| matches(gap.pattern, id) && refusal.contains(gap.saying))
}

fn unused<'a>(
    listed: &'a [Gap],
    used: &'a BTreeSet<usize>,
) -> impl Iterator<Item = &'static str> + 'a {
    listed
        .iter()
        .enumerate()
        .filter(|(position, _)| !used.contains(position))
        .map(|(_, gap)| gap.pattern)
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
        Case {
            id: id.to_owned(),
            origin: "base".to_owned(),
            instance,
        }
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
        assert!(matches(
            "/definitions/field[*] remove:*",
            "/definitions/field[geo] remove:lat"
        ));
        assert!(matches("exact", "exact"));
        assert!(!matches(
            "/definitions/field[*] remove:lat",
            "/definitions/field[geo] remove:lon"
        ));
        assert!(!matches("exact", "exact and more"));
    }

    #[test]
    fn a_false_error_and_an_unnamed_missed_error_are_failures() {
        let cases = [
            case("agree", json!({ "a": 1 })),
            case("false error", json!({})),
            case("missed error", json!({ "a": 1, "b": 1 })),
        ];

        let comparison = Comparison::of(&schema(), cases, &refuses_b, Known::default());

        let failure = comparison.failure().unwrap_or_default();
        assert!(
            failure.contains("the schema refuses what flusso accepts (1)"),
            "{failure}"
        );
        assert!(failure.contains("no gap names it (1)"), "{failure}");
        assert_eq!(comparison.compared, 3);
    }

    #[test]
    fn a_gap_covers_a_missed_error_and_an_unused_gap_is_a_failure() {
        let cases = [case("missed error", json!({ "a": 1, "b": 1 }))];
        let named = Gap {
            pattern: "missed*",
            saying: "",
            reason: "a test",
        };
        let stale = Gap {
            pattern: "gone",
            saying: "",
            reason: "a test",
        };

        let covered = Known {
            gaps: &[named],
            quirks: &[],
        };
        let with_stale = Known {
            gaps: &[named, stale],
            quirks: &[],
        };
        let covered = Comparison::of(&schema(), cases.clone(), &refuses_b, covered);
        let with_stale = Comparison::of(&schema(), cases, &refuses_b, with_stale);

        assert_eq!(covered.failure(), None);
        assert_eq!(covered.known_gaps, 1);
        assert!(with_stale.failure().unwrap_or_default().contains("gone"));
    }

    #[test]
    fn an_entry_with_no_phrase_is_reported() {
        let spoken = Gap {
            pattern: "(root) set:a=*",
            saying: "below",
            reason: "a rule between two keys",
        };
        let unspoken = Gap {
            pattern: "(root) set:b=*",
            saying: "",
            reason: "a rule between two keys",
        };

        let known = Known {
            gaps: &[spoken],
            quirks: &[unspoken],
        };

        assert_eq!(known.unspoken(), ["(root) set:b=*"]);
    }

    #[test]
    fn a_gap_covers_only_a_refusal_that_says_its_phrase() {
        let cases = [case("missed error", json!({ "a": 1, "b": 1 }))];
        let gap = |saying| Gap {
            pattern: "missed*",
            saying,
            reason: "a test",
        };

        let said = Comparison::of(
            &schema(),
            cases.clone(),
            &refuses_b,
            Known {
                gaps: &[gap("no b")],
                quirks: &[],
            },
        );
        let unsaid = Comparison::of(
            &schema(),
            cases,
            &refuses_b,
            Known {
                gaps: &[gap("another reason")],
                quirks: &[],
            },
        );

        assert_eq!(said.failure(), None);
        assert!(
            unsaid
                .failure()
                .unwrap_or_default()
                .contains("no gap names it (1)")
        );
    }

    #[test]
    fn a_quirk_covers_a_false_error() {
        let cases = [case("false error", json!({}))];
        let quirk = Gap {
            pattern: "false error",
            saying: "",
            reason: "a test",
        };

        let comparison = Comparison::of(
            &schema(),
            cases,
            &refuses_b,
            Known {
                gaps: &[],
                quirks: &[quirk],
            },
        );

        assert_eq!(comparison.failure(), None);
        assert_eq!(comparison.known_quirks, 1);
    }
}
