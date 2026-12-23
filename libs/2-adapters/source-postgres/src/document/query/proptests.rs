//! Property tests over the query builder. The join/aggregate/filter/geo
//! generation is intricate and the example tests cover only fixed shapes;
//! these feed it randomly-generated schemas — arbitrary nestings of joins,
//! aggregates, groups, geo points, and filters — and assert structural
//! invariants that must hold for *any* well-formed schema:
//!
//! - the builder never panics (a panic fails the test);
//! - parentheses balance (the nested subqueries open and close cleanly);
//! - the `$n` placeholders are exactly `1..=params.len()`, contiguous and in
//!   range — so every bound parameter is referenced and none dangles;
//! - double-quotes balance (every quoted identifier is closed).
//!
//! The identifier universe and the `pks`/`col_types` maps are fixed and
//! complete, so the builder's lookups always resolve — failures come from the
//! SQL it assembles, not from missing metadata. Generated string values are
//! restricted to a quote/paren-free alphabet so they can't forge the structural
//! markers the invariants check.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use kernel::{
    Aggregate, AggregateKey, AggregateOp, Column, Direction, Field, FieldName, FieldSource, Filter,
    FilterOp, FilterValue, FlussoType, Geo, Join, JoinKind, NullCheckFilter, NullOp, OrderBy,
    Relation, SoftDelete, SoftDeleteColumn, Through, Transform, ValueOpFilter, ViaHop,
};
use proptest::prelude::*;

use super::*;

// A small, fixed identifier universe so every generated name is valid and
// reused across tables, and the metadata maps below can cover all of it.
const TABLES: &[&str] = &["users", "orders", "orgs", "items"];
const COLUMNS: &[&str] = &[
    "id",
    "name",
    "email",
    "total",
    "status",
    "user_id",
    "org_id",
    "created_at",
];
const FIELDS: &[&str] = &["a", "b", "c", "d", "e", "f", "g"];

fn pk_map() -> HashMap<String, ColumnName> {
    TABLES
        .iter()
        .map(|t| ((*t).to_owned(), ColumnName::try_new("id").unwrap()))
        .collect()
}

fn col_type_map() -> HashMap<(String, String), String> {
    let mut m = HashMap::new();
    for table in TABLES {
        for column in COLUMNS {
            m.insert(
                ((*table).to_owned(), (*column).to_owned()),
                "text".to_owned(),
            );
        }
    }
    m
}

fn db_schema() -> DatabaseSchema {
    DatabaseSchema::try_new("public").unwrap()
}

fn table() -> impl Strategy<Value = TableName> {
    prop::sample::select(TABLES.to_vec()).prop_map(|s| TableName::try_new(s).unwrap())
}
fn column() -> impl Strategy<Value = ColumnName> {
    prop::sample::select(COLUMNS.to_vec()).prop_map(|s| ColumnName::try_new(s).unwrap())
}
fn field_name() -> impl Strategy<Value = FieldName> {
    prop::sample::select(FIELDS.to_vec()).prop_map(|s| FieldName::try_new(s).unwrap())
}

/// Scalar string values restricted to a quote/paren/`$`-free alphabet, so a
/// generated literal can't forge the structural markers the invariants check.
fn safe_string() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            prop::char::range('a', 'z'),
            prop::char::range('0', '9'),
            Just(' '),
        ],
        0..6,
    )
    .prop_map(|cs| cs.into_iter().collect())
}

fn scalar_value() -> impl Strategy<Value = GenericValue> {
    prop_oneof![
        any::<i64>().prop_map(GenericValue::BigInt),
        any::<bool>().prop_map(GenericValue::Bool),
        safe_string().prop_map(GenericValue::String),
        Just(GenericValue::Null),
    ]
}

fn value_op_filter() -> impl Strategy<Value = ValueOpFilter> {
    let single = (
        column(),
        prop_oneof![
            Just(FilterOp::Eq),
            Just(FilterOp::Neq),
            Just(FilterOp::Lt),
            Just(FilterOp::Lte),
            Just(FilterOp::Gt),
            Just(FilterOp::Gte),
            Just(FilterOp::Like),
            Just(FilterOp::Ilike),
        ],
        safe_string(),
    )
        .prop_map(|(column, op, v)| ValueOpFilter {
            column,
            op,
            value: FilterValue::Single(v),
        });
    let list = (
        column(),
        prop_oneof![Just(FilterOp::In), Just(FilterOp::NotIn)],
        prop::collection::vec(safe_string(), 1..4),
    )
        .prop_map(|(column, op, vs)| ValueOpFilter {
            column,
            op,
            value: FilterValue::List(vs),
        });
    let between =
        (column(), safe_string(), safe_string()).prop_map(|(column, lo, hi)| ValueOpFilter {
            column,
            op: FilterOp::Between,
            value: FilterValue::Range(lo, hi),
        });
    // No `Filter::Raw` — its SQL is passed through verbatim and would
    // legitimately defeat the paren/quote invariants; the builder doesn't
    // shape it, so it isn't what these tests are checking.
    prop_oneof![single, list, between]
}

fn filter() -> impl Strategy<Value = Filter> {
    prop_oneof![
        (
            column(),
            prop_oneof![Just(NullOp::IsNull), Just(NullOp::IsNotNull)]
        )
            .prop_map(|(column, op)| Filter::NullCheck(NullCheckFilter { column, op })),
        value_op_filter().prop_map(Filter::ValueOp),
    ]
}

fn filters_opt() -> impl Strategy<Value = Option<Vec<Filter>>> {
    prop::option::of(prop::collection::vec(filter(), 0..3))
}

fn order_by_opt() -> impl Strategy<Value = Option<Vec<OrderBy>>> {
    prop::option::of(prop::collection::vec(
        (
            column(),
            prop::option::of(prop_oneof![Just(Direction::Asc), Just(Direction::Desc)]),
        )
            .prop_map(|(column, direction)| OrderBy { column, direction }),
        0..3,
    ))
}

fn through() -> impl Strategy<Value = Through> {
    (table(), column(), column(), filters_opt()).prop_map(
        |(table, left_key, right_key, filters)| Through {
            table,
            left_key,
            right_key,
            filters,
        },
    )
}

fn join_kind() -> impl Strategy<Value = JoinKind> {
    prop_oneof![
        column().prop_map(|column| JoinKind::BelongsTo { column }),
        column().prop_map(|foreign_key| JoinKind::HasOne { foreign_key }),
        column().prop_map(|foreign_key| JoinKind::HasMany { foreign_key }),
        through().prop_map(|through| JoinKind::ManyToMany { through }),
    ]
}

fn via_hop() -> impl Strategy<Value = ViaHop> {
    (table(), column(), filters_opt()).prop_map(|(table, foreign_key, filters)| ViaHop {
        table,
        foreign_key,
        filters,
        on: vec![],
    })
}

/// A plain column, or arithmetic over two columns and a literal.
fn input() -> impl Strategy<Value = kernel::Expression> {
    prop_oneof![
        column().prop_map(kernel::Expression::from),
        (column(), column(), "[-+*/]", "[0-9]{1,3}(\\.[0-9]{1,2})?").prop_map(
            |(left, right, op, number)| format!("-({left} {op} {right}) * {number}")
                .parse()
                .unwrap()
        ),
    ]
}

fn aggregate() -> impl Strategy<Value = Aggregate> {
    (
        table(),
        prop_oneof![
            Just(AggregateOp::Count),
            input().prop_map(AggregateOp::Sum),
            input().prop_map(AggregateOp::Avg),
            input().prop_map(AggregateOp::Min),
            input().prop_map(AggregateOp::Max),
            Just(AggregateOp::Ids {
                element_type: FlussoType::Long
            }),
            Just(AggregateOp::Exists),
        ],
        prop_oneof![
            column().prop_map(AggregateKey::Direct),
            through().prop_map(AggregateKey::Through),
        ],
        filters_opt(),
        any::<bool>(),
        prop::collection::vec(via_hop(), 0..=2),
    )
        .prop_map(|(table, op, key, filters, distinct, via)| Aggregate {
            distinct: distinct && matches!(key, AggregateKey::Through(_)),
            via,
            table,
            op,
            key,
            value_type: None,
            filters,
            on: vec![],
        })
}

/// A recursive `FieldSource`: leaves (column, geo, constant, aggregate) plus
/// nesting via `Group` and `Join`, both of which carry child fields.
fn field_source() -> impl Strategy<Value = FieldSource> {
    let leaf = prop_oneof![
        (
            column(),
            prop::collection::vec(
                prop_oneof![Just(Transform::Lowercase), Just(Transform::Trim)],
                0..3
            ),
            prop::option::of(scalar_value()),
        )
            .prop_map(|(column, transforms, default)| FieldSource::Column(Column {
                column,
                ty: FlussoType::Keyword,
                nullable: true,
                transforms,
                default,
                enum_order: Vec::new(),
                subfields: true,
                indexed: true,
                array: false,
            })),
        (column(), column()).prop_map(|(lat, lon)| FieldSource::Geo(Geo {
            lat,
            lon,
            nullable: true
        })),
        scalar_value().prop_map(FieldSource::Constant),
        aggregate().prop_map(|a| FieldSource::Relation(Relation::Aggregate(a))),
    ];
    leaf.prop_recursive(3, 32, 4, |inner| {
        // `inner` (a BoxedStrategy) is Clone, so build the child-fields
        // strategy on demand for each arm rather than cloning the VecStrategy.
        let children = || {
            let child = (field_name(), inner.clone()).prop_map(|(field, source)| Field {
                field,
                options: Default::default(),
                emit: true,
                source,
            });
            prop::collection::vec(child, 1..4)
        };
        prop_oneof![
            children().prop_map(FieldSource::Group),
            (
                join_kind(),
                table(),
                column(),
                filters_opt(),
                order_by_opt(),
                prop::option::of(any::<u64>()),
                children(),
            )
                .prop_map(
                    |(kind, table, primary_key, filters, order_by, limit, fields)| {
                        FieldSource::Relation(Relation::Join(Join {
                            table,
                            kind,
                            primary_key,
                            nullable: false,
                            filters,
                            order_by,
                            limit,
                            fields,
                            indexed: true,
                            on: vec![],
                        }))
                    }
                ),
        ]
    })
}

fn field() -> impl Strategy<Value = Field> {
    (field_name(), field_source()).prop_map(|(field, source)| Field {
        field,
        options: Default::default(),
        emit: true,
        source,
    })
}

fn index_schema() -> impl Strategy<Value = IndexSchema> {
    (
        table(),
        prop::collection::vec(field(), 1..5),
        filters_opt(),
        prop::option::of(
            (column(), filters_opt())
                .prop_map(|(column, when)| SoftDelete::Column(SoftDeleteColumn { column, when })),
        ),
    )
        .prop_map(|(table, fields, filters, soft_delete)| IndexSchema {
            version: 1,
            table,
            db_schema: db_schema(),
            primary_key: Some(ColumnName::try_new("id").unwrap()),
            doc_id: None,
            soft_delete,
            filters,
            fields,
        })
}

/// Parentheses balance, scanning left to right, never dipping below zero.
fn parens_balanced(sql: &str) -> bool {
    let mut depth: i64 = 0;
    for ch in sql.chars() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth < 0 {
                    return false;
                }
            }
            _ => {}
        }
    }
    depth == 0
}

/// The set of `$n` placeholders in `sql` is exactly `{1..=params_len}` —
/// contiguous, none missing, none out of range.
fn placeholders_match(sql: &str, params_len: usize) -> bool {
    let mut found = std::collections::BTreeSet::new();
    let bytes = sql.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' {
            let start = i + 1;
            let mut j = start;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > start {
                if let Ok(n) = sql[start..j].parse::<usize>() {
                    found.insert(n);
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    let expected: std::collections::BTreeSet<usize> = (1..=params_len).collect();
    found == expected
}

fn assert_valid(sql: &str, params_len: usize) -> std::result::Result<(), TestCaseError> {
    prop_assert!(parens_balanced(sql), "unbalanced parens: {sql}");
    prop_assert!(
        placeholders_match(sql, params_len),
        "placeholders not 1..={params_len}: {sql}"
    );
    prop_assert!(
        sql.matches('"').count().is_multiple_of(2),
        "unbalanced double-quotes: {sql}"
    );
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn document_query_is_structurally_valid(schema in index_schema()) {
        let key = [(ColumnName::try_new("id").unwrap(), GenericValue::Int(1))];
        let result = document_query(&schema, &key, &pk_map(), &col_type_map(), &ValueColumns::default());
        prop_assert!(result.is_ok(), "builder errored: {:?}", result.err());
        let (sql, params) = result.unwrap();
        assert_valid(sql.as_str(), params.len())?;
    }

    #[test]
    fn documents_query_is_structurally_valid(
        schema in index_schema(),
        form in prop_oneof![Just(KeyForm::Constructor), Just(KeyForm::Parameters)],
        keys in prop::collection::vec(
            prop_oneof![
                any::<i32>().prop_map(GenericValue::Int),
                any::<i64>().prop_map(GenericValue::BigInt),
            ],
            1..20,
        ),
    ) {
        let pk = ColumnName::try_new("id").unwrap();
        let shape = Shape { root_key: &RootKey::Unique, form, pairing: Pairing::Join };
        let result = documents_query(&schema, std::slice::from_ref(&pk), &keys, &pk_map(), &col_type_map(), &ValueColumns::default(), shape);
        prop_assert!(result.is_ok(), "builder errored: {:?}", result.err());
        let (sql, params) = result.unwrap();
        assert_valid(sql.as_str(), params.len())?;
        prop_assert_eq!(
            sql.as_str().contains("= ANY(ARRAY["),
            form == KeyForm::Constructor,
            "{:?} keys written in another form: {}", form, sql.as_str()
        );
    }

    #[test]
    fn a_batch_looked_up_per_key_is_structurally_valid(
        schema in index_schema(),
        form in prop_oneof![Just(KeyForm::Constructor), Just(KeyForm::Parameters)],
        root_key in prop_oneof![
            Just(RootKey::Unique),
            Just(RootKey::Shared(TieBreak::whole_row())),
            Just(RootKey::Shared(TieBreak::read_columns(std::iter::empty::<&ColumnName>()))),
        ],
        ids in prop::collection::vec(
            (
                prop_oneof![
                    any::<i32>().prop_map(GenericValue::Int),
                    any::<i64>().prop_map(GenericValue::BigInt),
                ],
                any::<i32>().prop_map(GenericValue::Int),
            ),
            2..20,
        ),
    ) {
        let columns = [ColumnName::try_new("id").unwrap(), ColumnName::try_new("user_id").unwrap()];
        let keys: Vec<GenericValue> = ids.into_iter().flat_map(|(a, b)| [a, b]).collect();
        let shape = Shape { root_key: &root_key, form, pairing: Pairing::PerKey };
        let result = documents_query(&schema, &columns, &keys, &pk_map(), &col_type_map(), &ValueColumns::default(), shape);
        prop_assert!(result.is_ok(), "builder errored: {:?}", result.err());
        let (sql, params) = result.unwrap();
        assert_valid(sql.as_str(), params.len())?;
        let sql = sql.as_str();
        prop_assert!(sql.contains("CROSS JOIN LATERAL ("), "not looked up per key: {}", sql);
        prop_assert!(!sql.contains("FULL JOIN") && !sql.contains(" IN (SELECT * FROM unnest"), "joined: {}", sql);
        let fenced = sql.ends_with(" OFFSET 0) AS \"flusso_built\"") || sql.ends_with(" LIMIT 1) AS \"flusso_built\"");
        prop_assert!(fenced, "no fence: {}", sql);
    }

    #[test]
    fn a_batch_of_one_column_looked_up_per_key_is_structurally_valid(
        schema in index_schema(),
        ids in prop::collection::vec(
            prop_oneof![
                any::<i32>().prop_map(GenericValue::Int),
                any::<i64>().prop_map(GenericValue::BigInt),
            ],
            8..40,
        ),
    ) {
        let root = RootLayout { partitions: Some(Leaves { count: 4, pages: 400 }), unique_key: true, pages: 0, server_version: 160_000 };
        let (form, pairing) = KeyForm::for_batch(root, ids.len(), 1).unwrap();
        prop_assert_eq!(pairing, Pairing::PerKey);
        let columns = [ColumnName::try_new("id").unwrap()];
        let shape = Shape { root_key: &RootKey::Unique, form, pairing };
        let result = documents_query(&schema, &columns, &ids, &pk_map(), &col_type_map(), &ValueColumns::default(), shape);
        prop_assert!(result.is_ok(), "builder errored: {:?}", result.err());
        let (sql, params) = result.unwrap();
        assert_valid(sql.as_str(), params.len())?;
        let sql = sql.as_str();
        prop_assert!(sql.contains("CROSS JOIN LATERAL ("), "not looked up per key: {}", sql);
        prop_assert!(!sql.contains("FULL JOIN") && !sql.contains("= ANY("), "joined: {}", sql);
        prop_assert!(sql.ends_with(" OFFSET 0) AS \"flusso_built\""), "no fence: {}", sql);
    }

    #[test]
    fn only_a_root_partitioned_by_its_one_key_column_looks_a_batch_up_per_key(
        partitions in prop::option::of((0usize..3_000, 0u64..40)),
        unique_key in any::<bool>(),
        keys in 1usize..800,
        pages in 0u64..40,
    ) {
        // Leaves of `per_leaf` pages each.
        let partitions = partitions.map(|(count, per_leaf)| Leaves { count, pages: per_leaf * count as u64 });
        let found = KeyForm::for_batch(RootLayout { partitions, unique_key, pages, server_version: 160_000 }, keys, 1);
        let per_key = matches!(found, Some((_, Pairing::PerKey)));
        let expected = unique_key
            && partitions.is_some_and(|leaves| {
                keys >= 8 && keys * 4 >= leaves.count && leaves.pages > 8 * leaves.count as u64
            });
        prop_assert_eq!(per_key, expected, "{:?}", found);
    }

    #[test]
    fn only_an_unpartitioned_root_of_a_few_pages_semi_joins_a_batch_of_its_one_key_column(
        partitions in prop::option::of((0usize..3_000, 0u64..40)),
        unique_key in any::<bool>(),
        keys in 1usize..800,
        pages in 0u64..40,
        columns in 1usize..3,
        server_version in prop_oneof![Just(140_000u32), Just(160_004), Just(169_999), Just(170_000), Just(180_001)],
    ) {
        let partitions = partitions.map(|(count, per_leaf)| Leaves { count, pages: per_leaf * count as u64 });
        let root = RootLayout { partitions, unique_key, pages, server_version };
        let found = KeyForm::for_batch(root, keys, columns);
        let semi_joined = matches!(found, Some((_, Pairing::Hashed)));
        let expected = columns == 1
            && keys >= 16
            && server_version < 170_000
            && unique_key
            && partitions.is_none()
            && (1..=16).contains(&pages);
        prop_assert_eq!(semi_joined, expected, "{:?}", found);
        // The pages on record and the server choose that and nothing else.
        let unsized_root = RootLayout { pages: 0, server_version: 170_000, ..root };
        let form = |found: Option<(KeyForm, Pairing)>| found.map(|(form, pairing)| {
            (form, if pairing == Pairing::Hashed { Pairing::Join } else { pairing })
        });
        prop_assert_eq!(form(found), form(KeyForm::for_batch(unsized_root, keys, columns)));
    }

    #[test]
    fn reverse_query_is_structurally_valid(
        table in table(),
        select_column in column(),
        key_column in column(),
    ) {
        let key = [(key_column, GenericValue::Int(5))];
        let (sql, params) =
            reverse_query(
                &db_schema(),
                &table,
                (&select_column, "bigint", "int8"),
                &key,
                &col_type_map(),
            ).unwrap();
        assert_valid(sql.as_str(), params.len())?;
    }
}
