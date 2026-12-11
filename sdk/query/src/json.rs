//! Reading JSON this crate did not write: a response, a cursor token.
//!
//! `serde_json` keeps the keys that start with `$serde_json::private::` for
//! itself. A build that turns on its `raw_value` or `arbitrary_precision`
//! feature takes an object holding one for an object `serde_json` made: it
//! reads the key's text as JSON, or fails. A document may hold such a key, and
//! one such hit must not fail the page it is on.
//!
//! So such a key reads with a [`MARK`] in front, in every build, whatever type
//! reads it: `{"$serde_json::private::RawValue": "x"}` is a map from
//! `"\u{FDD0}$serde_json::private::RawValue"` to `"x"`. The mark goes into the
//! text before anything parses it and is never taken off. A key stored with a
//! mark gets another, so two keys never become one. Text that holds no such
//! key is parsed as it arrived.

use serde::de::{DeserializeOwned, Error as _};

use crate::error::{Error, Result};

/// What the keys `serde_json` keeps for itself start with.
const PRIVATE: &str = "$serde_json::private::";

/// Put in front of such a key: a Unicode noncharacter, which no text has a
/// reason to hold.
const MARK: char = '\u{FDD0}';

/// The body of `response`, as a `T`. An error names the request's path.
pub(crate) async fn read<T: DeserializeOwned>(response: reqwest::Response) -> Result<T> {
    let path = response.url().path().to_owned();
    let body = response.bytes().await?;
    from_slice(&body)
        .map_err(|error| Error::Decode(serde_json::Error::custom(format_args!("{path}: {error}"))))
}

/// `json` as a `T`, every private key marked.
pub(crate) fn from_slice<T: DeserializeOwned>(json: &[u8]) -> serde_json::Result<T> {
    match mark(json) {
        Some(marked) => serde_json::from_slice(&marked),
        None => serde_json::from_slice(json),
    }
}

/// `json` with every private key marked; `None` when it holds none.
fn mark(json: &[u8]) -> Option<Vec<u8>> {
    if !may_hold_private_key(json) {
        return None;
    }
    let mut out = Vec::with_capacity(json.len());
    let mut found = false;
    let mut rest = json;
    while let Some(quote) = rest.iter().position(|&byte| byte == b'"') {
        let (before, literal_on) = rest.split_at(quote);
        let (literal, after) = literal_on.split_at(literal_len(literal_on));
        let is_key = after.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b':');
        out.extend_from_slice(before);
        match literal.split_first() {
            Some((quote, content)) if is_key && is_private(literal) => {
                found = true;
                out.push(*quote);
                out.extend_from_slice(MARK.encode_utf8(&mut [0; 4]).as_bytes());
                out.extend_from_slice(content);
            }
            _ => out.extend_from_slice(literal),
        }
        rest = after;
    }
    out.extend_from_slice(rest);
    found.then_some(out)
}

/// Whether the text of `json` could hold a private key: cheap, and `true` for
/// some JSON that holds none.
fn may_hold_private_key(json: &[u8]) -> bool {
    // Text that isn't UTF-8 is no JSON, so a key in it stays unmarked.
    std::str::from_utf8(json)
        .is_ok_and(|text| text.contains(PRIVATE) || escapes_printable_ascii(text))
}

/// Whether `json` spells a printable ASCII character by its code: nothing
/// needs to, but a key may.
fn escapes_printable_ascii(json: &str) -> bool {
    const ESCAPE: &str = "\\u00";
    json.match_indices(ESCAPE)
        .any(|(at, _)| matches!(json.as_bytes().get(at + ESCAPE.len()), Some(b'2'..=b'7')))
}

/// The length of the string literal `json` starts with, its quotes included;
/// all of `json` when the literal doesn't end.
fn literal_len(json: &[u8]) -> usize {
    let mut escaped = false;
    json.iter()
        .skip(1)
        .position(|&byte| {
            let ends = byte == b'"' && !escaped;
            escaped = byte == b'\\' && !escaped;
            ends
        })
        .map_or(json.len(), |content| content + 2)
}

/// Whether the string literal is a private key, marked or not.
fn is_private(literal: &[u8]) -> bool {
    serde_json::from_slice::<String>(literal)
        .is_ok_and(|key| key.trim_start_matches(MARK).starts_with(PRIVATE))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const KEY: &str = "$serde_json::private::RawValue";

    fn marked(json: &str) -> Option<String> {
        mark(json.as_bytes()).map(|marked| String::from_utf8(marked).unwrap())
    }

    #[test]
    fn a_private_key_is_marked_however_it_is_spelled() {
        for spelled in [
            KEY,
            "$serde_json::private::Number",
            r"$serde_json::private::R\u0061wValue",
            r"\u0024serde_json::private::RawValue",
            // `serde_json` reads no further than the key it looks for.
            "$serde_json::private::RawValues",
        ] {
            let json = format!(r#"{{"a":[{{"b":1,"{spelled}" : "x"}}]}}"#);
            let expected = format!("{{\"a\":[{{\"b\":1,\"\u{FDD0}{spelled}\" : \"x\"}}]}}");
            assert_eq!(marked(&json), Some(expected));
        }
    }

    #[test]
    fn a_marked_key_takes_another_mark() {
        let json = format!("{{\"{KEY}\":1,\"\u{FDD0}{KEY}\":2,\"\\ufdd0{KEY}\":3}}");
        let expected = format!(
            "{{\"\u{FDD0}{KEY}\":1,\"\u{FDD0}\u{FDD0}{KEY}\":2,\"\u{FDD0}\\ufdd0{KEY}\":3}}"
        );
        assert_eq!(marked(&json), Some(expected));
    }

    #[test]
    fn text_that_holds_no_private_key_is_left_as_it_is() {
        for json in [
            format!(r#"{{"a":"{KEY}"}}"#),
            format!(r#"["{KEY}"]"#),
            format!(r#"{{"a":"\"{KEY}\":1"}}"#),
            format!(r#"{{"a {KEY}":1}}"#),
            r#"{"a":"[\\u0041]","b":"\u0041","\u0062":1}"#.to_owned(),
            r#"{"a\\":"é","b":1.50}"#.to_owned(),
        ] {
            assert_eq!(marked(&json), None, "{json}");
        }
    }

    #[test]
    fn malformed_json_holding_the_key_is_an_error() {
        for json in [
            format!(r#"{{"{KEY}":"#),
            format!(r#"{{"{KEY}"#),
            format!(r#"{{"{KEY}":"x"}}}}"#),
        ] {
            assert!(
                from_slice::<serde_json::Value>(json.as_bytes()).is_err(),
                "{json}"
            );
        }
    }
}
