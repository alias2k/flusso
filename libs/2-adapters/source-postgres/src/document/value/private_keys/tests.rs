#![allow(clippy::unwrap_used)]

use kernel::{AggregateOp, Field, FieldSource, FlussoType, Geo, Script};
use proptest::prelude::*;

use super::super::differential::{
    Case, VALUES, aggregate, belongs_to, col, column, has_many, join, render, scalar_types,
};
use super::{DISGUISE, REFUSED, disguise};

/// Stands for the key under test in a generated document.
const KEY: &str = "KEY";

/// Every kind of field a document can hold, each named `f`.
fn every_kind() -> Vec<Field> {
    let map = |values| FlussoType::Map {
        values: Box::new(values),
    };
    let mut types: Vec<FlussoType> = scalar_types().into_iter().map(|(_, ty)| ty).collect();
    types.extend([
        FlussoType::Decimal,
        map(FlussoType::Decimal),
        map(FlussoType::Float),
    ]);

    let number = || col("v").into();
    let mut kinds = vec![
        aggregate("f", AggregateOp::Count, None),
        aggregate("f", AggregateOp::Exists, None),
        aggregate("f", AggregateOp::Avg(number()), None),
        aggregate("f", AggregateOp::Max(number()), None),
    ];
    for ty in types {
        kinds.extend([
            column("f", ty.clone(), false),
            column("f", ty.clone(), true),
            aggregate("f", AggregateOp::Sum(number()), Some(ty.clone())),
            aggregate("f", AggregateOp::Min(number()), Some(ty.clone())),
            aggregate("f", AggregateOp::Max(number()), Some(ty.clone())),
            aggregate("f", AggregateOp::Ids { element_type: ty }, None),
        ]);
    }
    kinds.extend(
        [
            FieldSource::Geo(Geo {
                lat: col("lat"),
                lon: col("lon"),
                nullable: true,
            }),
            FieldSource::Script(Script {
                source: "1".to_owned(),
                ty: FlussoType::Double,
                nullable: true,
                array: false,
                enum_order: Vec::new(),
                subfields: true,
            }),
            FieldSource::Constant(kernel::GenericValue::BigInt(5)),
            FieldSource::Group(Vec::new()),
        ]
        .map(|source| with_source(column("f", FlussoType::Json, false), source)),
    );
    kinds
}

fn with_source(mut field: Field, source: FieldSource) -> Field {
    field.source = source;
    field
}

/// Where a field sits in the document.
#[derive(Debug, Clone, Copy)]
enum Place {
    Root,
    Group,
    HasMany,
    BelongsTo,
    /// No field is declared under the value's key.
    Unread,
}

impl Place {
    fn case(self, field: Field, value: &str) -> Case {
        let item = format!(r#"{{"f":{value}}}"#);
        let (fields, doc) = match self {
            Self::Root => (vec![field], item),
            Self::Unread => (vec![field], format!(r#"{{"other":{value},"f":1}}"#)),
            Self::Group => {
                let group = column("g", FlussoType::Json, false);
                let group = with_source(group, FieldSource::Group(vec![field]));
                (vec![group], format!(r#"{{"g":{item}}}"#))
            }
            Self::HasMany => (
                vec![join("g", has_many(), vec![field], true)],
                format!(r#"{{"g":[{item},{item}]}}"#),
            ),
            Self::BelongsTo => (
                vec![join("g", belongs_to(), vec![field], false)],
                format!(r#"{{"g":{item}}}"#),
            ),
        };
        Case {
            name: String::new(),
            fields,
            doc,
        }
    }
}

/// JSON holding [`KEY`] as a key, first in its object or not, and in strings
/// that are not keys.
fn json() -> impl Strategy<Value = String> {
    let leaf = prop_oneof![
        4 => proptest::sample::select(VALUES).prop_map(str::to_owned),
        2 => "-?[1-9][0-9]{0,39}(\\.[0-9]{1,20})?",
        1 => proptest::sample::select(&[r#""KEY""#, r#""\"KEY\":1""#, r#""\\""#][..])
            .prop_map(str::to_owned),
    ];
    let key = proptest::sample::select(&[KEY, KEY, "a", "b c", "\\\\", "\\\""][..]);
    leaf.prop_recursive(5, 24, 4, move |inner| {
        prop_oneof![
            4 => proptest::collection::vec((key.clone(), inner.clone(), "[ \n]?"), 0..4)
                .prop_map(|entries| {
                    let entries: Vec<_> = entries
                        .iter()
                        .map(|(key, value, space)| format!(r#"{space}"{key}"{space}:{value}"#))
                        .collect();
                    format!("{{{}}}", entries.join(","))
                }),
            2 => proptest::collection::vec(inner.clone(), 0..4)
                .prop_map(|items| format!("[{}]", items.join(", "))),
            1 => (inner, 115_usize..130).prop_map(|(value, levels)| {
                format!("{}{value}{}", "[".repeat(levels), "]".repeat(levels))
            }),
        ]
    })
}

proptest! {
    // Regression: #594.
    #[test]
    fn serde_jsons_private_key_reads_as_any_other_key(
        value in json(),
        place in proptest::sample::select(&[
            Place::Root,
            Place::Group,
            Place::HasMany,
            Place::BelongsTo,
            Place::Unread,
        ][..]),
        (written, read) in proptest::sample::select(vec![
            (REFUSED.to_owned(), REFUSED.to_owned()),
            (REFUSED.replace('$', "\\u0024"), REFUSED.to_owned()),
            (format!("{REFUSED}x"), format!("{REFUSED}x")),
            (format!("{DISGUISE}{REFUSED}"), format!("{DISGUISE}{REFUSED}")),
        ]),
    ) {
        let ordinary = read.replace('_', "X");
        for field in every_kind() {
            let field_of = || field.clone();
            let expected = render(&place.case(field_of(), &value.replace(KEY, &ordinary)))
                .replace(&ordinary, &read);

            let actual = render(&place.case(field_of(), &value.replace(KEY, &written)));

            prop_assert_eq!(actual, expected, "{:?}", field.source);
        }
    }
}

#[test]
fn only_a_key_is_disguised() {
    for text in [
        format!(r#""{REFUSED}""#),
        format!(r#"["{REFUSED}", ":"]"#),
        format!(r#"{{"a":"\"{REFUSED}\":1"}}"#),
        format!(r#"{{"a{REFUSED}":1}}"#),
        format!(r#"{{"{REFUSED}"#),
        "{}".to_owned(),
    ] {
        assert_eq!(disguise(text.as_bytes()), None, "{text}");
    }
}
