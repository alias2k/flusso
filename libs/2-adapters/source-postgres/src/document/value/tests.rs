#![allow(clippy::unwrap_used)]
use super::*;
use kernel::{Column, ColumnName, FieldName};
use serde_json::json;

fn column_field(name: &str, ty: FlussoType) -> Field {
    Field {
        field: FieldName::try_new(name).unwrap(),
        options: Default::default(),
        emit: true,
        source: FieldSource::Column(Column {
            column: ColumnName::try_new(name).unwrap(),
            ty,
            nullable: true,
            transforms: Vec::new(),
            default: None,
            enum_order: Vec::new(),
            subfields: true,
            indexed: true,
            array: false,
        }),
    }
}

fn body(doc: serde_json::Value, fields: &[Field]) -> BTreeMap<String, GenericValue> {
    body_text(&doc.to_string(), fields)
}

#[test]
fn coerces_each_leaf_to_its_declared_type() {
    let fields = vec![
        column_field("uid", FlussoType::Uuid),
        column_field("born", FlussoType::Date),
        column_field("seen", FlussoType::Timestamp),
        column_field("clock", FlussoType::Timestamp),
        column_field("at", FlussoType::Timestamp),
        column_field("small", FlussoType::Short),
        column_field("n", FlussoType::Integer),
        column_field("big", FlussoType::Long),
        column_field("ratio", FlussoType::Double),
        column_field("name", FlussoType::Keyword),
    ];
    let map = body(
        json!({
            "uid": "11111111-1111-1111-1111-111111111111",
            "born": "2024-01-02",
            "seen": "2024-01-02T03:04:05+00:00",
            "clock": "2024-01-02T03:04:05",
            "at": "03:04:05",
            "small": 7,
            "n": 70,
            "big": 9_000_000_000_i64,
            "ratio": 1.5,
            "name": "ada",
        }),
        &fields,
    );
    assert!(matches!(map.get("uid"), Some(GenericValue::Uuid(_))));
    assert!(matches!(map.get("born"), Some(GenericValue::Date(_))));
    assert!(matches!(
        map.get("seen"),
        Some(GenericValue::TimestampTz(_))
    ));
    assert!(matches!(map.get("clock"), Some(GenericValue::Timestamp(_))));
    assert!(matches!(map.get("at"), Some(GenericValue::Time(_))));
    assert_eq!(map.get("small"), Some(&GenericValue::SmallInt(7)));
    assert_eq!(map.get("n"), Some(&GenericValue::Int(70)));
    assert_eq!(map.get("big"), Some(&GenericValue::BigInt(9_000_000_000)));
    assert_eq!(map.get("ratio"), Some(&GenericValue::Double(1.5)));
    assert_eq!(
        map.get("name"),
        Some(&GenericValue::String("ada".to_owned()))
    );
}

#[test]
fn an_unparseable_value_falls_back_untyped_rather_than_failing() {
    let fields = vec![column_field("uid", FlussoType::Uuid)];
    let map = body(json!({ "uid": "not-a-uuid" }), &fields);
    assert_eq!(
        map.get("uid"),
        Some(&GenericValue::String("not-a-uuid".to_owned()))
    );
}

#[test]
fn a_null_leaf_stays_null_for_any_type() {
    let fields = vec![column_field("born", FlussoType::Date)];
    let map = body(json!({ "born": null }), &fields);
    assert_eq!(map.get("born"), Some(&GenericValue::Null));
}

fn array_field(name: &str, ty: FlussoType, default: Option<GenericValue>) -> Field {
    let mut field = column_field(name, ty);
    if let FieldSource::Column(column) = &mut field.source {
        column.array = true;
        column.default = default;
    }
    field
}

fn strings(items: &[&str]) -> GenericValue {
    GenericValue::Array(
        items
            .iter()
            .map(|item| GenericValue::String((*item).to_owned()))
            .collect(),
    )
}

#[test]
fn an_array_column_drops_null_elements_and_wraps_a_lone_value() {
    let fields = vec![
        array_field("tags", FlussoType::Keyword, None),
        array_field("solo", FlussoType::Keyword, None),
        array_field("none", FlussoType::Keyword, None),
        array_field("empty", FlussoType::Keyword, None),
        array_field("days", FlussoType::Date, None),
    ];
    let map = body(
        json!({
            "tags": ["urgent", null, "fragile"],
            "solo": "urgent",
            "none": null,
            "empty": [],
            "days": ["2024-01-02", null],
        }),
        &fields,
    );
    assert_eq!(map["tags"], strings(&["urgent", "fragile"]));
    assert_eq!(map["solo"], strings(&["urgent"]));
    assert_eq!(map["none"], GenericValue::Null);
    assert_eq!(map["empty"], GenericValue::Array(Vec::new()));
    assert_eq!(
        map["days"],
        GenericValue::Array(vec![GenericValue::Date(
            NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()
        )])
    );
}

#[test]
fn a_null_array_column_takes_its_default_list_coerced_to_the_element_type() {
    let fields = vec![
        array_field("tags", FlussoType::Keyword, Some(strings(&["general"]))),
        array_field(
            "scores",
            FlussoType::Integer,
            Some(GenericValue::Array(vec![GenericValue::BigInt(1)])),
        ),
    ];
    let map = body(json!({ "tags": null, "scores": null }), &fields);
    assert_eq!(map["tags"], strings(&["general"]));
    assert_eq!(
        map["scores"],
        GenericValue::Array(vec![GenericValue::Int(1)])
    );

    let map = body(json!({ "tags": ["vip"], "scores": [] }), &fields);
    assert_eq!(map["tags"], strings(&["vip"]));
    assert_eq!(map["scores"], GenericValue::Array(Vec::new()));
}

#[test]
fn a_json_array_column_keeps_structured_elements_and_drops_only_top_level_nulls() {
    let fields = vec![
        array_field("notes", FlussoType::Json, None),
        array_field("one", FlussoType::Json, None),
    ];
    let map = body(
        json!({ "notes": [{ "a": null }, null, [1, null]], "one": { "a": 1 } }),
        &fields,
    );
    assert_eq!(
        map["notes"],
        GenericValue::Array(vec![
            GenericValue::Map(BTreeMap::from([("a".to_owned(), GenericValue::Null)])),
            GenericValue::Array(vec![GenericValue::BigInt(1), GenericValue::Null]),
        ])
    );
    assert_eq!(
        map["one"],
        GenericValue::Array(vec![GenericValue::Map(BTreeMap::from([(
            "a".to_owned(),
            GenericValue::BigInt(1)
        )]))])
    );
}

#[test]
fn a_structured_element_in_a_scalar_array_fails_the_document_at_its_path() {
    let fields = vec![array_field("tags", FlussoType::Keyword, None)];
    let failure = build(&json!({ "tags": ["a", { "b": 1 }] }).to_string(), &fields).unwrap_err();
    assert_eq!(failure.field, "tags");
    assert!(
        failure.message.contains("an object at [1]"),
        "{}",
        failure.message
    );

    let failure = build(&json!({ "tags": [["a"]] }).to_string(), &fields).unwrap_err();
    assert!(
        failure.message.contains("an array at [0]"),
        "{}",
        failure.message
    );

    let failure = build(&json!({ "tags": { "b": 1 } }).to_string(), &fields).unwrap_err();
    assert!(
        failure.message.starts_with("the column holds an object,"),
        "{}",
        failure.message
    );

    let joined = vec![Field {
        field: FieldName::try_new("items").unwrap(),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(kernel::Join {
            table: kernel::TableName::try_new("items").unwrap(),
            kind: kernel::JoinKind::HasMany {
                foreign_key: ColumnName::try_new("order_id").unwrap(),
            },
            primary_key: ColumnName::try_new("id").unwrap(),
            nullable: false,
            filters: None,
            order_by: None,
            limit: None,
            fields: fields.clone(),
            indexed: true,
            on: Vec::new(),
        })),
    }];
    let failure = build(
        &json!({ "items": [{ "tags": ["a"] }, { "tags": [{}] }] }).to_string(),
        &joined,
    )
    .unwrap_err();
    assert_eq!(failure.field, "items[1].tags");
}

#[test]
fn a_binary_value_reads_back_as_the_bytes_postgres_rendered_in_hex() {
    let fields = vec![
        column_field("blob", FlussoType::Binary),
        column_field("empty", FlussoType::Binary),
        column_field("upper", FlussoType::Binary),
        array_field("blobs", FlussoType::Binary, None),
    ];
    let map = body(
        json!({
            "blob": "\\x00ff7f80",
            "empty": "\\x",
            "upper": "\\xABCD",
            "blobs": ["\\x01", null, "\\x0203"],
        }),
        &fields,
    );
    assert_eq!(
        map.get("blob"),
        Some(&GenericValue::Bytes(vec![0x00, 0xff, 0x7f, 0x80]))
    );
    assert_eq!(map.get("empty"), Some(&GenericValue::Bytes(Vec::new())));
    assert_eq!(
        map.get("upper"),
        Some(&GenericValue::Bytes(vec![0xab, 0xcd]))
    );
    assert_eq!(
        map.get("blobs"),
        Some(&GenericValue::Array(vec![
            GenericValue::Bytes(vec![0x01]),
            GenericValue::Bytes(vec![0x02, 0x03]),
        ]))
    );
}

#[test]
fn a_binary_value_that_is_not_postgres_hex_stays_as_it_reads() {
    let fields = vec![
        column_field("odd", FlussoType::Binary),
        column_field("bare", FlussoType::Binary),
        column_field("junk", FlussoType::Binary),
    ];
    let map = body(
        json!({ "odd": "\\x012", "bare": "0102", "junk": "\\x+1" }),
        &fields,
    );
    assert_eq!(map.get("odd"), Some(&GenericValue::String("\\x012".into())));
    assert_eq!(map.get("bare"), Some(&GenericValue::String("0102".into())));
    assert_eq!(map.get("junk"), Some(&GenericValue::String("\\x+1".into())));
}

#[test]
fn a_binary_ids_aggregate_reads_back_as_bytes() {
    let aggregate = Aggregate {
        table: kernel::TableName::try_new("files").unwrap(),
        op: AggregateOp::Ids {
            element_type: FlussoType::Binary,
        },
        key: kernel::AggregateKey::Direct(ColumnName::try_new("owner_id").unwrap()),
        value_type: None,
        filters: None,
        distinct: false,
        via: Vec::new(),
        on: Vec::new(),
    };
    let fields = [Field {
        field: FieldName::try_new("files").unwrap(),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(aggregate)),
    }];
    let doc = body(json!({ "files": ["\\x0a", "\\x0b"] }), &fields);
    assert_eq!(
        doc["files"],
        GenericValue::Array(vec![
            GenericValue::Bytes(vec![0x0a]),
            GenericValue::Bytes(vec![0x0b]),
        ])
    );
}

fn constant_field(name: &str, value: GenericValue) -> Field {
    Field {
        field: FieldName::try_new(name).unwrap(),
        options: Default::default(),
        emit: true,
        source: FieldSource::Constant(value),
    }
}

#[test]
fn a_constant_builds_the_value_the_schema_holds_whatever_the_query_read() {
    let object = GenericValue::Map(BTreeMap::from([
        ("a".to_owned(), GenericValue::BigInt(1)),
        (
            "b".to_owned(),
            GenericValue::Array(vec![GenericValue::String("x".to_owned())]),
        ),
    ]));
    let constants = [
        ("text", GenericValue::String("crm".to_owned())),
        ("number", GenericValue::BigInt(5)),
        ("fraction", GenericValue::Decimal("1.5".parse().unwrap())),
        ("flag", GenericValue::Bool(true)),
        ("object", object),
        (
            "list",
            GenericValue::Array(vec![
                GenericValue::String("a".to_owned()),
                GenericValue::String("b".to_owned()),
            ]),
        ),
        ("nothing", GenericValue::Null),
    ];
    let fields: Vec<Field> = constants
        .iter()
        .map(|(name, value)| constant_field(name, value.clone()))
        .collect();
    let map = body(
        json!({
            "text": "crm",
            "number": "5",
            "fraction": "1.5",
            "flag": "true",
            "object": null,
            "list": null,
            "nothing": null,
        }),
        &fields,
    );
    for (name, value) in &constants {
        assert_eq!(map.get(*name), Some(value), "{name}");
    }
}

/// A `map` over a `jsonb` column keeps a key whose value is JSON `null`: the
/// document carries `{"x": null}`, so a typed map value must read `null`
/// (`HashMap<String, Option<String>>`) to read every document (issue #294).
#[test]
fn a_map_keeps_a_key_whose_value_is_null() {
    let fields = [column_field(
        "labels",
        FlussoType::Map {
            values: Box::new(FlussoType::Keyword),
        },
    )];
    let doc = body(json!({ "labels": { "x": null, "y": "a" } }), &fields);
    let GenericValue::Map(labels) = &doc["labels"] else {
        panic!("expected a map, got {:?}", doc["labels"]);
    };
    assert_eq!(labels.get("x"), Some(&GenericValue::Null));
    assert_eq!(labels.get("y"), Some(&GenericValue::String("a".into())));
}

/// A `timetz` column under a schema `timestamp` reads as none of the typed
/// date variants, so it is kept as the text Postgres wrote: the query
/// manual's date table lists it as read by `String` only (issue #294).
#[test]
fn a_time_with_a_zone_stays_the_text_postgres_wrote() {
    let fields = [column_field("at", FlussoType::Timestamp)];
    let doc = body(json!({ "at": "03:04:05.123456+02" }), &fields);
    assert_eq!(doc["at"], GenericValue::String("03:04:05.123456+02".into()));
}

/// A `default` list never holds a timestamp when it comes from a schema file,
/// but a hand-written `flusso.lock` (`Timestamp = "…"`) or a designer request
/// can carry one. It reaches the document in the ISO 8601 form `sink::to_json`
/// writes a timestamp in: as the timestamp itself under a `timestamp` field,
/// as that text under a `keyword` one.
#[test]
fn a_timestamp_in_a_default_list_reads_as_the_iso_8601_form() {
    let stamp = GenericValue::Timestamp("2024-01-02T03:04:05.123".parse().unwrap());
    let fields = vec![
        array_field(
            "seen",
            FlussoType::Timestamp,
            Some(GenericValue::Array(vec![stamp.clone()])),
        ),
        array_field(
            "labels",
            FlussoType::Keyword,
            Some(GenericValue::Array(vec![stamp.clone()])),
        ),
    ];
    let map = body(json!({ "seen": null, "labels": null }), &fields);
    assert_eq!(map["seen"], GenericValue::Array(vec![stamp]));
    assert_eq!(map["labels"], strings(&["2024-01-02T03:04:05.123"]));
}

/// `doc` as the query returns it: JSON text, parsed as the builder parses it,
/// so a number keeps the digits Postgres wrote.
fn body_text(doc: &str, fields: &[Field]) -> BTreeMap<String, GenericValue> {
    match build(doc, fields).unwrap() {
        GenericValue::Map(map) => map,
        other => panic!("expected a map document, got {other:?}"),
    }
}

/// Build the document `doc` (JSON text) for `fields`.
fn build(doc: &str, fields: &[Field]) -> Result<GenericValue, BuildFailure> {
    match coerce_document(doc.as_bytes(), fields, &DocumentPlan::new(fields)) {
        Ok(body) => Ok(body),
        Err(DocumentError::Failed(failure)) => Err(failure),
        Err(DocumentError::Malformed(error)) => panic!("malformed {doc}: {error:?}"),
    }
}

/// The exact decimal text `value` carries, `None` when it is not an exact
/// decimal number.
fn exact_decimal(value: Option<&GenericValue>) -> Option<String> {
    match value? {
        GenericValue::BigDecimal(d) => Some(d.as_str().to_owned()),
        _ => None,
    }
}

fn aggregate_field(name: &str, op: AggregateOp, value_type: Option<FlussoType>) -> Field {
    Field {
        field: FieldName::try_new(name).unwrap(),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(Aggregate {
            table: kernel::TableName::try_new("parts").unwrap(),
            op,
            key: kernel::AggregateKey::Direct(ColumnName::try_new("owner_id").unwrap()),
            value_type,
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: Vec::new(),
        })),
    }
}

/// Every digit of a `numeric` reaches a `decimal` field, inside
/// `rust_decimal`'s range or past it (issue #327): a value past ±7.9e28 or with
/// more than 28 fractional digits is still a number, never a string, and a
/// value within it keeps the digits `f64` would round away, trailing zeros
/// included.
#[test]
fn a_decimal_keeps_every_digit_postgres_wrote() {
    let cases = [
        ("past", "1000000000000000000000000000000"),
        ("negative", "-1000000000000000000000000000000.5"),
        ("fraction", "0.123456789012345678901234567890"),
        ("wide", "1234567890.123456789"),
        ("scale", "12.50"),
        ("small", "0.5"),
        ("whole", "42"),
    ];
    let fields: Vec<Field> = cases
        .iter()
        .map(|(name, _)| column_field(name, FlussoType::Decimal))
        .collect();
    let doc = format!(
        "{{{}}}",
        cases
            .iter()
            .map(|(name, text)| format!("\"{name}\": {text}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let map = body_text(&doc, &fields);
    for (name, text) in cases {
        assert_eq!(
            exact_decimal(map.get(name)).as_deref(),
            Some(text),
            "{name}: {:?}",
            map.get(name)
        );
    }
}

/// The elements of a `decimal` array column, `sum`/`min`/`max` with a
/// `decimal` result, and `ids` of `decimal` keys keep every digit too.
#[test]
fn a_decimal_array_and_aggregates_keep_every_digit() {
    let big = "1000000000000000000000000000000";
    let fraction = "0.123456789012345678901234567890";
    let fields = vec![
        array_field("amounts", FlussoType::Decimal, None),
        aggregate_field(
            "total",
            AggregateOp::Sum(ColumnName::try_new("v").unwrap().into()),
            Some(FlussoType::Decimal),
        ),
        aggregate_field(
            "least",
            AggregateOp::Min(ColumnName::try_new("v").unwrap().into()),
            Some(FlussoType::Decimal),
        ),
        aggregate_field(
            "most",
            AggregateOp::Max(ColumnName::try_new("v").unwrap().into()),
            Some(FlussoType::Decimal),
        ),
        aggregate_field(
            "keys",
            AggregateOp::Ids {
                element_type: FlussoType::Decimal,
            },
            None,
        ),
    ];
    let map = body_text(
        &format!(
            r#"{{"amounts": [{big}, null, {fraction}], "total": {big}, "least": {fraction},
                "most": {big}, "keys": [{big}, {fraction}]}}"#
        ),
        &fields,
    );
    for name in ["amounts", "keys"] {
        let Some(GenericValue::Array(items)) = map.get(name) else {
            panic!("{name}: expected an array, got {:?}", map.get(name));
        };
        let texts: Vec<Option<String>> = items.iter().map(|i| exact_decimal(Some(i))).collect();
        assert_eq!(
            texts,
            [Some(big.to_owned()), Some(fraction.to_owned())],
            "{name}"
        );
    }
    for (name, text) in [("total", big), ("least", fraction), ("most", big)] {
        assert_eq!(
            exact_decimal(map.get(name)).as_deref(),
            Some(text),
            "{name}: {:?}",
            map.get(name)
        );
    }
}

/// A `double` field over a `numeric` past `rust_decimal`'s range is the
/// nearest `f64`, as for any other `double`.
#[test]
fn a_double_past_the_decimal_range_is_the_nearest_double() {
    let fields = vec![column_field("ratio", FlussoType::Double)];
    let map = body_text(r#"{"ratio": 1000000000000000000000000000000}"#, &fields);
    assert_eq!(map.get("ratio"), Some(&GenericValue::Double(1e30)));
}

/// `NaN`, `Infinity` and `-Infinity` have no JSON number: Postgres writes them
/// as strings, and the string passes through to the sink under any field, a
/// declared `decimal` included, as an array element and an aggregate too. The
/// sink's `on_error` decides; a field that never reaches the index (`emit:
/// false`, an unindexed join, `ignore_malformed`, a namesake's discarded value)
/// keeps it without trouble (issue #327's review).
#[test]
fn a_non_finite_number_passes_through_as_postgres_wrote_it() {
    let nan = |text: &str| GenericValue::String(text.to_owned());
    for text in ["NaN", "Infinity", "-Infinity"] {
        for ty in [
            FlussoType::Decimal,
            FlussoType::Double,
            FlussoType::Float,
            FlussoType::Long,
        ] {
            let fields = vec![column_field("n", ty.clone())];
            let map = body(json!({ "n": text }), &fields);
            assert_eq!(map.get("n"), Some(&nan(text)), "{text} as {ty:?}");
        }
        let fields = vec![array_field("amounts", FlussoType::Decimal, None)];
        let map = body(json!({ "amounts": [1, text] }), &fields);
        let Some(GenericValue::Array(items)) = map.get("amounts") else {
            panic!("{text}: {map:?}");
        };
        assert_eq!(items.get(1), Some(&nan(text)), "{text}");

        let fields = vec![
            aggregate_field(
                "total",
                AggregateOp::Sum(ColumnName::try_new("v").unwrap().into()),
                Some(FlussoType::Decimal),
            ),
            aggregate_field(
                "mean",
                AggregateOp::Avg(ColumnName::try_new("v").unwrap().into()),
                None,
            ),
            aggregate_field(
                "keys",
                AggregateOp::Ids {
                    element_type: FlussoType::Decimal,
                },
                None,
            ),
        ];
        let map = body(
            json!({ "total": text, "mean": text, "keys": [text] }),
            &fields,
        );
        assert_eq!(map.get("total"), Some(&nan(text)));
        assert_eq!(map.get("mean"), Some(&nan(text)));
        assert_eq!(map.get("keys"), Some(&GenericValue::Array(vec![nan(text)])));
    }
}

/// A `map` with `values: decimal` keeps every digit of each value, as any
/// declared `decimal` does; a value that is no number keeps its fallback.
#[test]
fn a_decimal_map_keeps_every_digit_of_each_value() {
    let fields = vec![column_field(
        "m",
        FlussoType::Map {
            values: Box::new(FlussoType::Decimal),
        },
    )];
    let map = body_text(
        r#"{"m": {"x": 1234567890.123456789, "y": 12.50, "z": null, "w": "abc",
                  "v": 1000000000000000000000000000000}}"#,
        &fields,
    );
    let Some(GenericValue::Map(values)) = map.get("m") else {
        panic!("expected a map, got {map:?}");
    };
    assert_eq!(
        exact_decimal(values.get("x")).as_deref(),
        Some("1234567890.123456789")
    );
    assert_eq!(exact_decimal(values.get("y")).as_deref(), Some("12.50"));
    assert_eq!(
        exact_decimal(values.get("v")).as_deref(),
        Some("1000000000000000000000000000000")
    );
    assert_eq!(values.get("z"), Some(&GenericValue::Null));
    assert_eq!(values.get("w"), Some(&GenericValue::String("abc".into())));
}

/// A value nested past `serde_json`'s 128 levels under a declared `decimal`
/// (a scalar, an array element, an `ids` key) fails the read as the rest of the
/// document does, never reads as `null`; one level less still reads (an array
/// element then fails the document as any structured element does).
#[test]
fn a_decimal_nested_past_the_depth_limit_fails_the_read() {
    let fields = vec![
        column_field("d", FlussoType::Decimal),
        array_field("ds", FlussoType::Decimal, None),
        aggregate_field(
            "keys",
            AggregateOp::Ids {
                element_type: FlussoType::Decimal,
            },
            None,
        ),
    ];
    let plan = DocumentPlan::new(&fields);
    // The root object is one level and an array of decimals another, so a
    // value at `d` may open 126 more, one inside `ds` or `keys` 125.
    let nested = |levels: usize| format!("{}1{}", "[".repeat(levels), "]".repeat(levels));
    for (key, inside) in [("d", 0), ("ds", 1), ("keys", 1)] {
        let wrap = |levels: usize| {
            let value = nested(levels);
            if inside == 0 {
                format!(r#"{{"{key}": {value}}}"#)
            } else {
                format!(r#"{{"{key}": [{value}]}}"#)
            }
        };
        let fits = 126 - inside;
        assert!(
            !matches!(
                coerce_document(wrap(fits).as_bytes(), &fields, &plan),
                Err(DocumentError::Malformed(_))
            ),
            "{key} at {fits} levels reads"
        );
        assert!(
            matches!(
                coerce_document(wrap(fits + 1).as_bytes(), &fields, &plan),
                Err(DocumentError::Malformed(_))
            ),
            "{key} at {} levels fails the read",
            fits + 1
        );
    }
}

/// A document whose JSON can't be read names the deepest field the read got
/// to.
// Regression: #600.
#[test]
fn an_unreadable_document_names_the_deepest_field_the_read_got_to() {
    let in_source = |name: &str, source: FieldSource| Field {
        source,
        ..column_field(name, FlussoType::Json)
    };
    let inner = in_source(
        "inner",
        FieldSource::Group(vec![
            column_field("doc", FlussoType::Json),
            column_field("price", FlussoType::Decimal),
        ]),
    );
    let lines = in_source(
        "lines",
        FieldSource::Relation(Relation::Join(kernel::Join {
            table: kernel::TableName::try_new("lines").unwrap(),
            kind: kernel::JoinKind::HasMany {
                foreign_key: ColumnName::try_new("order_id").unwrap(),
            },
            primary_key: ColumnName::try_new("id").unwrap(),
            nullable: false,
            filters: None,
            order_by: None,
            limit: None,
            fields: vec![inner],
            indexed: true,
            on: Vec::new(),
        })),
    );
    let fields = [column_field("name", FlussoType::Keyword), lines];
    let plan = DocumentPlan::new(&fields);
    let deep = format!("{}{}", "[".repeat(200), "]".repeat(200));

    for (doc, expected) in [
        (
            format!(r#"{{"lines": [{{}}, {{"inner": {{"doc": {deep}}}}}]}}"#),
            "lines[1].inner.doc",
        ),
        (
            format!(r#"{{"lines": [{{"inner": {{"price": {deep}}}}}]}}"#),
            "lines[0].inner.price",
        ),
        (
            r#"{"lines": [{"inner": {"doc": 1} x}]}"#.to_owned(),
            "lines",
        ),
        (r#"{"name": "\ud800"}"#.to_owned(), "name"),
    ] {
        match coerce_document(doc.as_bytes(), &fields, &plan) {
            Err(DocumentError::Malformed(malformed)) => {
                let failure = malformed.failure().unwrap();
                assert_eq!(failure.field, expected, "{failure}");
                assert_eq!(
                    failure.message.contains("127 levels of nesting"),
                    doc.contains(&deep),
                    "{failure}"
                );
            }
            other => panic!("{doc}: {other:?}"),
        }
    }
}

/// JSON broken outside every field's value is no document's failure: the query
/// did not return what it was written to.
#[test]
fn json_broken_outside_every_field_is_a_query_error() {
    let fields = [column_field("name", FlussoType::Keyword)];
    let plan = DocumentPlan::new(&fields);
    for doc in [
        "",
        "x",
        "\0\0\0\u{1}",
        r#"{"na"#,
        r#"{"name": "a""#,
        r#"{"name": "a"} x"#,
    ] {
        match coerce_document(doc.as_bytes(), &fields, &plan) {
            Err(DocumentError::Malformed(malformed)) => assert!(
                matches!(malformed.failure(), Err(SourceError::Query(_))),
                "{doc}"
            ),
            other => panic!("{doc}: {other:?}"),
        }
    }
}

/// Text that is no number under a `decimal` field keeps its fallback: the
/// string it is.
#[test]
fn text_that_is_no_number_under_a_decimal_stays_a_string() {
    let fields = vec![column_field("n", FlussoType::Decimal)];
    let map = body_text(r#"{"n": "n/a"}"#, &fields);
    assert_eq!(map.get("n"), Some(&GenericValue::String("n/a".into())));
}

/// Two fields sharing a name at one level (issue #284): the query writes both
/// keys, and the document holds the last value read through the first
/// declaration; a first `constant` builds its own value.
#[test]
fn a_namesake_reads_the_last_value_through_the_first_declaration() {
    let fields = vec![
        column_field("n", FlussoType::Decimal),
        column_field("n", FlussoType::Keyword),
    ];
    let map = body_text(r#"{"n": "1", "n": "2.50"}"#, &fields);
    assert_eq!(exact_decimal(map.get("n")).as_deref(), Some("2.50"));

    let fields = vec![
        constant_field("c", GenericValue::BigInt(5)),
        column_field("c", FlussoType::Keyword),
    ];
    let map = body_text(r#"{"c": "5", "c": "x"}"#, &fields);
    assert_eq!(map.get("c"), Some(&GenericValue::BigInt(5)));
}

/// Texts Postgres writes that `serde_json`'s default float parser reads one
/// unit in the last place off (issue #366), each beside the `f64` it names: a
/// `float8` as `json` writes it (its shortest round-trip text, PG 12 on), the
/// same as `jsonb` writes it (a `numeric`, never an exponent), and an `avg`
/// (a `numeric` with 16 or more fractional digits).
const MISREAD: &[(&str, f64)] = &[
    ("906404.2095968979", 906_404.209_596_897_9),
    ("-476228.37297113653", -476_228.372_971_136_53),
    ("15048.112203257973", 15_048.112_203_257_973),
    ("6.676040344723838e+276", 6.676_040_344_723_838e276),
    ("1.856588120474891e-133", 1.856_588_120_474_891e-133),
    ("0.00023707983636504738", 0.000_237_079_836_365_047_38),
    ("4251.1509216589861751", 4_251.150_921_658_987),
    ("271455.3055555555555555", 271_455.305_555_555_56),
];

/// The value `value` reaches the sink as: the `f64` its written JSON number
/// names, read correctly rounded, or the digits of an untyped number past
/// `Decimal`'s range, which is written as a string, as on `main`.
fn indexed(value: &GenericValue) -> f64 {
    let written = serde_json::to_string(&sink::Json(value)).unwrap();
    match serde_json::from_str::<String>(&written) {
        Ok(digits) => digits.parse().unwrap(),
        Err(_) => written.parse().unwrap(),
    }
}

fn assert_same_double(got: f64, want: f64, what: &str) {
    assert_eq!(
        got.to_bits(),
        want.to_bits(),
        "{what}: {got:e} for {want:e}"
    );
}

/// A number Postgres wrote reaches the sink as the very `f64` it names, under a
/// `double` column, a `double` array, an `avg`, a `double` `sum`, and with no
/// declared type (a `json` column), where it reads as an exact `Decimal`
/// (issue #366).
#[test]
fn a_double_is_read_as_the_value_postgres_wrote() {
    let fields = vec![
        column_field("ratio", FlussoType::Double),
        array_field("ratios", FlussoType::Double, None),
        aggregate_field(
            "mean",
            AggregateOp::Avg(ColumnName::try_new("v").unwrap().into()),
            None,
        ),
        aggregate_field(
            "total",
            AggregateOp::Sum(ColumnName::try_new("v").unwrap().into()),
            Some(FlussoType::Double),
        ),
        column_field("raw", FlussoType::Json),
    ];
    for &(text, want) in MISREAD {
        let doc = format!(
            r#"{{"ratio": {text}, "ratios": [{text}], "mean": {text}, "total": {text}, "raw": {{"n": {text}}}}}"#
        );
        let map = body_text(&doc, &fields);
        assert_eq!(map["ratio"], GenericValue::Double(want), "{text}");
        assert_eq!(
            map["ratios"],
            GenericValue::Array(vec![GenericValue::Double(want)]),
            "{text}"
        );
        assert_eq!(map["mean"], GenericValue::Double(want), "{text}");
        assert_eq!(map["total"], GenericValue::Double(want), "{text}");
        for name in ["ratio", "mean"] {
            assert_same_double(indexed(&map[name]), want, &format!("{name} {text}"));
        }
        let GenericValue::Map(raw) = &map["raw"] else {
            panic!("raw: {map:?}");
        };
        assert_same_double(indexed(&raw["n"]), want, &format!("raw {text}"));
    }
}

/// A `float4` is read as the `f32` its text names, not through `f64`: the
/// `f64` nearest `7.038531e-26` lies halfway between two `f32`s and rounds
/// to the wrong one (issue #366). The same under a `float` array, a `float`
/// `sum` and an `ids` of `float` keys.
#[test]
fn a_float_is_read_as_the_single_postgres_wrote() {
    let fields = vec![
        column_field("ratio", FlussoType::Float),
        array_field("ratios", FlussoType::Float, None),
        aggregate_field(
            "total",
            AggregateOp::Sum(ColumnName::try_new("v").unwrap().into()),
            Some(FlussoType::Float),
        ),
        aggregate_field(
            "keys",
            AggregateOp::Ids {
                element_type: FlussoType::Float,
            },
            None,
        ),
    ];
    let text = "7.038531e-26";
    let want: f32 = 7.038_531e-26;
    assert_ne!(text.parse::<f64>().unwrap() as f32, want);
    let doc = format!(
        r#"{{"ratio": {text}, "ratios": [{text}, null], "total": {text}, "keys": [{text}]}}"#
    );
    let map = body_text(&doc, &fields);
    assert_eq!(map["ratio"], GenericValue::Float(want));
    assert_eq!(
        map["ratios"],
        GenericValue::Array(vec![GenericValue::Float(want)])
    );
    assert_eq!(map["total"], GenericValue::Float(want));
    assert_eq!(
        map["keys"],
        GenericValue::Array(vec![GenericValue::Float(want)])
    );
}

/// `text` as Postgres's `float8out` writes `value` (PG 12 on): its shortest
/// round-trip digits, with an exponent below 1e-4 and from 1e15.
fn float8_text(value: f64) -> String {
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap();
    let exponent: i32 = exponent.parse().unwrap();
    if (-4..15).contains(&exponent) {
        value.to_string()
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{mantissa}e{sign}{:02}", exponent.abs())
    }
}

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4096))]

    /// Any finite `float8`, as `json` (`float8out`) and as `jsonb` (plain
    /// digits) write it, is read and indexed as itself under a `double` field
    /// and with no declared type; any finite `float4` under a `float` field
    /// (issue #366).
    #[test]
    fn every_float_postgres_writes_is_read_as_itself(
        bits in proptest::prelude::any::<u64>(),
        single in proptest::prelude::any::<u32>(),
    ) {
        let value = f64::from_bits(bits);
        let single = f32::from_bits(single);
        proptest::prop_assume!(value.is_finite() && single.is_finite());
        let fields = vec![
            column_field("ratio", FlussoType::Double),
            column_field("plain", FlussoType::Double),
            column_field("raw", FlussoType::Json),
            column_field("single", FlussoType::Float),
        ];
        let doc = format!(
            r#"{{"ratio": {}, "plain": {value}, "raw": {}, "single": {single:e}}}"#,
            float8_text(value),
            float8_text(value),
        );
        let map = body_text(&doc, &fields);
        let number: serde_json::Number = serde_json::from_str(&float8_text(value)).unwrap();
        proptest::prop_assert_eq!(&map["raw"], &kernel::untyped_json_number(&number));
        for name in ["ratio", "plain", "raw"] {
            proptest::prop_assert_eq!(indexed(&map[name]).to_bits(), value.to_bits(), "{} {}", name, doc);
        }
        proptest::prop_assert_eq!(&map["single"], &GenericValue::Float(single));
    }
}

/// A declared `float` is what Postgres's own `::float4` cast gives (issue
/// #366's review): a `float8`'s shortest text (10 to 17 digits) rounds its
/// double, so at an exact `f32` midpoint ties go to even as
/// `1.000000059604644775390625::float8::float4` does; a `numeric` past 17 digits
/// parses its text, as `numeric::float4` does. Past `f32`'s range it is
/// infinite (written as `null`, as on 0.17); past `f64`'s the read fails.
#[test]
fn a_float_reads_as_postgres_casts_to_float4() {
    let fields = vec![column_field("ratio", FlussoType::Float)];
    for (text, want) in [
        ("1.0000000596046448", 1.0_f32),
        ("7.038531e-26", 7.038_531e-26),
        ("1.000000059604644775390625000001", 1.000_000_1),
        ("1.000000059604644775390624999999", 1.0),
        ("16777217", 16_777_216.0),
        // `jsonb` writes a large double as plain digits padded with zeros: still a
        // double's 16 digits, an exact `f32` midpoint that `::float4` ties to even.
        ("41515234697240640000", 4.151_523_7e19),
        ("1e39", f32::INFINITY),
        ("-1e39", f32::NEG_INFINITY),
    ] {
        let map = body_text(&format!(r#"{{"ratio": {text}}}"#), &fields);
        assert_eq!(map["ratio"], GenericValue::Float(want), "{text}");
    }
    match coerce_document(br#"{"ratio": 1e400}"#, &fields, &DocumentPlan::new(&fields)) {
        Err(DocumentError::Malformed(_)) => {}
        other => panic!("1e400: {other:?}"),
    }
}

#[test]
fn significant_digits_run_from_the_first_non_zero_digit_to_the_last() {
    for (text, digits) in [
        ("0", 0),
        ("0.000123", 3),
        ("-1.0000000596046448", 17),
        ("1.5e-30", 2),
        ("120", 2),
        ("1000000000000000000", 1),
        ("41515234697240640000", 16),
        ("1.50", 2),
        ("0.0", 0),
        ("100.001", 6),
    ] {
        assert_eq!(super::significant_digits(text), digits, "{text}");
    }
}

/// A double whose shortest text is a whole number (`float8out` writes
/// `-585575545876075`) reads with no declared type as the integer it is, as
/// on 0.17, and is written as that integer.
#[test]
fn an_untyped_whole_number_double_reads_as_an_integer() {
    let value = f64::from_bits(14_051_411_842_135_585_624);
    assert_eq!(float8_text(value), "-585575545876075");
    let fields = vec![column_field("raw", FlussoType::Json)];
    let map = body_text(r#"{"raw": -585575545876075}"#, &fields);
    assert_eq!(map["raw"], GenericValue::BigInt(-585_575_545_876_075));
    assert_same_double(indexed(&map["raw"]), value, "raw");
}

/// `serde_json`'s private `RawValue` key, as a key of the user's own JSON.
const RAW_VALUE_KEY: &str = "$serde_json::private::RawValue";

/// Asserts that every kind of field reading `raw` untyped writes it to the sink as it is.
fn assert_indexed_as_written(raw: &str) {
    let written = |fields: &[Field], doc: &str| {
        let built = build(doc, fields).unwrap();
        serde_json::to_string(&sink::Json(&built)).unwrap()
    };
    let keyed = FlussoType::Map {
        values: Box::new(FlussoType::Keyword),
    };
    let ids = AggregateOp::Ids {
        element_type: FlussoType::Keyword,
    };

    let single = format!(r#"{{"raw":{raw}}}"#);
    for field in [
        column_field("raw", FlussoType::Json),
        column_field("raw", FlussoType::Keyword),
        column_field("raw", keyed),
        aggregate_field(
            "raw",
            AggregateOp::Min(ColumnName::try_new("v").unwrap().into()),
            None,
        ),
        aggregate_field("raw", ids.clone(), None),
    ] {
        assert_eq!(written(&[field], &single), single);
    }

    let list = format!(r#"{{"raw":[{raw}]}}"#);
    for field in [
        array_field("raw", FlussoType::Json, None),
        aggregate_field("raw", ids, None),
    ] {
        assert_eq!(written(&[field], &list), list);
    }

    for ty in [FlussoType::Decimal, FlussoType::Float] {
        let number = || ColumnName::try_new("v").unwrap().into();
        let values_of_ty = FlussoType::Map {
            values: Box::new(ty.clone()),
        };
        for field in [
            column_field("raw", ty.clone()),
            column_field("raw", values_of_ty),
            array_field("raw", ty.clone(), None),
            aggregate_field("raw", AggregateOp::Sum(number()), Some(ty.clone())),
            aggregate_field("raw", AggregateOp::Min(number()), Some(ty.clone())),
            aggregate_field("raw", AggregateOp::Max(number()), Some(ty.clone())),
            aggregate_field(
                "raw",
                AggregateOp::Ids {
                    element_type: ty.clone(),
                },
                None,
            ),
        ] {
            for doc in [&single, &list] {
                assert_read_as_an_ordinary_key(doc, std::slice::from_ref(&field));
            }
        }
    }
}

/// Asserts that `doc` reads as it does with an ordinary key in place of
/// `serde_json`'s private one, whether it is indexed or fails.
fn assert_read_as_an_ordinary_key(doc: &str, fields: &[Field]) {
    let ordinary_key = RAW_VALUE_KEY.replace('_', "X");
    let ordinary = outcome(&doc.replace(RAW_VALUE_KEY, &ordinary_key), fields);

    assert_eq!(
        outcome(doc, fields),
        ordinary.replace(&ordinary_key, RAW_VALUE_KEY),
        "{doc} as {fields:?}"
    );
}

/// What the sink is written for `doc`, or why it isn't.
fn outcome(doc: &str, fields: &[Field]) -> String {
    match coerce_document(doc.as_bytes(), fields, &DocumentPlan::new(fields)) {
        Ok(body) => serde_json::to_string(&sink::Json(&body)).unwrap(),
        Err(DocumentError::Failed(failure)) => format!("{failure:?}"),
        Err(DocumentError::Malformed(_)) => "malformed".to_owned(),
    }
}

// Regression: #594.
#[test]
fn a_decimal_beside_serde_jsons_private_key_keeps_every_digit() {
    let digits = "12345678901234567890123456789012345678901234567890.10";
    let doc = format!(r#"{{"raw":{{"a":{{"{RAW_VALUE_KEY}":1}},"b":{digits}}},"n":{digits}}}"#);
    let map = FlussoType::Map {
        values: Box::new(FlussoType::Decimal),
    };

    let written = outcome(
        &doc,
        &[
            column_field("raw", map),
            column_field("n", FlussoType::Decimal),
        ],
    );

    assert_eq!(
        written,
        format!(r#"{{"n":{digits},"raw":{{"a":{{"{RAW_VALUE_KEY}":1}},"b":{digits}}}}}"#)
    );
}

// Regression: #594.
#[test]
fn json_holding_serde_jsons_private_key_is_indexed_as_written() {
    for value in [r#"" 1""#, r#""[1,2]""#, r#""x""#, "1", "null", r#"{"a":1}"#] {
        assert_indexed_as_written(&format!(r#"{{"{RAW_VALUE_KEY}":{value}}}"#));
        assert_indexed_as_written(&format!(r#"{{"{RAW_VALUE_KEY}":{value},"a":2}}"#));
        assert_indexed_as_written(&format!(r#"{{"a":{{"{RAW_VALUE_KEY}":{value}}}}}"#));
    }
}

/// JSON that nests `layers` × 120 arrays while its text stays 120 deep: each
/// layer holds the next as a string under `serde_json`'s private `RawValue`
/// key. A `json` column keeps it as written.
fn raw_value_bomb(layers: usize) -> String {
    (0..layers).fold("1".to_owned(), |nested, _| {
        let text = format!("{}{nested}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        format!(r#"{{"{RAW_VALUE_KEY}":"{text}"}}"#)
    })
}

// Regression: #594 (RUSTSEC-2026-0650).
#[test]
fn json_nested_in_text_under_serde_jsons_private_key_is_read_once() {
    let doc = format!(r#"{{"raw":{}}}"#, raw_value_bomb(400));
    let outermost: BTreeMap<String, BTreeMap<String, String>> = serde_json::from_str(&doc).unwrap();

    for ty in [FlussoType::Json, FlussoType::Keyword] {
        let built = body_text(&doc, &[column_field("raw", ty)]);

        let GenericValue::Map(raw) = &built["raw"] else {
            panic!("expected an object");
        };
        assert_eq!(
            raw[RAW_VALUE_KEY],
            GenericValue::String(outermost["raw"][RAW_VALUE_KEY].clone())
        );
    }
}

#[test]
fn a_document_column_reads_as_json_text_whichever_json_type_it_is() {
    let text = br#"{"a":1}"#;
    let mut jsonb = vec![1];
    jsonb.extend_from_slice(text);

    assert_eq!(document_text(Some(text), &Type::JSON), Some(&text[..]));
    assert_eq!(document_text(Some(&jsonb), &Type::JSONB), Some(&text[..]));
    assert_eq!(document_text(None, &Type::JSONB), None);
}

#[test]
fn a_key_is_read_by_the_type_its_row_description_names() {
    let citext = Type::new("citext".into(), 91_234, Kind::Simple, "ext".into());
    let id = Type::new("id".into(), 91_235, Kind::Domain(Type::INT8), "app".into());

    let read = |text: Option<&str>, ty: &Type| key_from(text.map(str::to_owned), ty, "key");

    assert_eq!(read(Some("42"), &Type::INT4), GenericValue::Int(42));
    assert_eq!(
        read(Some("2024-01-02"), &Type::DATE),
        GenericValue::Date(NaiveDate::from_ymd_opt(2024, 1, 2).unwrap())
    );
    assert_eq!(
        read(Some("Ada"), &citext),
        GenericValue::String("Ada".to_owned())
    );
    assert_eq!(read(Some("7"), &id), GenericValue::BigInt(7));
    assert_eq!(read(Some("{}"), &Type::JSONB), GenericValue::Null);
    assert_eq!(read(None, &Type::INT4), GenericValue::Null);
}
