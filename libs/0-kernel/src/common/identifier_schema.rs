//! The editor schema of a name flusso trims and lowercases before checking.
//!
//! [`IndexName`](super::IndexName) and [`SinkName`](super::SinkName) are
//! sanitised, then matched against `^[a-z_][a-z0-9_]*$` with at most 63
//! characters. `nutype` has no `schemars` support, so the schema is written
//! here, once, for both. It describes what is **accepted as written**, before
//! sanitising: an editor must not flag `Users` when flusso loads it as `users`.

use schemars::{Schema, json_schema};

/// Every spelling that trims and lowercases into an identifier of at most 63
/// characters.
///
/// - The first and last classes are what `str::trim` removes: Unicode
///   `White_Space`, one character or range at a time. `\s` is a different set
///   in each engine a pattern is read by (ECMAScript's leaves out U+0085, an
///   ASCII-only one leaves out U+3000), so it is never used.
/// - `K` is the Kelvin sign, the one character outside ASCII that
///   `str::to_lowercase` turns into an ASCII letter (`k`).
pub(crate) const SANITISED_IDENTIFIER: &str = r"^[\t\n\u000B\f\r \u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]*[A-Za-z_\u212A][A-Za-z0-9_\u212A]{0,62}[\t\n\u000B\f\r \u0085\u00A0\u1680\u2000-\u200A\u2028\u2029\u202F\u205F\u3000]*$";

/// The schema of a sanitised identifier, described as `what` ("An index name").
pub(crate) fn identifier_schema(what: &str) -> Schema {
    json_schema!({
        "type": "string",
        "pattern": SANITISED_IDENTIFIER,
        "description": format!(
            "{what}: letters, digits, and underscores, not starting with a digit, at most 63 \
             characters. flusso lowercases it and drops surrounding whitespace."
        )
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::common::{IndexName, SinkName};

    #[test]
    fn the_pattern_accepts_exactly_the_spellings_the_newtypes_accept() {
        let pattern = regex::Regex::new(SANITISED_IDENTIFIER).unwrap();
        let positions = |c: char| [format!("{c}a"), format!("a{c}a"), format!("a{c}")];

        let disagreements: Vec<String> = (0..=u32::from(char::MAX))
            .filter_map(char::from_u32)
            .flat_map(positions)
            .chain([
                String::new(),
                "a".repeat(63),
                "a".repeat(64),
                format!(" {} ", "A".repeat(63)),
            ])
            .filter(|name| {
                let accepted = IndexName::try_new(name.clone()).is_ok();
                assert_eq!(
                    accepted,
                    SinkName::try_new(name.clone()).is_ok(),
                    "{name:?}"
                );
                accepted != pattern.is_match(name)
            })
            .map(|name| format!("{name:?}"))
            .collect();

        assert!(disagreements.is_empty(), "{disagreements:?}");
    }
}
