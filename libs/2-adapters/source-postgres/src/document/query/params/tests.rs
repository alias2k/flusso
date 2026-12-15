#![allow(clippy::unwrap_used)]

use std::str::FromStr;

use chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use kernel::BigDecimal;
use rust_decimal::Decimal;
use uuid::Uuid;

use super::*;

mod live;

fn date() -> NaiveDate {
    NaiveDate::from_ymd_opt(2024, 2, 29).unwrap()
}

fn time() -> NaiveTime {
    NaiveTime::from_hms_micro_opt(12, 34, 56, 789_012).unwrap()
}

fn timestamp() -> NaiveDateTime {
    date().and_time(time())
}

fn instant() -> DateTime<Utc> {
    timestamp().and_utc()
}

fn uuid() -> Uuid {
    Uuid::from_str("6f0c8b4e-6a5e-4d1c-9f43-2a8b7c1d0e9f").unwrap()
}

/// One value of every kind a parameter takes, with the name its text spells
/// and the OID it is declared with.
fn every_kind() -> Vec<(GenericValue, &'static str, u32)> {
    vec![
        (GenericValue::Bool(true), "bool", 16),
        (GenericValue::SmallInt(-7), "int2", 21),
        (GenericValue::Int(7), "int4", 23),
        (GenericValue::BigInt(1 << 40), "int8", 20),
        (GenericValue::Float(1.5), "float4", 700),
        (GenericValue::Double(-0.1), "float8", 701),
        (
            GenericValue::Decimal(Decimal::from_str("1.50").unwrap()),
            "numeric",
            1700,
        ),
        (GenericValue::String("zażółć".to_owned()), "text", 25),
        (
            GenericValue::BigDecimal(BigDecimal::parse("1e400").unwrap()),
            "text",
            25,
        ),
        (GenericValue::Uuid(uuid()), "uuid", 2950),
        (GenericValue::Date(date()), "date", 1082),
        (GenericValue::Time(time()), "time", 1083),
        (GenericValue::Timestamp(timestamp()), "timestamp", 1114),
        (GenericValue::TimestampTz(instant()), "timestamptz", 1184),
        (GenericValue::Bytes(vec![0, 1, 0xff]), "bytea", 17),
    ]
}

/// The bytes `value`'s own `ToSql` writes for `ty`.
fn encoded<T: ToSql>(value: T, ty: &Type) -> Vec<u8> {
    let mut out = BytesMut::new();
    value.to_sql(ty, &mut out).unwrap();
    out.to_vec()
}

/// The bytes a parameter writes when asked for as `ty`.
fn sent(value: &GenericValue, ty: &Type) -> Vec<u8> {
    let mut out = BytesMut::new();
    param(value).unwrap().to_sql_checked(ty, &mut out).unwrap();
    out.to_vec()
}

#[test]
fn every_value_is_declared_as_the_type_its_text_names() {
    for (value, name, oid) in every_kind() {
        let declared = param(&value).unwrap().ty;

        assert_eq!(declared.name(), name, "{value:?}");
        assert_eq!(declared.oid(), oid, "{value:?}");
        assert_eq!(bound_type(&value).unwrap(), declared, "{value:?}");
    }
}

#[test]
fn an_array_is_declared_as_the_array_of_its_elements_type() {
    for (value, name, _) in every_kind() {
        let array = GenericValue::Array(vec![value.clone(), value]);

        let declared = param(&array).unwrap().ty;

        assert_eq!(declared.name(), format!("_{name}"));
        assert_eq!(
            declared.kind(),
            &Kind::Array(bound_type(&array_member(&array)).unwrap())
        );
    }
}

fn array_member(array: &GenericValue) -> GenericValue {
    match array {
        GenericValue::Array(items) => items.first().cloned().unwrap(),
        _ => unreachable!("an array"),
    }
}

#[test]
fn a_parameter_encodes_as_its_inner_value_does() {
    for (value, _, _) in every_kind() {
        let ty = bound_type(&value).unwrap();
        let expected = match &value {
            GenericValue::Bool(v) => encoded(*v, &ty),
            GenericValue::SmallInt(v) => encoded(*v, &ty),
            GenericValue::Int(v) => encoded(*v, &ty),
            GenericValue::BigInt(v) => encoded(*v, &ty),
            GenericValue::Float(v) => encoded(*v, &ty),
            GenericValue::Double(v) => encoded(*v, &ty),
            GenericValue::Decimal(v) => encoded(*v, &ty),
            GenericValue::String(v) => encoded(v.as_str(), &ty),
            GenericValue::BigDecimal(v) => encoded(v.as_str(), &ty),
            GenericValue::Uuid(v) => encoded(*v, &ty),
            GenericValue::Date(v) => encoded(*v, &ty),
            GenericValue::Time(v) => encoded(*v, &ty),
            GenericValue::Timestamp(v) => encoded(*v, &ty),
            GenericValue::TimestampTz(v) => encoded(*v, &ty),
            GenericValue::Bytes(v) => encoded(v.as_slice(), &ty),
            GenericValue::Null | GenericValue::Array(_) | GenericValue::Map(_) => {
                unreachable!("every_kind holds scalars")
            }
        };

        assert_eq!(sent(&value, &ty), expected, "{value:?}");
    }
}

#[test]
fn an_array_parameter_encodes_as_a_vec_of_its_elements_does() {
    let ints = GenericValue::Array(vec![GenericValue::BigInt(1), GenericValue::BigInt(-2)]);
    let texts = GenericValue::Array(vec![
        GenericValue::String("a".to_owned()),
        GenericValue::BigDecimal(BigDecimal::parse("1e400").unwrap()),
    ]);
    let dates = GenericValue::Array(vec![GenericValue::Date(date())]);

    assert_eq!(
        sent(&ints, &Type::INT8_ARRAY),
        encoded(vec![1_i64, -2], &Type::INT8_ARRAY)
    );
    assert_eq!(
        sent(&texts, &Type::TEXT_ARRAY),
        encoded(vec!["a", "1e400"], &Type::TEXT_ARRAY)
    );
    assert_eq!(
        sent(&dates, &Type::DATE_ARRAY),
        encoded(vec![date()], &Type::DATE_ARRAY)
    );
}

#[test]
fn a_parameter_refuses_another_type() {
    for (value, _, _) in every_kind() {
        let other = if bound_type(&value) == Some(Type::INT4) {
            Type::INT8
        } else {
            Type::INT4
        };
        let mut out = BytesMut::new();

        let refused = param(&value).unwrap().to_sql_checked(&other, &mut out);

        assert!(refused.is_err(), "{value:?}");
    }
}

#[test]
fn an_array_mixing_kinds_is_refused_before_it_is_sent() {
    let mixed = [GenericValue::Array(vec![
        GenericValue::Int(1),
        GenericValue::BigInt(2),
    ])];

    let refused = params(&mixed).unwrap_err().to_string();

    assert!(
        refused.contains("an array parameter mixes kinds"),
        "{refused}"
    );
}

#[test]
fn text_and_big_decimals_share_a_text_array() {
    let shared = [GenericValue::Array(vec![
        GenericValue::String("a".to_owned()),
        GenericValue::BigDecimal(BigDecimal::parse("2.5").unwrap()),
    ])];

    let bound = params(&shared).unwrap();

    assert_eq!(bound.first().unwrap().ty, Type::TEXT_ARRAY);
}

#[test]
fn null_and_map_are_refused_as_parameters() {
    for value in [GenericValue::Null, GenericValue::Map(Default::default())] {
        let refused = params(std::slice::from_ref(&value))
            .unwrap_err()
            .to_string();

        assert!(
            refused.contains("cannot bind null or map as a parameter"),
            "{refused}"
        );
    }
    for array in [
        GenericValue::Array(Vec::new()),
        GenericValue::Array(vec![GenericValue::Null]),
    ] {
        assert!(params(std::slice::from_ref(&array)).is_err(), "{array:?}");
    }
}

#[test]
fn a_decimal_keeps_its_scale() {
    let value = GenericValue::Decimal(Decimal::from_str("1.50").unwrap());

    let bytes = sent(&value, &Type::NUMERIC);

    assert_eq!(bytes.get(6..8), Some(&[0, 2][..]), "{bytes:?}");
}

#[test]
fn the_binds_carry_each_parameters_declared_type() {
    let values = [
        GenericValue::Int(1),
        GenericValue::Array(vec![GenericValue::BigInt(1)]),
    ];
    let bound = params(&values).unwrap();

    let types: Vec<Type> = binds(&bound).into_iter().map(|(_, ty)| ty).collect();

    assert_eq!(types, [Type::INT4, Type::INT8_ARRAY]);
}
