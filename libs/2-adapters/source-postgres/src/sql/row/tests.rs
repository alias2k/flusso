#![allow(clippy::unwrap_used)]

use super::*;

#[test]
fn a_raw_value_takes_any_type_and_keeps_its_bytes() {
    for ty in [Type::JSONB, Type::BYTEA, Type::INT4, Type::TEXT] {
        assert!(<RawValue<'_> as FromSql<'_>>::accepts(&ty), "{ty}");
    }
    let raw = RawValue::from_sql_nullable(&Type::JSONB, Some(b"\x01{}")).unwrap();
    assert_eq!(raw.bytes, Some(&b"\x01{}"[..]));
    let null = RawValue::from_sql_nullable(&Type::JSONB, None).unwrap();
    assert_eq!(null.bytes, None);
}
