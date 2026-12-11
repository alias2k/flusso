//! Reads a document holding the key `serde_json` sets apart for itself.
//!
//! `serde_json` refuses to capture a [`RawValue`](serde_json::value::RawValue)
//! holding an object whose first key starts with
//! `$serde_json::private::RawValue`, however the key is escaped. Nothing keeps
//! a `json` column from holding one, and a declared `decimal` or `float` may be
//! read from such a column. [`disguise`] spells the document with that key
//! changed into one `serde_json` captures, and [`reveal`] changes it back in
//! what was read.
//!
//! Only a document that failed to read is disguised, so no other pays for it.

use kernel::GenericValue;

/// What a key starts with for `serde_json` to refuse it.
const REFUSED: &str = "$serde_json::private::RawValue";

/// What [`disguise`] puts in front of a key and [`reveal`] takes away: a
/// Unicode noncharacter, which no text has a reason to hold.
const DISGUISE: char = '\u{FDD0}';

/// `json` with every refused key disguised; `None` when it holds none.
///
/// A key already in disguise takes one more, so that each key read back names
/// exactly one key of `json`.
pub(super) fn disguise(json: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(json.len());
    let mut found = false;
    let mut rest = json;
    while let Some(quote) = rest.iter().position(|&byte| byte == b'"') {
        let (before, literal_on) = rest.split_at(quote);
        out.extend_from_slice(before);
        let (literal, after) = literal_on.split_at(literal_len(literal_on));
        let is_key = after.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b':');
        match literal.split_first() {
            Some((quote, content)) if is_key && needs_disguise(literal) => {
                found = true;
                out.push(*quote);
                out.extend_from_slice(DISGUISE.encode_utf8(&mut [0; 4]).as_bytes());
                out.extend_from_slice(content);
            }
            _ => out.extend_from_slice(literal),
        }
        rest = after;
    }
    out.extend_from_slice(rest);
    found.then_some(out)
}

/// `value`, read from a disguised document, with its keys as they were.
pub(super) fn reveal(value: GenericValue) -> GenericValue {
    match value {
        GenericValue::Array(items) => GenericValue::Array(items.into_iter().map(reveal).collect()),
        GenericValue::Map(map) => GenericValue::Map(
            map.into_iter()
                .map(|(key, value)| (revealed_key(key), reveal(value)))
                .collect(),
        ),
        other => other,
    }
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

fn needs_disguise(literal: &[u8]) -> bool {
    serde_json::from_slice::<String>(literal)
        .is_ok_and(|key| key.trim_start_matches(DISGUISE).starts_with(REFUSED))
}

fn revealed_key(key: String) -> String {
    match key.strip_prefix(DISGUISE) {
        Some(own) if own.trim_start_matches(DISGUISE).starts_with(REFUSED) => own.to_owned(),
        _ => key,
    }
}

#[cfg(test)]
mod tests;
