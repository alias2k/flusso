//! Example-based tests over the entry queries: fixed schema shapes asserted
//! against their exact generated SQL.
#![allow(clippy::unwrap_used)]

use kernel::{
    Aggregate, AggregateKey, AggregateOp, Direction, Field, FieldSource, Filter, FilterOp,
    FilterValue, IndexSchema, Join, JoinKind, OrderBy, Relation, SoftDelete, SoftDeleteColumn,
    ValueOpFilter,
};

use super::*;

/// A batch written as an array constructor, as one under sixteen keys is.
fn constructor(root_key: &RootKey) -> Shape<'_> {
    Shape {
        root_key,
        form: KeyForm::Constructor,
        pairing: Pairing::Join,
    }
}

/// A batch on a partitioned root keyed by several columns: each key looked
/// up on its own.
fn per_key(root_key: &RootKey, form: KeyForm) -> Shape<'_> {
    Shape {
        root_key,
        form,
        pairing: Pairing::PerKey,
    }
}

/// `count` leaf partitions of 64 pages each, large enough for a lookup per
/// key.
fn leaves(count: usize) -> Leaves {
    Leaves {
        count,
        pages: 64 * count as u64,
    }
}

/// A root whose batch key is its whole primary key: unpartitioned with no
/// pages on record, or of four partitions.
fn keyed(partitioned: bool) -> RootLayout {
    RootLayout {
        partitions: partitioned.then_some(leaves(4)),
        unique_key: true,
        pages: 0,
        server_version: PG16,
    }
}

/// `server_version_num` of a Postgres 16 and of a Postgres 17.
const PG16: u32 = 160_004;
const PG17: u32 = 170_000;

/// An unpartitioned root of `pages` pages on Postgres 16 whose batch key is
/// its whole primary key.
fn of_pages(pages: u64) -> RootLayout {
    RootLayout {
        partitions: None,
        unique_key: true,
        pages,
        server_version: PG16,
    }
}

/// A root of `partitions` partitions whose batch key is its whole primary
/// key.
fn partitioned_by_key(partitions: usize) -> RootLayout {
    RootLayout {
        partitions: Some(leaves(partitions)),
        unique_key: true,
        pages: 0,
        server_version: PG16,
    }
}

/// A partitioned root whose batch key several rows may share: it is
/// partitioned by another column.
fn shared_partitioned() -> RootLayout {
    RootLayout {
        partitions: Some(leaves(4)),
        unique_key: false,
        pages: 0,
        server_version: PG16,
    }
}

fn db() -> DatabaseSchema {
    DatabaseSchema::try_new("public").unwrap()
}
fn t(n: &str) -> TableName {
    TableName::try_new(n).unwrap()
}
fn c(n: &str) -> ColumnName {
    ColumnName::try_new(n).unwrap()
}
fn f(n: &str) -> kernel::FieldName {
    kernel::FieldName::try_new(n).unwrap()
}
fn col_field(name: &str, column: &str) -> Field {
    Field {
        field: f(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Column(kernel::Column {
            column: c(column),
            ty: kernel::FlussoType::Keyword,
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
/// A `(table, column) -> sql_type` map from triples, for the keyed-predicate
/// casts. The keyed lookup casts each `$n` to its column's catalog type, so
/// every test that keys a query must declare the key column's type here.
fn types(triples: &[(&str, &str, &str)]) -> HashMap<(String, String), String> {
    triples
        .iter()
        .map(|(table, column, ty)| {
            (
                ((*table).to_owned(), (*column).to_owned()),
                (*ty).to_owned(),
            )
        })
        .collect()
}

/// The common case: the root `users.id` key is a `bigint`.
fn id_types() -> HashMap<(String, String), String> {
    types(&[("users", "id", "bigint")])
}

fn index(
    primary_key: Option<&str>,
    soft_delete: Option<SoftDelete>,
    fields: Vec<Field>,
) -> IndexSchema {
    IndexSchema {
        version: 1,
        table: t("users"),
        db_schema: db(),
        primary_key: primary_key.map(c),
        doc_id: None,
        soft_delete,
        filters: None,
        fields,
    }
}

#[test]
fn columns_only() {
    let schema = index(
        Some("id"),
        None,
        vec![col_field("id", "id"), col_field("email", "email")],
    );
    let (sql, params) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('id', "root"."id", 'email', "root"."email") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    );
    assert_eq!(params, vec![GenericValue::Int(7)]);
}

#[test]
fn keyed_predicate_casts_a_uuid_primary_key() {
    // Both the single-key and batched (`= ANY`) forms cast to the column's type.
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let col_types = types(&[("users", "id", "uuid")]);
    let key = GenericValue::Uuid("3f2a1b9c-0000-0000-0000-000000000000".parse().unwrap());

    let (single, _) = document_query(
        &schema,
        &[(c("id"), key.clone())],
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
    )
    .unwrap();
    assert!(
        single
            .as_str()
            .ends_with(r#"WHERE "root"."id" = $1::uuid::uuid"#),
        "{}",
        single.as_str()
    );

    let (batched, _) = documents_query(
        &schema,
        &[c("id")],
        &[key],
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    assert!(
        batched
            .as_str()
            .contains(r#"WHERE "root"."id" = ANY(ARRAY[$1::uuid::uuid]) OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest(ARRAY[$1::uuid::uuid]"#),
        "{}",
        batched.as_str()
    );
}

#[test]
fn root_filters_fold_into_both_query_forms() {
    let mut schema = index(Some("id"), None, vec![col_field("id", "id")]);
    schema.filters = Some(vec![Filter::ValueOp(ValueOpFilter {
        column: c("status"),
        op: FilterOp::Eq,
        value: FilterValue::Single("active".to_owned()),
    })]);
    let col_types = types(&[("users", "id", "bigint"), ("users", "status", "text")]);

    let (sql, params) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint AND ("root"."status" = $2::text)"#
    );
    assert_eq!(
        params,
        vec![
            GenericValue::Int(7),
            GenericValue::String("active".to_owned())
        ]
    );

    let (sql, _) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7)],
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"WHERE "root"."id" = ANY(ARRAY[$1::int4::bigint]) AND ("root"."status" = $3::text) OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest(ARRAY[$1::int4::bigint], $2::int8[]) AS "flusso_numbered"("flusso_key", "flusso_position") WHERE "flusso_numbered"."flusso_position" > 0) AS "flusso_requested"("flusso_key", "flusso_position") ON "flusso_built"."flusso_key" = "flusso_requested"."flusso_key" OFFSET 0"#
        ),
        "{}",
        sql.as_str()
    );
}

#[test]
fn has_many_with_order_and_limit() {
    let orders = Field {
        field: f("orders"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(Join {
            table: t("orders"),
            kind: JoinKind::HasMany {
                foreign_key: c("user_id"),
            },
            primary_key: c("primary_key"),
            nullable: false,
            filters: None,
            order_by: Some(vec![OrderBy {
                column: c("created_at"),
                direction: Some(Direction::Desc),
            }]),
            limit: Some(5),
            fields: vec![col_field("id", "id"), col_field("total", "total")],
            indexed: true,
            on: vec![],
        })),
    };
    let schema = index(Some("id"), None, vec![orders]);
    let mut pks = HashMap::new();
    pks.insert("orders".to_owned(), c("id"));
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &pks,
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('orders', (SELECT coalesce(json_agg(json_build_object('id', "rel1"."id", 'total', "rel1"."total") ORDER BY "rel1"."created_at" DESC), '[]'::json) FROM (SELECT "rel2".* FROM "public"."orders" AS "rel2" WHERE "rel2"."user_id" = "root"."id" ORDER BY "rel2"."created_at" DESC LIMIT 5) AS "rel1")) AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    );
}

#[test]
fn belongs_to_correlates_on_the_parent_column() {
    let org = Field {
        field: f("org"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(Join {
            table: t("orgs"),
            kind: JoinKind::BelongsTo {
                column: c("org_id"),
            },
            primary_key: c("id"),
            nullable: false,
            filters: None,
            order_by: None,
            limit: None,
            fields: vec![col_field("name", "name")],
            indexed: true,
            on: vec![],
        })),
    };
    let schema = index(Some("id"), None, vec![org]);
    let mut pks = HashMap::new();
    pks.insert("orgs".to_owned(), c("id"));
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &pks,
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    // The target is matched by ITS primary key against the parent's own
    // column — the reverse of a has_one — and needs no parent primary key.
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('org', (SELECT json_build_object('name', "rel1"."name") FROM "public"."orgs" AS "rel1" WHERE "rel1"."id" = "root"."org_id" LIMIT 1)) AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    );
}

#[test]
fn aggregate_count() {
    let count = Field {
        field: f("order_count"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(Aggregate {
            table: t("orders"),
            op: AggregateOp::Count,
            key: AggregateKey::Direct(c("user_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: vec![],
        })),
    };
    let schema = index(Some("id"), None, vec![count]);
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('order_count', (SELECT count(*) FROM "public"."orders" AS "rel1" WHERE "rel1"."user_id" = "root"."id")) AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    );
}

#[test]
fn aggregate_ids_direct_collects_the_related_pk() {
    let ids = Field {
        field: f("order_ids"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(Aggregate {
            table: t("orders"),
            op: AggregateOp::Ids {
                element_type: kernel::FlussoType::Long,
            },
            key: AggregateKey::Direct(c("user_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: vec![],
        })),
    };
    let schema = index(Some("id"), None, vec![ids]);
    let mut pks = HashMap::new();
    pks.insert("orders".to_owned(), c("id"));
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &pks,
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('order_ids', (SELECT coalesce(json_agg("rel1"."id"), '[]'::json) FROM "public"."orders" AS "rel1" WHERE "rel1"."user_id" = "root"."id")) AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    );
}

fn null_check(column: &str) -> Filter {
    Filter::NullCheck(kernel::NullCheckFilter {
        column: c(column),
        op: kernel::NullOp::IsNull,
    })
}

/// An `orders` document aggregating `products` through `order_items`.
fn through_aggregate_sql(
    op: AggregateOp,
    distinct: bool,
    junction_filters: Option<Vec<Filter>>,
    filters: Option<Vec<Filter>>,
) -> String {
    let aggregate = Field {
        field: f("agg"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(Aggregate {
            table: t("products"),
            op,
            key: AggregateKey::Through(kernel::Through {
                table: t("order_items"),
                left_key: c("order_id"),
                right_key: c("product_id"),
                filters: junction_filters,
            }),
            value_type: None,
            filters,
            distinct,
            via: Vec::new(),
            on: vec![],
        })),
    };
    let schema = index(Some("id"), None, vec![aggregate]);
    let mut pks = HashMap::new();
    pks.insert("products".to_owned(), c("id"));
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &pks,
        &types(&[("users", "id", "bigint"), ("order_items", "status", "text")]),
        &ValueColumns::default(),
    )
    .unwrap();
    sql.as_str().to_owned()
}

fn wrap(aggregate: &str) -> String {
    format!(
        r#"SELECT json_build_object('agg', {aggregate}) AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    )
}

#[test]
fn aggregate_through_counts_once_per_junction_row() {
    assert_eq!(
        through_aggregate_sql(
            AggregateOp::Sum(c("weight").into()),
            false,
            Some(vec![null_check("cancelled_at")]),
            Some(vec![null_check("archived_at")]),
        ),
        wrap(
            r#"(SELECT sum("rel1"."weight") FROM "public"."products" AS "rel1" JOIN "public"."order_items" AS "rel2" ON "rel2"."product_id" = "rel1"."id" WHERE "rel2"."order_id" = "root"."id" AND ("rel1"."archived_at" IS NULL) AND ("rel2"."cancelled_at" IS NULL))"#
        ),
    );
}

#[test]
fn distinct_aggregate_through_counts_each_target_row_once() {
    assert_eq!(
        through_aggregate_sql(
            AggregateOp::Sum(c("weight").into()),
            true,
            Some(vec![null_check("cancelled_at")]),
            Some(vec![null_check("archived_at")]),
        ),
        wrap(
            r#"(SELECT sum("rel1"."weight") FROM "public"."products" AS "rel1" WHERE "rel1"."id" IN (SELECT "rel2"."product_id" FROM "public"."order_items" AS "rel2" WHERE "rel2"."order_id" = "root"."id" AND ("rel2"."cancelled_at" IS NULL)) AND ("rel1"."archived_at" IS NULL))"#
        ),
    );
}

#[test]
fn aggregate_ids_through_joins_the_target_and_honours_filters() {
    assert_eq!(
        through_aggregate_sql(
            AggregateOp::Ids {
                element_type: kernel::FlussoType::Long,
            },
            false,
            None,
            Some(vec![null_check("archived_at")]),
        ),
        wrap(
            r#"(SELECT coalesce(json_agg("rel1"."id"), '[]'::json) FROM "public"."products" AS "rel1" JOIN "public"."order_items" AS "rel2" ON "rel2"."product_id" = "rel1"."id" WHERE "rel2"."order_id" = "root"."id" AND ("rel1"."archived_at" IS NULL))"#
        ),
    );
}

#[test]
fn junction_filter_value_casts_to_the_junction_column_type() {
    let sql = through_aggregate_sql(
        AggregateOp::Count,
        false,
        Some(vec![Filter::ValueOp(ValueOpFilter {
            column: c("status"),
            op: FilterOp::Neq,
            value: FilterValue::Single("cancelled".to_owned()),
        })]),
        None,
    );
    assert!(
        sql.contains(r#"AND ("rel2"."status" <> $1::text)"#),
        "{sql}"
    );
}

#[test]
fn many_to_many_join_applies_junction_filters() {
    let tags = Field {
        field: f("tags"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(Join {
            table: t("tags"),
            kind: JoinKind::ManyToMany {
                through: kernel::Through {
                    table: t("post_tags"),
                    left_key: c("post_id"),
                    right_key: c("tag_id"),
                    filters: Some(vec![null_check("removed_at")]),
                },
            },
            primary_key: c("id"),
            nullable: false,
            filters: None,
            order_by: None,
            limit: None,
            fields: vec![col_field("name", "name")],
            indexed: true,
            on: vec![],
        })),
    };
    let schema = index(Some("id"), None, vec![tags]);
    let mut pks = HashMap::new();
    pks.insert("tags".to_owned(), c("id"));
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &pks,
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert!(
        sql.as_str()
            .contains(r#"WHERE "rel3"."post_id" = "root"."id" AND ("rel3"."removed_at" IS NULL)"#),
        "{}",
        sql.as_str()
    );
}

#[test]
fn soft_delete_folds_into_where() {
    let schema = index(
        Some("id"),
        Some(SoftDelete::Column(SoftDeleteColumn {
            column: c("deleted_at"),
            when: None,
        })),
        vec![col_field("id", "id")],
    );
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert!(sql.as_str().contains(
        r#"WHERE "root"."id" = $1::int4::bigint AND NOT ((CASE WHEN "root"."deleted_at" IS NULL THEN false WHEN pg_typeof("root"."deleted_at") = 'boolean'::regtype THEN "root"."deleted_at"::text::boolean ELSE true END))"#
    ));
}

/// A key decoded before its column changed type (`int4`) and one decoded
/// after (`int8`) are two statement texts (issue #335): a pooler or
/// `pg_stat_statements` keying a statement by its text alone never mixes
/// the two.
#[test]
fn keys_bound_as_different_types_are_different_statements() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let text = |key: GenericValue| {
        let (single, _) = document_query(
            &schema,
            &[(c("id"), key.clone())],
            &HashMap::new(),
            &id_types(),
            &ValueColumns::default(),
        )
        .unwrap();
        let (batched, _) = documents_query(
            &schema,
            &[c("id")],
            &[key.clone()],
            &HashMap::new(),
            &id_types(),
            &ValueColumns::default(),
            constructor(&RootKey::Unique),
        )
        .unwrap();
        let (reverse, _) = reverse_query(
            &db(),
            &t("orders"),
            (&c("user_id"), "bigint", "int8"),
            &[(c("id"), key)],
            &types(&[("orders", "id", "bigint")]),
        )
        .unwrap();
        [single, batched, reverse].map(|sql| sql.as_str().to_owned())
    };
    let int = text(GenericValue::Int(7));
    let bigint = text(GenericValue::BigInt(7));
    for (int, bigint) in int.iter().zip(&bigint) {
        assert_ne!(int, bigint);
    }
}

#[test]
fn documents_query_pairs_each_key_with_its_position() {
    let schema = index(
        Some("id"),
        None,
        vec![col_field("id", "id"), col_field("email", "email")],
    );
    let (sql, params) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7), GenericValue::Int(9)],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT "doc_position", "document" FROM (SELECT "flusso_requested"."flusso_position" AS "doc_position", "flusso_built"."document" FROM (SELECT "root"."id" AS "flusso_key", json_build_object('id', "root"."id", 'email', "root"."email") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = ANY(ARRAY[$1::int4::bigint, $2::int4::bigint]) OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest(ARRAY[$1::int4::bigint, $2::int4::bigint], $3::int8[]) AS "flusso_numbered"("flusso_key", "flusso_position") WHERE "flusso_numbered"."flusso_position" > 0) AS "flusso_requested"("flusso_key", "flusso_position") ON "flusso_built"."flusso_key" = "flusso_requested"."flusso_key" OFFSET 0) AS "flusso_paired" WHERE "flusso_paired"."document" IS NOT NULL"#
    );
    assert_eq!(
        params,
        vec![
            GenericValue::Int(7),
            GenericValue::Int(9),
            GenericValue::Array(vec![GenericValue::BigInt(1), GenericValue::BigInt(2)]),
        ]
    );
}

#[test]
fn documents_query_folds_soft_delete_into_the_root_lookup() {
    let schema = index(
        Some("id"),
        Some(SoftDelete::Column(SoftDeleteColumn {
            column: c("deleted_at"),
            when: None,
        })),
        vec![col_field("id", "id")],
    );
    let (sql, _) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(1)],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    assert!(sql.as_str().contains(
        r#"WHERE "root"."id" = ANY(ARRAY[$1::int4::bigint]) AND NOT ((CASE WHEN "root"."deleted_at" IS NULL THEN false WHEN pg_typeof("root"."deleted_at") = 'boolean'::regtype THEN "root"."deleted_at"::text::boolean ELSE true END)) OFFSET 0) AS "flusso_built""#
    ));
}

/// A `soft_delete` `field` projected only inside a relation still reads that
/// column on the root row: the predicate names `root."deleted_at"`.
#[test]
fn soft_delete_field_inside_a_relation_reads_the_root_column() {
    let orders = Field {
        field: f("orders"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(Join {
            table: t("orders"),
            kind: JoinKind::HasMany {
                foreign_key: c("user_id"),
            },
            primary_key: c("id"),
            nullable: false,
            filters: None,
            order_by: None,
            limit: None,
            fields: vec![col_field("id", "id"), col_field("deleted_at", "deleted_at")],
            indexed: true,
            on: vec![],
        })),
    };
    let schema = index(
        Some("id"),
        Some(SoftDelete::Field(kernel::SoftDeleteField {
            field: f("deleted_at"),
            when: None,
        })),
        vec![col_field("id", "id"), orders],
    );
    let mut pks = HashMap::new();
    pks.insert("orders".to_owned(), c("id"));
    let (sql, _) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(1)],
        &pks,
        &id_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"WHERE "root"."id" = ANY(ARRAY[$1::int4::bigint]) AND NOT ((CASE WHEN "root"."deleted_at" IS NULL THEN false WHEN pg_typeof("root"."deleted_at") = 'boolean'::regtype THEN "root"."deleted_at"::text::boolean ELSE true END)) OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest(ARRAY[$1::int4::bigint], $2::int8[]) AS "flusso_numbered"("flusso_key", "flusso_position") WHERE "flusso_numbered"."flusso_position" > 0) AS "flusso_requested"("flusso_key", "flusso_position") ON "flusso_built"."flusso_key" = "flusso_requested"."flusso_key" OFFSET 0"#
        ),
        "{}",
        sql.as_str()
    );
}

#[test]
fn a_wide_document_is_a_rows_json() {
    // Postgres caps a function call at 100 arguments; `json_build_object` spends
    // two per field, so a document past 50 fields is written from a row instead.
    let fields: Vec<Field> = (0..120)
        .map(|i| col_field(&format!("f{i}"), &format!("c{i}")))
        .collect();
    let schema = index(Some("id"), None, fields);
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    let sql = sql.as_str();
    assert!(!sql.contains("jsonb"), "{sql}");
    assert!(sql.starts_with(
        r#"SELECT (SELECT row_to_json(flusso_row.*) FROM (SELECT "root"."c0" AS "f0", "#
    ));
    assert!(sql.contains(r#""root"."c119" AS "f119") AS flusso_row) AS "document""#));
}

#[test]
fn document_at_the_chunk_boundary_stays_a_single_call() {
    // Exactly 50 fields fits one `json_build_object` (100 args) — no chunking.
    let fields: Vec<Field> = (0..50)
        .map(|i| col_field(&format!("f{i}"), &format!("c{i}")))
        .collect();
    let schema = index(Some("id"), None, fields);
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    let sql = sql.as_str();
    assert_eq!(sql.matches("json_build_object(").count(), 1);
    assert!(!sql.contains("jsonb_build_object("));
    assert!(!sql.contains(" || "));
}

/// A key its type's parser can't represent stays text and is cast from text,
/// a statement text of its own (issue #295): a pooler keying a statement by
/// its text alone never runs a text-bound key through a typed key's
/// statement.
#[test]
fn a_key_carried_as_text_is_cast_from_text() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let col_types = types(&[("users", "id", "date")]);
    let key = GenericValue::String("infinity".to_owned());

    let (single, _) = document_query(
        &schema,
        &[(c("id"), key.clone())],
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
    )
    .unwrap();
    assert!(
        single
            .as_str()
            .ends_with(r#"WHERE "root"."id" = $1::text::date"#),
        "{}",
        single.as_str()
    );
    let (batched, _) = documents_query(
        &schema,
        &[c("id")],
        &[key.clone()],
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    assert!(
        batched.as_str().contains(
            r#"= ANY(ARRAY[$1::text::date]) OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest(ARRAY[$1::text::date]"#
        ),
        "{}",
        batched.as_str()
    );
    let (reverse, _) = reverse_query(
        &db(),
        &t("users"),
        (&c("id"), "date", "date"),
        &[(c("id"), key)],
        &col_types,
    )
    .unwrap();
    assert!(
        reverse.as_str().ends_with(r#"WHERE "id" = $1::text::date"#),
        "{}",
        reverse.as_str()
    );
}

#[test]
fn reverse_query_selects_foreign_key() {
    let (sql, params) = reverse_query(
        &db(),
        &t("orders"),
        (&c("user_id"), "bigint", "int8"),
        &[(c("id"), GenericValue::Int(9))],
        &types(&[("orders", "id", "bigint")]),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT format('%s', "user_id") AS "user_id", "user_id"::bigint AS "user_id:typed" FROM "public"."orders" WHERE "id" = $1::int4::bigint"#
    );
    assert_eq!(params, vec![GenericValue::Int(9)]);
}

/// Several keys of one column are one list (issue #623): an array
/// parameter per kind they are bound as, each cast element by element to
/// the key type a single lookup casts to, joined in the order of the kinds'
/// names, each kind's keys in the order given. A kind bound as another type
/// than the key type has the list read through a sub-select, so its cast
/// runs once per statement (issue #643).
#[test]
fn a_reverse_lookup_over_several_keys_sends_an_array_per_kind() {
    let keys = [
        GenericValue::Decimal("1.5".parse().unwrap()),
        GenericValue::String("NaN".into()),
        GenericValue::Decimal("2".parse().unwrap()),
    ];
    let (sql, params) = reverse_many_query(
        &db(),
        &t("orders"),
        (&c("user_id"), "pg_catalog.numeric", "numeric"),
        (&c("total"), "pg_catalog.numeric"),
        &keys,
        KeyForm::Parameters,
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT format('%s', "user_id") AS "user_id", "user_id"::pg_catalog.numeric AS "user_id:typed" FROM "public"."orders" WHERE "total" = ANY((SELECT ($1::numeric[]::pg_catalog.numeric[] || $2::text[]::pg_catalog.numeric[])::pg_catalog.numeric[])::pg_catalog.numeric[])"#
    );
    assert_eq!(
        params,
        vec![
            GenericValue::Array(vec![
                GenericValue::Decimal("1.5".parse().unwrap()),
                GenericValue::Decimal("2".parse().unwrap()),
            ]),
            GenericValue::Array(vec![GenericValue::String("NaN".into())]),
        ]
    );
    assert!(super::params(&params).is_ok());

    let (sql, _) = reverse_many_query(
        &db(),
        &t("orders"),
        (&c("user_id"), "pg_catalog.numeric", "numeric"),
        (&c("total"), r#"pg_catalog."numeric""#),
        &[keys[0].clone(), keys[2].clone()],
        KeyForm::Parameters,
    )
    .unwrap();
    assert!(
        sql.as_str()
            .ends_with(r#"WHERE "total" = ANY($1::numeric[]::pg_catalog."numeric"[])"#),
        "keys bound as the key type keep `= ANY`: {}",
        sql.as_str()
    );
}

/// The statement text of an array lookup depends on the kinds of its keys
/// alone, never on how many there are.
#[test]
fn a_reverse_lookup_over_more_keys_keeps_its_text() {
    let render = |count: i64| {
        let keys: Vec<GenericValue> = (0..count).map(GenericValue::BigInt).collect();
        reverse_many_query(
            &db(),
            &t("orders"),
            (&c("user_id"), "pg_catalog.int8", "int8"),
            (&c("id"), "pg_catalog.int8"),
            &keys,
            KeyForm::Parameters,
        )
        .unwrap()
        .0
    };
    assert_eq!(render(2).as_str(), render(1000).as_str());
}

/// On a partitioned table the keys are placeholders, each kind padded to a
/// power of two by repeating its last key, so Postgres prunes by them.
#[test]
fn a_reverse_lookup_on_a_partitioned_table_sends_placeholders_padded_per_kind() {
    let keys = [
        GenericValue::Int(1),
        GenericValue::Int(2),
        GenericValue::Int(3),
        GenericValue::String("x".into()),
    ];
    let (sql, params) = reverse_many_query(
        &db(),
        &t("items"),
        (&c("order_id"), "pg_catalog.int4", "int4"),
        (&c("product_id"), "pg_catalog.int4"),
        &keys,
        KeyForm::Constructor,
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT format('%s', "order_id") AS "order_id", "order_id"::pg_catalog.int4 AS "order_id:typed" FROM "public"."items" WHERE "product_id" = ANY(ARRAY[$1::int4::pg_catalog.int4, $2::int4::pg_catalog.int4, $3::int4::pg_catalog.int4, $4::int4::pg_catalog.int4, $5::text::pg_catalog.int4])"#
    );
    assert_eq!(
        params,
        vec![
            GenericValue::Int(1),
            GenericValue::Int(2),
            GenericValue::Int(3),
            GenericValue::Int(3),
            GenericValue::String("x".into()),
        ]
    );
}

/// A null key is refused before anything is sent, as a single lookup
/// refuses it.
#[test]
fn a_reverse_lookup_refuses_a_null_key() {
    let result = reverse_many_query(
        &db(),
        &t("orders"),
        (&c("user_id"), "pg_catalog.int8", "int8"),
        (&c("id"), "pg_catalog.int8"),
        &[GenericValue::BigInt(1), GenericValue::Null],
        KeyForm::Parameters,
    );
    assert!(result.is_err());
}

fn eq(column: &str, value: &str) -> Filter {
    Filter::ValueOp(ValueOpFilter {
        column: c(column),
        op: FilterOp::Eq,
        value: FilterValue::Single(value.to_owned()),
    })
}

fn hop(table: &str, foreign_key: &str, filters: Option<Vec<Filter>>) -> kernel::ViaHop {
    kernel::ViaHop {
        table: t(table),
        foreign_key: c(foreign_key),
        filters,
        on: vec![],
    }
}

/// A `users` document with one aggregate field `agg`, rendered with every
/// table keyed by `id`.
fn aggregate_sql(aggregate: Aggregate) -> String {
    let field = Field {
        field: f("agg"),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(aggregate)),
    };
    let schema = index(Some("id"), None, vec![field]);
    let pks = ["teams", "projects", "tasks", "tags"]
        .into_iter()
        .map(|table| (table.to_owned(), c("id")))
        .collect();
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &pks,
        &types(&[
            ("users", "id", "bigint"),
            ("projects", "archived", "boolean"),
            ("tasks", "status", "text"),
        ]),
        &ValueColumns::default(),
    )
    .unwrap();
    sql.as_str().to_owned()
}

#[test]
fn exists_on_one_hop_is_an_exists_subquery() {
    assert_eq!(
        aggregate_sql(Aggregate {
            table: t("tasks"),
            op: AggregateOp::Exists,
            key: AggregateKey::Direct(c("user_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: vec![],
        }),
        wrap(
            r#"(EXISTS (SELECT 1 FROM "public"."tasks" AS "rel1" WHERE "rel1"."user_id" = "root"."id"))"#
        ),
    );
}

#[test]
fn an_aggregate_via_one_hop_matches_the_hop_s_rows_of_the_parent() {
    assert_eq!(
        aggregate_sql(Aggregate {
            table: t("tasks"),
            op: AggregateOp::Exists,
            key: AggregateKey::Direct(c("project_id")),
            value_type: None,
            filters: Some(vec![eq("status", "completed")]),
            distinct: false,
            via: vec![hop("projects", "user_id", Some(vec![eq("archived", "false")]))],
            on: vec![],
        }),
        wrap(
            r#"(EXISTS (SELECT 1 FROM "public"."tasks" AS "rel2" WHERE "rel2"."project_id" IN (SELECT "rel1"."id" FROM "public"."projects" AS "rel1" WHERE "rel1"."user_id" = "root"."id" AND ("rel1"."archived" = $1::boolean)) AND ("rel2"."status" = $2::text)))"#
        )
        .replace("\"root\".\"id\" = $1::int4::bigint", "\"root\".\"id\" = $3::int4::bigint"),
    );
}

#[test]
fn an_aggregate_via_two_hops_nests_one_level_per_hop() {
    assert_eq!(
        aggregate_sql(Aggregate {
            table: t("tasks"),
            op: AggregateOp::Count,
            key: AggregateKey::Direct(c("project_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: vec![
                hop("teams", "owner_id", None),
                hop("projects", "team_id", None)
            ],
            on: vec![],
        }),
        wrap(
            r#"(SELECT count(*) FROM "public"."tasks" AS "rel3" WHERE "rel3"."project_id" IN (SELECT "rel2"."id" FROM "public"."projects" AS "rel2" WHERE "rel2"."team_id" IN (SELECT "rel1"."id" FROM "public"."teams" AS "rel1" WHERE "rel1"."owner_id" = "root"."id")))"#
        ),
    );
}

#[test]
fn a_junction_after_via_hops_ties_its_left_key_to_the_last_hop() {
    let through = AggregateKey::Through(kernel::Through {
        table: t("task_tags"),
        left_key: c("task_id"),
        right_key: c("tag_id"),
        filters: None,
    });
    let via = vec![
        hop("projects", "user_id", None),
        hop("tasks", "project_id", None),
    ];
    let aggregate = |distinct| Aggregate {
        table: t("tags"),
        op: AggregateOp::Count,
        key: through.clone(),
        value_type: None,
        filters: None,
        distinct,
        via: via.clone(),
        on: vec![],
    };
    let chain = r#"IN (SELECT "rel2"."id" FROM "public"."tasks" AS "rel2" WHERE "rel2"."project_id" IN (SELECT "rel1"."id" FROM "public"."projects" AS "rel1" WHERE "rel1"."user_id" = "root"."id"))"#;
    assert_eq!(
        aggregate_sql(aggregate(false)),
        wrap(&format!(
            r#"(SELECT count(*) FROM "public"."tags" AS "rel3" JOIN "public"."task_tags" AS "rel4" ON "rel4"."tag_id" = "rel3"."id" WHERE "rel4"."task_id" {chain})"#
        )),
    );
    assert_eq!(
        aggregate_sql(aggregate(true)),
        wrap(&format!(
            r#"(SELECT count(*) FROM "public"."tags" AS "rel3" WHERE "rel3"."id" IN (SELECT "rel4"."tag_id" FROM "public"."task_tags" AS "rel4" WHERE "rel4"."task_id" {chain}))"#
        )),
    );
}

#[test]
fn exists_over_a_junction_wraps_the_junction_subquery() {
    assert_eq!(
        aggregate_sql(Aggregate {
            table: t("tags"),
            op: AggregateOp::Exists,
            key: AggregateKey::Through(kernel::Through {
                table: t("task_tags"),
                left_key: c("task_id"),
                right_key: c("tag_id"),
                filters: None,
            }),
            value_type: None,
            filters: None,
            distinct: false,
            via: vec![hop("tasks", "user_id", None)],
            on: vec![],
        }),
        wrap(
            r#"(EXISTS (SELECT 1 FROM "public"."tags" AS "rel2" JOIN "public"."task_tags" AS "rel3" ON "rel3"."tag_id" = "rel2"."id" WHERE "rel3"."task_id" IN (SELECT "rel1"."id" FROM "public"."tasks" AS "rel1" WHERE "rel1"."user_id" = "root"."id")))"#
        ),
    );
}

fn pair(local: &str, related: &str) -> kernel::ColumnPair {
    kernel::ColumnPair {
        local: c(local),
        related: c(related),
    }
}

fn join_field(
    name: &str,
    table: &str,
    kind: JoinKind,
    on: Vec<kernel::ColumnPair>,
    fields: Vec<Field>,
) -> Field {
    Field {
        field: f(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Join(Join {
            table: t(table),
            kind,
            primary_key: c("id"),
            nullable: true,
            filters: None,
            order_by: None,
            limit: None,
            fields,
            indexed: true,
            on,
        })),
    }
}

#[test]
fn on_pairs_join_every_join_kind_to_its_parent_row_at_any_depth() {
    let shop = join_field(
        "shop",
        "shops",
        JoinKind::BelongsTo {
            column: c("shop_id"),
        },
        vec![pair("region", "region_code")],
        vec![col_field("name", "name")],
    );
    let invoice = join_field(
        "invoice",
        "invoices",
        JoinKind::HasOne {
            foreign_key: c("order_id"),
        },
        vec![pair("tenant_id", "tenant_id")],
        vec![col_field("number", "number")],
    );
    let orders = join_field(
        "orders",
        "orders",
        JoinKind::HasMany {
            foreign_key: c("user_id"),
        },
        vec![pair("tenant_id", "tenant_id"), pair("region", "region")],
        vec![shop, invoice],
    );
    let schema = index(Some("id"), None, vec![orders]);
    let pks = ["orders", "shops", "invoices"]
        .into_iter()
        .map(|table| (table.to_owned(), c("id")))
        .collect();
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(1))],
        &pks,
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('orders', (SELECT coalesce(json_agg(json_build_object('shop', (SELECT json_build_object('name', "rel2"."name") FROM "public"."shops" AS "rel2" WHERE "rel2"."id" = "rel1"."shop_id" AND "rel2"."region_code" = "rel1"."region" LIMIT 1), 'invoice', (SELECT json_build_object('number', "rel3"."number") FROM "public"."invoices" AS "rel3" WHERE "rel3"."order_id" = "rel1"."id" AND "rel3"."tenant_id" = "rel1"."tenant_id" LIMIT 1))), '[]'::json) FROM (SELECT "rel4".* FROM "public"."orders" AS "rel4" WHERE "rel4"."user_id" = "root"."id" AND "rel4"."tenant_id" = "root"."tenant_id" AND "rel4"."region" = "root"."region") AS "rel1")) AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    );
}

#[test]
fn on_pairs_join_a_direct_aggregate_to_its_parent_row() {
    assert_eq!(
        aggregate_sql(Aggregate {
            table: t("tasks"),
            op: AggregateOp::Count,
            key: AggregateKey::Direct(c("user_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: vec![pair("tenant_id", "tenant_id")],
        }),
        wrap(
            r#"(SELECT count(*) FROM "public"."tasks" AS "rel1" WHERE "rel1"."user_id" = "root"."id" AND "rel1"."tenant_id" = "root"."tenant_id")"#
        ),
    );
}

#[test]
fn on_pairs_across_via_select_each_level_s_local_columns() {
    let mut teams = hop("teams", "owner_id", None);
    teams.on = vec![pair("tenant_id", "tenant_id")];
    let projects = hop("projects", "team_id", None);
    assert_eq!(
        aggregate_sql(Aggregate {
            table: t("tasks"),
            op: AggregateOp::Count,
            key: AggregateKey::Direct(c("project_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: vec![teams, projects],
            on: vec![pair("tenant_id", "tenant_id"), pair("team_id", "team_id")],
        }),
        wrap(
            r#"(SELECT count(*) FROM "public"."tasks" AS "rel3" WHERE ("rel3"."project_id", "rel3"."tenant_id", "rel3"."team_id") IN (SELECT "rel2"."id", "rel2"."tenant_id", "rel2"."team_id" FROM "public"."projects" AS "rel2" WHERE "rel2"."team_id" IN (SELECT "rel1"."id" FROM "public"."teams" AS "rel1" WHERE "rel1"."owner_id" = "root"."id" AND "rel1"."tenant_id" = "root"."tenant_id")))"#
        ),
    );
}

fn expr(input: &str) -> kernel::Expression {
    input.parse().unwrap()
}

#[test]
fn an_expression_renders_qualified_quoted_and_fully_grouped() {
    use super::sql::arithmetic;
    for (input, sql) in [
        ("amount", r#""q"."amount""#),
        (
            "quantity * unit_price",
            r#"("q"."quantity" * "q"."unit_price")"#,
        ),
        ("a + b * c", r#"("q"."a" + ("q"."b" * "q"."c"))"#),
        ("(a + b) * c", r#"(("q"."a" + "q"."b") * "q"."c")"#),
        ("a - b - c", r#"(("q"."a" - "q"."b") - "q"."c")"#),
        ("a - (b - c)", r#"("q"."a" - ("q"."b" - "q"."c"))"#),
        (
            "a / 2 / 3.5",
            r#"(("q"."a" / NULLIF(2, 0)) / NULLIF(3.5, 0))"#,
        ),
        (
            "total / quantity",
            r#"("q"."total" / NULLIF("q"."quantity", 0))"#,
        ),
        (
            "a / (b - c)",
            r#"("q"."a" / NULLIF(("q"."b" - "q"."c"), 0))"#,
        ),
        ("-a * b", r#"((-"q"."a") * "q"."b")"#),
        ("a - -b", r#"("q"."a" - (-"q"."b"))"#),
        ("--a", r#"(-(-"q"."a"))"#),
        ("-(a + 1)", r#"(-("q"."a" + 1))"#),
        (
            "Quantity*Unit_Price",
            r#"("q"."quantity" * "q"."unit_price")"#,
        ),
    ] {
        assert_eq!(arithmetic(&expr(input), "q"), sql, "{input}");
    }
}

/// Integers compute in `numeric`, and an integer divided by an integer
/// still truncates; a column of any other type is left as it is.
#[test]
fn an_exact_expression_carries_its_integers_as_numeric() {
    use super::sql::exact_arithmetic;
    let is_integer = |column: &ColumnName| ["a", "b"].contains(&column.as_ref());
    for (input, sql) in [
        ("a * b", r#"("q"."a"::numeric * "q"."b"::numeric)"#),
        ("-a * 2", r#"((-("q"."a"::numeric)) * 2::numeric)"#),
        (
            "a / b",
            r#"div("q"."a"::numeric, NULLIF("q"."b"::numeric, 0))"#,
        ),
        (
            "(a + 1) / 2",
            r#"div(("q"."a"::numeric + 1::numeric), NULLIF(2::numeric, 0))"#,
        ),
        ("a / 2.0", r#"("q"."a"::numeric / NULLIF(2.0, 0))"#),
        (
            "a / price",
            r#"("q"."a"::numeric / NULLIF("q"."price", 0))"#,
        ),
        (
            "a / 9223372036854775808",
            r#"("q"."a"::numeric / NULLIF(9223372036854775808, 0))"#,
        ),
    ] {
        assert_eq!(
            exact_arithmetic(&expr(input), "q", &is_integer),
            sql,
            "{input}"
        );
    }
}

/// The document of a query that relied on a column's type is a JSON null,
/// not an SQL one (a tombstone), once the column has another type.
#[test]
fn a_query_relying_on_column_types_checks_them() {
    let schema = index(
        Some("id"),
        None,
        vec![aggregate_field(
            "worked",
            AggregateOp::Sum(expr("hours * rate")),
        )],
    );
    let number = |column: &str, integer, type_oid| {
        (
            ("tasks".to_owned(), column.to_owned()),
            Number { integer, type_oid },
        )
    };
    let values = ValueColumns {
        numbers: BTreeMap::from([number("hours", true, 23), number("rate", false, 1700)]),
        ..ValueColumns::default()
    };
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &values,
    )
    .unwrap();
    let sql = sql.as_str();
    assert!(
        sql.starts_with(
            r#"SELECT CASE WHEN (SELECT pg_typeof((NULL::"public"."tasks")."hours")::oid = 23 AND pg_typeof((NULL::"public"."tasks")."rate")::oid = 1700) THEN json_build_object("#
        ),
        "{sql}"
    );
    assert!(
        sql.contains(r#") ELSE 'null'::json END AS "document""#),
        "{sql}"
    );
    assert!(
        sql.contains(r#"sum(("rel1"."hours"::numeric * "rel1"."rate"))"#),
        "{sql}"
    );
}

fn aggregate_field(name: &str, op: AggregateOp) -> Field {
    Field {
        source: FieldSource::Relation(Relation::Aggregate(Aggregate {
            table: t("tasks"),
            op,
            key: AggregateKey::Direct(c("user_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: vec![],
        })),
        ..col_field(name, name)
    }
}

#[test]
fn every_folding_op_wraps_the_expression() {
    for (op, name) in [
        (AggregateOp::Sum as fn(_) -> _, "sum"),
        (AggregateOp::Avg, "avg"),
        (AggregateOp::Min, "min"),
        (AggregateOp::Max, "max"),
    ] {
        assert_eq!(
            aggregate_sql(Aggregate {
                table: t("tasks"),
                op: op(expr("hours * rate")),
                key: AggregateKey::Direct(c("user_id")),
                value_type: None,
                filters: None,
                distinct: false,
                via: Vec::new(),
                on: vec![],
            }),
            wrap(&format!(
                r#"(SELECT {name}(("rel1"."hours" * "rel1"."rate")) FROM "public"."tasks" AS "rel1" WHERE "rel1"."user_id" = "root"."id")"#
            )),
        );
    }
}

#[test]
fn an_expression_reads_the_aggregated_table_through_via_and_through() {
    assert_eq!(
        aggregate_sql(Aggregate {
            table: t("tasks"),
            op: AggregateOp::Sum(expr("hours * rate")),
            key: AggregateKey::Direct(c("project_id")),
            value_type: None,
            filters: None,
            distinct: false,
            via: vec![hop("projects", "user_id", None)],
            on: vec![],
        }),
        wrap(
            r#"(SELECT sum(("rel2"."hours" * "rel2"."rate")) FROM "public"."tasks" AS "rel2" WHERE "rel2"."project_id" IN (SELECT "rel1"."id" FROM "public"."projects" AS "rel1" WHERE "rel1"."user_id" = "root"."id"))"#
        ),
    );
    assert_eq!(
        through_aggregate_sql(AggregateOp::Sum(expr("weight * 2")), false, None, None),
        wrap(
            r#"(SELECT sum(("rel1"."weight" * 2)) FROM "public"."products" AS "rel1" JOIN "public"."order_items" AS "rel2" ON "rel2"."product_id" = "rel1"."id" WHERE "rel2"."order_id" = "root"."id")"#
        ),
    );
}

fn array_field(
    name: &str,
    transforms: Vec<kernel::Transform>,
    default: Option<GenericValue>,
) -> Field {
    let mut field = col_field(name, name);
    if let FieldSource::Column(column) = &mut field.source {
        column.array = true;
        column.transforms = transforms;
        column.default = default;
    }
    field
}

#[test]
fn an_array_column_without_transforms_reads_the_column_and_leaves_its_default_to_the_decoder() {
    let schema = index(
        Some("id"),
        None,
        vec![
            col_field("id", "id"),
            array_field(
                "tags",
                Vec::new(),
                Some(GenericValue::Array(vec![GenericValue::String(
                    "general".into(),
                )])),
            ),
        ],
    );
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT json_build_object('id', "root"."id", 'tags', "root"."tags") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = $1::int4::bigint"#
    );
}

#[test]
fn an_array_column_applies_its_transforms_to_each_string_element() {
    let schema = index(
        Some("id"),
        None,
        vec![array_field(
            "tags",
            vec![kernel::Transform::Trim, kernel::Transform::Lowercase],
            None,
        )],
    );
    let (sql, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    let column = r#""root"."tags""#;
    let value = format!("to_json({column})");
    let undecodable = r"(position(E'\\u' IN e.v::text) > 0 AND regexp_replace(replace(e.v::text, E'\\\\', ' '), E'\\\\u[dD][89abAB][0-9a-fA-F]{2}\\\\u[dD][c-fC-F][0-9a-fA-F]{2}', ' ', 'g') ~ E'\\\\u(0000|[dD][89a-fA-F])')";
    let expected = format!(
        "CASE WHEN coalesce(json_typeof({value}), 'null') = 'null' THEN NULL ELSE coalesce((SELECT json_agg(CASE WHEN \
         json_typeof(e.v) <> 'string' THEN e.v WHEN {undecodable} THEN \
         json_build_object('flusso:undecodable', NULL) ELSE to_json(lower(trim(e.v #>> '{{}}'))) END \
         ORDER BY e.o) FROM json_array_elements(CASE json_typeof({value}) WHEN 'array' THEN \
         {value} ELSE json_build_array({value}) END) WITH ORDINALITY AS e(v, o)), '[]'::json) END"
    );
    assert!(
        sql.as_str().contains(&format!("'tags', {expected})")),
        "{}",
        sql.as_str()
    );
}

/// The root-key lookup names each link's bound type, so links of different
/// types never share a prepared statement.
#[test]
fn root_keys_query_casts_each_link_from_its_bound_type() {
    let (sql, params) = root_keys_query(
        &db(),
        &t("users"),
        (&c("id"), "numeric", "numeric"),
        &[
            GenericValue::Decimal("1.500".parse().unwrap()),
            GenericValue::String("NaN".to_owned()),
        ],
        "numeric",
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT format('%s', "id") AS "id", "id"::numeric AS "id:typed" FROM "public"."users" WHERE "id" IN ($1::numeric::numeric, $2::text::numeric)"#
    );
    assert_eq!(params.len(), 2);
}

fn bytes(entries: &[(&str, &str, Bytes)]) -> ValueColumns {
    ValueColumns {
        bytes: entries
            .iter()
            .map(|(table, column, kind)| (((*table).to_owned(), (*column).to_owned()), *kind))
            .collect(),
        ..ValueColumns::default()
    }
}

fn bytes_sql(
    fields: Vec<Field>,
    pks: &HashMap<String, ColumnName>,
    bytes: &ValueColumns,
) -> String {
    let schema = index(Some("id"), None, fields);
    let (single, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        pks,
        &id_types(),
        bytes,
    )
    .unwrap();
    let (batched, _) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7)],
        pks,
        &id_types(),
        bytes,
        constructor(&RootKey::Unique),
    )
    .unwrap();
    let object = |sql: &str| {
        sql.split(" AS \"document\"")
            .next()
            .and_then(|head| head.split("json_build_object").nth(1))
            .unwrap()
            .to_owned()
    };
    assert_eq!(object(single.as_str()), object(batched.as_str()));
    single.as_str().to_owned()
}

/// What `bytea_output = hex` renders, whatever the session says (issue #298).
const HEX: &str = r"E'\\x' || encode(";

#[test]
fn a_bytea_column_renders_as_hex_text_whatever_its_declared_type() {
    let mut fallback = col_field("fallback", "spare");
    if let FieldSource::Column(column) = &mut fallback.source {
        column.default = Some(GenericValue::String(r"\x0909".to_owned()));
    }
    let sql = bytes_sql(
        vec![
            col_field("blob", "blob"),
            fallback,
            col_field("email", "email"),
        ],
        &HashMap::new(),
        &bytes(&[
            ("users", "blob", Bytes::Scalar),
            ("users", "spare", Bytes::Scalar),
        ]),
    );
    assert!(
        sql.contains(&format!(r#"'blob', ({HEX}"root"."blob", 'hex'))"#)),
        "{sql}"
    );
    assert!(
        sql.contains(&format!(
            r#"'fallback', ({HEX}coalesce("root"."spare", '\x0909'), 'hex'))"#
        )),
        "{sql}"
    );
    assert!(sql.contains(r#"'email', "root"."email")"#), "{sql}");
}

#[test]
fn a_bytea_array_renders_each_element_as_hex_text_in_order() {
    let sql = bytes_sql(
        vec![array_field("blobs", Vec::new(), None)],
        &HashMap::new(),
        &bytes(&[("users", "blobs", Bytes::Array)]),
    );
    let column = r#""root"."blobs""#;
    assert!(
        sql.contains(&format!(
            "'blobs', CASE WHEN array_ndims({column}) = 1 THEN (SELECT json_agg(({HEX}flusso_bytes.b, 'hex')) \
             ORDER BY flusso_bytes.n) FROM unnest({column}) WITH ORDINALITY AS flusso_bytes(b, n)) \
             ELSE to_json({column}) END)"
        )),
        "{sql}"
    );
}

#[test]
fn an_array_field_over_a_bytea_applies_its_transforms_to_the_hex_text() {
    let sql = bytes_sql(
        vec![array_field(
            "blob",
            vec![kernel::Transform::Lowercase],
            None,
        )],
        &HashMap::new(),
        &bytes(&[("users", "blob", Bytes::Scalar)]),
    );
    assert!(
        sql.contains(&format!(r#"to_json(({HEX}"root"."blob", 'hex')))"#)),
        "{sql}"
    );
}

#[test]
fn a_bytea_inside_a_join_and_an_aggregate_renders_as_hex_text() {
    let parts = join_field(
        "parts",
        "parts",
        JoinKind::HasMany {
            foreign_key: c("user_id"),
        },
        Vec::new(),
        vec![col_field("blob", "blob")],
    );
    let over_parts = |name: &str, op: AggregateOp| Field {
        field: f(name),
        options: Default::default(),
        emit: true,
        source: FieldSource::Relation(Relation::Aggregate(Aggregate {
            table: t("parts"),
            op,
            key: AggregateKey::Direct(c("user_id")),
            value_type: Some(kernel::FlussoType::Binary),
            filters: None,
            distinct: false,
            via: Vec::new(),
            on: vec![],
        })),
    };
    let pks = HashMap::from([("parts".to_owned(), c("id"))]);
    let sql = bytes_sql(
        vec![
            parts,
            over_parts(
                "partIds",
                AggregateOp::Ids {
                    element_type: kernel::FlussoType::Binary,
                },
            ),
            over_parts("first", AggregateOp::Min(c("id").into())),
            over_parts("last", AggregateOp::Max(c("id").into())),
        ],
        &pks,
        &bytes(&[
            ("parts", "blob", Bytes::Scalar),
            ("parts", "id", Bytes::Scalar),
        ]),
    );
    for expected in [
        format!(r#"'blob', ({HEX}"rel1"."blob", 'hex'))"#),
        format!(r#"json_agg(({HEX}"rel3"."id", 'hex')))"#),
        format!(r#"(SELECT ({HEX}min("rel4"."id"), 'hex')) FROM"#),
        format!(r#"(SELECT ({HEX}max("rel5"."id"), 'hex')) FROM"#),
    ] {
        assert!(sql.contains(&expected), "{expected}\n{sql}");
    }
}

/// A `decimal` past `Decimal`'s range is a `BigDecimal`: it is bound as its
/// text and cast from `text`, like any key carried as text, so its statement
/// is not shared with a `numeric`-bound one.
#[test]
fn a_big_decimal_key_binds_as_text() {
    let big = GenericValue::BigDecimal(
        kernel::BigDecimal::parse("100000000000000000000000000000.5").unwrap(),
    );
    assert_eq!(
        sql::key_cast(&big, "pg_catalog.numeric").as_deref(),
        Some("::text::pg_catalog.numeric")
    );
    let decimal = GenericValue::Decimal("1.5".parse().unwrap());
    assert_eq!(
        sql::key_cast(&decimal, "pg_catalog.numeric").as_deref(),
        Some("::numeric::pg_catalog.numeric")
    );
}

/// A key several root rows share builds the row its tie-break orders first,
/// in a batched build (`DISTINCT ON`) as in a single one (`ORDER BY …
/// LIMIT 1`): the table's primary key, else the text of the columns the
/// document reads, else (a raw filter) the whole row's text.
#[test]
fn a_shared_key_picks_the_row_its_tie_break_orders_first() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let by_primary_key = TieBreak::primary_key(&[c("id"), c("sub")]);
    let (single, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert!(first_row(single, &by_primary_key).as_str().ends_with(
        r#"WHERE "root"."id" = $1::int4::bigint ORDER BY "root"."id", "root"."sub" LIMIT 1"#
    ));
    let (batched, _) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7)],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Shared(by_primary_key)),
    )
    .unwrap();
    assert!(
        batched.as_str().contains(
            r#"(SELECT DISTINCT ON ("root"."id") "root"."id" AS "flusso_key", json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = ANY(ARRAY[$1::int4::bigint]) ORDER BY "root"."id", "root"."id", "root"."sub") AS "flusso_built""#
        ),
        "{}",
        batched.as_str()
    );
    assert_eq!(
        TieBreak::read_columns(&[c("v"), c("id")]),
        TieBreak::read_columns(&[c("id"), c("v")]),
        "the order of the columns read is fixed"
    );
    let (single, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert!(
        first_row(single, &TieBreak::read_columns(&[c("v"), c("id")]))
            .as_str()
            .ends_with(
                r#"ORDER BY "root"."id"::text COLLATE "C", "root"."v"::text COLLATE "C" LIMIT 1"#
            )
    );
    let (single, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    assert!(
        first_row(single, &TieBreak::whole_row())
            .as_str()
            .ends_with(r#"ORDER BY ROW("root".*)::text COLLATE "C" LIMIT 1"#)
    );
}

/// A batch whose keys pair by value is main's own query: the root rows with
/// each row's key beside its document, no join.
#[test]
fn a_batch_paired_by_key_selects_each_rows_key_and_no_join() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let (sql, _) = documents_by_key_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7), GenericValue::Int(9)],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
        (
            constructor(&RootKey::Unique),
            &[("pg_catalog.int8", "int8")],
        ),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT format('%s', "root"."id") AS "doc_key", "root"."id"::pg_catalog.int8 AS "doc_key:typed", json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = ANY(ARRAY[$1::int4::bigint, $2::int4::bigint])"#
    );
}

/// Keys are grouped by the type they are bound as and each group is padded to
/// a power of two by repeating its last key; the positions array carries
/// where each key was requested, `0` for a pad, so every row still pairs
/// with its own position and the statement's text depends only on the kinds
/// and the padded sizes.
#[test]
fn keys_of_several_kinds_keep_their_positions() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let (sql, params) = documents_query(
        &schema,
        &[c("id")],
        &[
            GenericValue::Int(7),
            GenericValue::BigInt(9),
            GenericValue::Int(8),
            GenericValue::Int(6),
        ],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"WHERE "root"."id" = ANY(ARRAY[$1::int4::bigint, $2::int4::bigint, $3::int4::bigint, $4::int4::bigint, $5::int8::bigint]) OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest(ARRAY[$1::int4::bigint, $2::int4::bigint, $3::int4::bigint, $4::int4::bigint, $5::int8::bigint], $6::int8[]) AS "flusso_numbered"("flusso_key", "flusso_position") WHERE "flusso_numbered"."flusso_position" > 0)"#
        ),
        "{}",
        sql.as_str()
    );
    assert_eq!(
        params,
        vec![
            GenericValue::Int(7),
            GenericValue::Int(8),
            GenericValue::Int(6),
            GenericValue::Int(6),
            GenericValue::BigInt(9),
            GenericValue::Array(
                [1, 3, 4, 0, 2]
                    .into_iter()
                    .map(GenericValue::BigInt)
                    .collect()
            ),
        ],
        "three int4 keys padded to four by repeating the last, the pad at position 0"
    );
}

/// With no column to order by (the document reads nothing on the root but
/// its key) every row sharing a key builds the same document: a single
/// build takes any, and a batch orders by its key alone. No `ORDER BY` is
/// left without a term.
#[test]
fn a_tie_break_with_nothing_to_order_by_renders_no_order() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let any_row = TieBreak::read_columns(&[]);
    let (single, _) = document_query(
        &schema,
        &[(c("id"), GenericValue::Int(7))],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
    )
    .unwrap();
    let single = first_row(single, &any_row);
    assert!(
        single
            .as_str()
            .ends_with(r#"WHERE "root"."id" = $1::int4::bigint"#),
        "{}",
        single.as_str()
    );
    let (batched, _) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7)],
        &HashMap::new(),
        &id_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Shared(any_row)),
    )
    .unwrap();
    assert!(
        batched
            .as_str()
            .contains(r#"ORDER BY "root"."id") AS "flusso_built""#),
        "{}",
        batched.as_str()
    );
}

/// Joined, a partitioned root and a batch of fewer than sixteen keys write
/// their keys as a constructor; any other batch as array parameters.
#[test]
fn a_batch_writes_its_keys_in_the_form_its_root_and_size_need() {
    let one = |root, keys| KeyForm::for_batch(root, keys, 1);
    let joined = |form| Some((form, Pairing::Join));
    assert_eq!(one(keyed(false), 1), joined(KeyForm::Constructor));
    assert_eq!(one(keyed(false), 15), joined(KeyForm::Constructor));
    assert_eq!(one(keyed(false), 16), joined(KeyForm::Parameters));
    assert_eq!(one(keyed(false), 512), joined(KeyForm::Parameters));
    assert_eq!(one(keyed(true), 1), joined(KeyForm::Constructor));
}

/// On a root partitioned by its one key column a batch is looked up per key
/// from eight ids, or from a quarter of the root's partitions where that is
/// more: a constructor under sixteen ids and parameters from there on. A
/// smaller batch is joined, its keys a constructor at every size.
#[test]
fn a_batch_of_one_column_is_looked_up_per_key_on_a_root_partitioned_by_it() {
    let joined = Some((KeyForm::Constructor, Pairing::Join));
    // Each root's partitions and the fewest ids it looks up per key.
    for (partitions, from) in [
        (1, 8),
        (4, 8),
        (32, 8),
        (33, 9),
        (64, 16),
        (65, 17),
        (512, 128),
        (4_096, 1_024),
    ] {
        let one = |keys| KeyForm::for_batch(partitioned_by_key(partitions), keys, 1);
        let per_key = |keys: usize| {
            let form = if keys < 16 {
                KeyForm::Constructor
            } else {
                KeyForm::Parameters
            };
            Some((form, Pairing::PerKey))
        };
        assert_eq!(one(1), joined, "{partitions} partitions");
        assert_eq!(one(from - 1), joined, "{partitions} partitions");
        assert_eq!(one(from), per_key(from), "{partitions} partitions");
        assert_eq!(one(from + 1), per_key(from + 1), "{partitions} partitions");
        assert_eq!(one(2_048), per_key(2_048), "{partitions} partitions");
    }
}

/// A root whose average leaf is within eight pages is joined at every size: a
/// probe of a partition that small is a sequential scan of it. One page more
/// and it is looked up per key; a root with no pages on record (never
/// analysed) or no partition is joined.
#[test]
fn a_root_of_small_partitions_is_joined_at_every_size() {
    let sized = |count, pages| RootLayout {
        partitions: Some(Leaves { count, pages }),
        unique_key: true,
        pages: 0,
        server_version: PG16,
    };
    let joined = Some((KeyForm::Constructor, Pairing::Join));
    for root in [
        sized(4, 0),
        sized(4, 8),
        sized(4, 32),
        sized(64, 512),
        sized(0, 0),
    ] {
        for keys in [1, 8, 16, 512] {
            assert_eq!(
                KeyForm::for_batch(root, keys, 1),
                joined,
                "{root:?}, {keys} keys"
            );
        }
    }
    for root in [sized(4, 33), sized(64, 513)] {
        assert_eq!(
            KeyForm::for_batch(root, 512, 1),
            Some((KeyForm::Parameters, Pairing::PerKey)),
            "{root:?}"
        );
    }
    // Several key columns have no cheaper form to fall back on.
    assert_eq!(
        KeyForm::for_batch(sized(4, 0), 512, 2),
        Some((KeyForm::Parameters, Pairing::PerKey))
    );
}

/// A partitioned root keyed by one column it isn't partitioned by, so several
/// rows may share a key, is joined at every size, its keys a constructor: a
/// lookup per key would probe every partition once per key.
#[test]
fn a_shared_key_of_one_column_on_a_partitioned_root_is_joined_at_every_size() {
    for keys in [1, 2, 7, 8, 15, 16, 17, 512] {
        assert_eq!(
            KeyForm::for_batch(shared_partitioned(), keys, 1),
            Some((KeyForm::Constructor, Pairing::Join)),
            "{keys} keys"
        );
    }
    let unpartitioned = RootLayout {
        partitions: None,
        unique_key: false,
        pages: 0,
        server_version: PG16,
    };
    assert_eq!(
        KeyForm::for_batch(unpartitioned, 16, 1),
        Some((KeyForm::Parameters, Pairing::Join))
    );
}

/// On Postgres before 17, an unpartitioned root of 1 to 16 pages keyed by its
/// whole primary key has a batch of 16 keys or more of one column
/// semi-joined to its keys. A page more, no page on record, a key fewer or
/// Postgres 17, and the batch keeps `= ANY`.
#[test]
fn a_batch_of_one_column_is_semi_joined_on_a_root_of_a_few_pages() {
    for pages in [1, 2, 16] {
        for keys in [16, 17, 512] {
            assert_eq!(
                KeyForm::for_batch(of_pages(pages), keys, 1),
                Some((KeyForm::Parameters, Pairing::Hashed)),
                "{pages} pages, {keys} keys"
            );
        }
        for keys in [1, 2, 10, 15] {
            assert_eq!(
                KeyForm::for_batch(of_pages(pages), keys, 1),
                Some((KeyForm::Constructor, Pairing::Join)),
                "{pages} pages, {keys} keys"
            );
        }
    }
    for pages in [0, 17, 1_000] {
        for (keys, form) in [(10, KeyForm::Constructor), (16, KeyForm::Parameters)] {
            assert_eq!(
                KeyForm::for_batch(of_pages(pages), keys, 1),
                Some((form, Pairing::Join)),
                "{pages} pages, {keys} keys"
            );
        }
    }
    for (server_version, pairing) in [
        (140_000, Pairing::Hashed),
        (169_999, Pairing::Hashed),
        (PG17, Pairing::Join),
        (180_001, Pairing::Join),
    ] {
        let root = RootLayout {
            server_version,
            ..of_pages(4)
        };
        assert_eq!(
            KeyForm::for_batch(root, 16, 1),
            Some((KeyForm::Parameters, pairing)),
            "server {server_version}"
        );
    }
}

/// The semi-join is for a root of a few pages keyed by one column, its whole
/// primary key: a key several rows may share, a key of several columns and a
/// partitioned root keep the forms they had, whatever pages are on record.
#[test]
fn only_a_unique_key_of_one_column_on_an_unpartitioned_root_is_semi_joined() {
    let shared = RootLayout {
        unique_key: false,
        ..of_pages(4)
    };
    let partitioned = RootLayout {
        partitions: Some(leaves(4)),
        ..of_pages(4)
    };
    let small_leaves = RootLayout {
        partitions: Some(Leaves { count: 4, pages: 8 }),
        ..of_pages(4)
    };
    for keys in [1, 2, 10, 16, 512] {
        for (root, columns) in [
            (shared, 1),
            (partitioned, 1),
            (small_leaves, 1),
            (of_pages(4), 2),
            (shared, 2),
        ] {
            let found = KeyForm::for_batch(root, keys, columns);
            assert!(
                !matches!(found, Some((_, Pairing::Hashed))),
                "{root:?}, {keys} keys of {columns} columns: {found:?}"
            );
            let unsized_root = RootLayout { pages: 0, ..root };
            assert_eq!(
                found,
                KeyForm::for_batch(unsized_root, keys, columns),
                "{root:?}, {keys} keys of {columns} columns"
            );
        }
    }
}

/// A semi-joined batch reads the root through `IN (SELECT … FROM unnest(…))`
/// over the array parameter `= ANY` compares with, each key cast as before,
/// in the statement paired by key and the one paired by position; the rest
/// of the statement is the joined form's.
#[test]
fn a_semi_joined_batch_unnests_the_array_the_joined_form_compares_with() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let unique = RootKey::Unique;
    let varchar = types(&[("users", "id", r#"pg_catalog."varchar""#)]);
    let read_back: &[ReadBack<'_>] = &[(r#"pg_catalog."varchar""#, "varchar")];
    let keys: Vec<GenericValue> = (0..16)
        .map(|n| GenericValue::String(format!("k{n}")))
        .collect();
    {
        let (form, array) = (KeyForm::Parameters, r#"$1::text[]::pg_catalog."varchar"[]"#);
        let semi = format!(
            r#"WHERE "root"."id" IN (SELECT "flusso_member" FROM unnest({array}) AS "flusso_keys"("flusso_member"))"#
        );
        let statements = |pairing| {
            let shape = Shape {
                root_key: &unique,
                form,
                pairing,
            };
            let (by_position, _) = documents_query(
                &schema,
                &[c("id")],
                &keys,
                &HashMap::new(),
                &varchar,
                &ValueColumns::default(),
                shape,
            )
            .unwrap();
            let (by_key, _) = documents_by_key_query(
                &schema,
                &[c("id")],
                &keys,
                &HashMap::new(),
                &varchar,
                &ValueColumns::default(),
                (shape, read_back),
            )
            .unwrap();
            (by_position.as_str().to_owned(), by_key.as_str().to_owned())
        };
        let (by_position, by_key) = statements(Pairing::Hashed);
        let (joined_by_position, joined_by_key) = statements(Pairing::Join);
        assert!(by_key.ends_with(&semi), "{by_key}");
        assert!(
            by_position.contains(&format!(r#"{semi} OFFSET 0) AS "flusso_built" FULL JOIN "#)),
            "{by_position}"
        );
        for (hashed, joined) in [
            (&by_position, &joined_by_position),
            (&by_key, &joined_by_key),
        ] {
            assert!(!hashed.contains("= ANY("), "{hashed}");
            let (before, after) = hashed.split_once(&semi).unwrap();
            assert!(joined.starts_with(before), "{joined}");
            assert!(joined.ends_with(after), "{joined}");
        }
    }
}

/// As array parameters, one kind of keys is one parameter that both the
/// root's condition and the `unnest` read; several kinds are one each,
/// unnested beside their positions. Keys bound as the key column's own type
/// are the root's `= ANY` as they are; a kind bound as another has the list
/// read through a sub-select there, so its cast runs once per statement
/// (issue #643).
#[test]
fn a_large_batch_passes_its_keys_as_one_array_per_kind() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let unique = RootKey::Unique;
    let parameters = Shape {
        root_key: &unique,
        form: KeyForm::Parameters,
        pairing: Pairing::Join,
    };
    let id_types = types(&[("users", "id", "pg_catalog.int4")]);
    let (sql, params) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7), GenericValue::Int(9)],
        &HashMap::new(),
        &id_types,
        &ValueColumns::default(),
        parameters,
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"WHERE "root"."id" = ANY($1::int4[]::pg_catalog.int4[]) OFFSET 0) AS "flusso_built" FULL JOIN unnest($1::int4[]::pg_catalog.int4[]) WITH ORDINALITY AS "flusso_requested"("flusso_key", "flusso_position")"#
        ),
        "{}",
        sql.as_str()
    );
    assert_eq!(
        params,
        vec![GenericValue::Array(vec![
            GenericValue::Int(7),
            GenericValue::Int(9)
        ])]
    );
    let (sql, params) = documents_query(
        &schema,
        &[c("id")],
        &[
            GenericValue::Int(7),
            GenericValue::BigInt(9),
            GenericValue::Int(8),
        ],
        &HashMap::new(),
        &id_types,
        &ValueColumns::default(),
        parameters,
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"WHERE "root"."id" = ANY((SELECT ($1::int4[]::pg_catalog.int4[] || $3::int8[]::pg_catalog.int4[])::pg_catalog.int4[])::pg_catalog.int4[]) OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest($1::int4[]::pg_catalog.int4[], $2::int8[]) UNION ALL SELECT * FROM unnest($3::int8[]::pg_catalog.int4[], $4::int8[]))"#
        ),
        "{}",
        sql.as_str()
    );
    assert_eq!(params.len(), 4);
    let (sql, params) = documents_by_key_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(7), GenericValue::Int(9)],
        &HashMap::new(),
        &id_types,
        &ValueColumns::default(),
        (parameters, &[("pg_catalog.int4", "int4")]),
    )
    .unwrap();
    assert!(
        sql.as_str()
            .ends_with(r#"WHERE "root"."id" = ANY($1::int4[]::pg_catalog.int4[])"#),
        "{}",
        sql.as_str()
    );
    assert_eq!(params.len(), 1);
}

/// A key type is the type a value is bound as only under that type's own
/// name in `pg_catalog`, quoted or not: any other name is a cast that makes
/// a new array. Only a `varchar` is compared as another type than itself.
#[test]
fn a_key_type_is_the_bound_type_only_under_its_own_name() {
    for (bound, key_type) in [
        (Type::INT4, "pg_catalog.int4"),
        (Type::TEXT, "pg_catalog.text"),
        (Type::NUMERIC, r#"pg_catalog."numeric""#),
        (Type::TIMESTAMP, r#"pg_catalog."timestamp""#),
    ] {
        assert!(sql::is_bound_as(&bound, key_type), "{key_type}");
    }
    for (bound, key_type) in [
        (Type::TEXT, r#"pg_catalog."varchar""#),
        (Type::TEXT, "pg_catalog.bpchar"),
        (Type::TEXT, "pg_catalog.name"),
        (Type::TEXT, "public.citext"),
        (Type::TEXT, "app.text"),
        (Type::TEXT, "text"),
        (Type::INT8, "pg_catalog.int4"),
        (Type::TEXT, r#"pg_catalog."numeric""#),
    ] {
        assert!(!sql::is_bound_as(&bound, key_type), "{key_type}");
    }
    for (key_type, compared) in [
        (r#"pg_catalog."varchar""#, "pg_catalog.text"),
        ("pg_catalog.varchar", "pg_catalog.text"),
        ("pg_catalog.bpchar", "pg_catalog.bpchar"),
        ("public.citext", "public.citext"),
        ("app.varchar", "app.varchar"),
    ] {
        assert_eq!(sql::compared_as(key_type), compared);
    }
}

/// Text keys of a `varchar` root are bound as `text[]` and cast to the key
/// type (issue #643): the root's condition reads the list through a
/// sub-select, paired by position or by value, so no plan casts the array
/// once per row. The sub-select hands it over as `text[]`, the type a
/// `varchar` is compared as; any other key type as itself.
#[test]
fn a_large_batch_bound_as_another_type_than_its_key_reads_its_keys_once() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let unique = RootKey::Unique;
    let parameters = Shape {
        root_key: &unique,
        form: KeyForm::Parameters,
        pairing: Pairing::Join,
    };
    let varchar = types(&[("users", "id", r#"pg_catalog."varchar""#)]);
    let keys = [
        GenericValue::String("a".into()),
        GenericValue::String("b".into()),
    ];
    let (sql, params) = documents_query(
        &schema,
        &[c("id")],
        &keys,
        &HashMap::new(),
        &varchar,
        &ValueColumns::default(),
        parameters,
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"WHERE "root"."id" = ANY((SELECT ($1::text[]::pg_catalog."varchar"[])::pg_catalog.text[])::pg_catalog.text[]) OFFSET 0) AS "flusso_built" FULL JOIN unnest($1::text[]::pg_catalog."varchar"[]) WITH ORDINALITY AS "flusso_requested"("flusso_key", "flusso_position")"#
        ),
        "{}",
        sql.as_str()
    );
    assert_eq!(params.len(), 1);
    let (sql, _) = documents_by_key_query(
        &schema,
        &[c("id")],
        &keys,
        &HashMap::new(),
        &varchar,
        &ValueColumns::default(),
        (parameters, &[(r#"pg_catalog."varchar""#, "varchar")]),
    )
    .unwrap();
    assert!(
        sql.as_str().ends_with(
            r#"WHERE "root"."id" = ANY((SELECT ($1::text[]::pg_catalog."varchar"[])::pg_catalog.text[])::pg_catalog.text[])"#
        ),
        "{}",
        sql.as_str()
    );

    let citext = types(&[("users", "id", "public.citext")]);
    let (sql, _) = documents_by_key_query(
        &schema,
        &[c("id")],
        &keys,
        &HashMap::new(),
        &citext,
        &ValueColumns::default(),
        (parameters, &[("public.citext", "citext")]),
    )
    .unwrap();
    assert!(
        sql.as_str().ends_with(
            r#"WHERE "root"."id" = ANY((SELECT ($1::text[]::public.citext[])::public.citext[])::public.citext[])"#
        ),
        "{}",
        sql.as_str()
    );

    let text = types(&[("users", "id", "pg_catalog.text")]);
    let (sql, _) = documents_by_key_query(
        &schema,
        &[c("id")],
        &keys,
        &HashMap::new(),
        &text,
        &ValueColumns::default(),
        (parameters, &[("pg_catalog.text", "text")]),
    )
    .unwrap();
    assert!(
        sql.as_str()
            .ends_with(r#"WHERE "root"."id" = ANY($1::text[]::pg_catalog.text[])"#),
        "{}",
        sql.as_str()
    );
}

fn walk_schema() -> IndexSchema {
    IndexSchema {
        version: 1,
        table: TableName::try_new("users").unwrap(),
        db_schema: DatabaseSchema::try_new("app").unwrap(),
        primary_key: Some(ColumnName::try_new("id").unwrap()),
        doc_id: None,
        soft_delete: None,
        filters: None,
        fields: Vec::new(),
    }
}

fn key_page(after: Option<&GenericValue>, operators: &WalkOperators) -> String {
    let column = ColumnName::try_new("id").unwrap();
    let key = WalkKey {
        column: &column,
        key_type: "pg_catalog.int8",
        base_name: "int8",
        operators,
    };
    key_page_of(&walk_schema(), &HashMap::new(), key, after).0
}

fn key_page_of(
    schema: &IndexSchema,
    col_types: &HashMap<(String, String), String>,
    key: WalkKey<'_>,
    after: Option<&GenericValue>,
) -> (String, Vec<GenericValue>) {
    let page = key_page_query(
        schema,
        key,
        col_types,
        after,
        &GenericValue::BigInt(99),
        1024,
        KeyScope::Documents,
    )
    .unwrap();
    assert_eq!(page.filtered, page.sql.as_str().contains("AS \"kept\""));
    (page.sql.as_str().to_owned(), page.filters)
}

/// `walk_schema` keeping the rows of `kind` "tool" with an owner that a raw
/// filter lets through, soft-deleted by `deleted_at`.
fn filtered_walk_schema() -> (IndexSchema, HashMap<(String, String), String>) {
    let mut schema = walk_schema();
    schema.soft_delete = Some(SoftDelete::Column(SoftDeleteColumn {
        column: ColumnName::try_new("deleted_at").unwrap(),
        when: None,
    }));
    schema.filters = Some(vec![
        Filter::ValueOp(ValueOpFilter {
            column: ColumnName::try_new("kind").unwrap(),
            op: FilterOp::Eq,
            value: FilterValue::Single("tool".into()),
        }),
        Filter::NullCheck(kernel::NullCheckFilter {
            column: ColumnName::try_new("owner").unwrap(),
            op: kernel::NullOp::IsNotNull,
        }),
    ]);
    (schema, types(&[("users", "kind", "pg_catalog.text")]))
}

/// The condition a key page reports each row by.
fn kept_condition(page: &str) -> &str {
    let (_, rest) = page.split_once("\"within\", ((").unwrap();
    rest.split_once(") IS TRUE) AS \"kept\" FROM ").unwrap().0
}

fn int8_walk<'a>(column: &'a ColumnName, operators: &'a WalkOperators) -> WalkKey<'a> {
    WalkKey {
        column,
        key_type: "pg_catalog.int8",
        base_name: "int8",
        operators,
    }
}

/// A key is kept exactly when its build finds a row: the condition a page
/// reports is the document query's, text and parameters, over the same
/// alias. And it is reported, not filtered by: the statement's `WHERE` holds
/// the cursor alone, so it is planned as the unfiltered page.
#[test]
fn a_key_page_reports_the_rows_the_document_query_keeps() {
    let (schema, col_types) = filtered_walk_schema();
    let column = ColumnName::try_new("id").unwrap();
    let ops = WalkOperators::qualified("pg_catalog");
    let (document, document_params) = document_query(
        &schema,
        &[],
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
    )
    .unwrap();
    let document = document.as_str();
    let (from, condition) = document.rsplit_once(" WHERE ").unwrap();
    assert!(
        from.ends_with("FROM \"app\".\"users\" AS \"root\""),
        "{from}"
    );

    let (first, first_params) = key_page_of(&schema, &col_types, int8_walk(&column, &ops), None);
    assert_eq!(kept_condition(&first), condition);
    assert_eq!(first_params, document_params);
    assert!(
        first.ends_with(
            "AS \"kept\" FROM \"app\".\"users\" AS \"root\" \
             ORDER BY \"root\".\"id\" USING OPERATOR(pg_catalog.<) LIMIT 1024"
        ),
        "{first}"
    );
    assert!(
        first.contains("(\"id\" OPERATOR(pg_catalog.<=) $2::int8::pg_catalog.int8)"),
        "{first}"
    );

    let after = GenericValue::BigInt(7);
    let (later, later_params) =
        key_page_of(&schema, &col_types, int8_walk(&column, &ops), Some(&after));
    assert_eq!(kept_condition(&later), condition);
    assert_eq!(later_params, document_params);
    assert!(
        later.ends_with(
            "AS \"root\" WHERE \"id\" OPERATOR(pg_catalog.>) $2::int8::pg_catalog.int8 \
             ORDER BY \"root\".\"id\" USING OPERATOR(pg_catalog.<) LIMIT 1024"
        ),
        "{later}"
    );
    assert!(
        later.contains("OPERATOR(pg_catalog.<=) $3::int8::pg_catalog.int8"),
        "{later}"
    );
}

/// Root filters with no soft delete, and soft delete with no root filter.
#[test]
fn a_key_page_reports_by_whichever_of_soft_delete_and_root_filters_there_is() {
    let column = ColumnName::try_new("id").unwrap();
    let ops = WalkOperators::bare();
    let condition_of = |schema: &IndexSchema, col_types| {
        let (document, _) = document_query(
            schema,
            &[],
            &HashMap::new(),
            col_types,
            &ValueColumns::default(),
        )
        .unwrap();
        document
            .as_str()
            .rsplit_once(" WHERE ")
            .unwrap()
            .1
            .to_owned()
    };

    let (mut filters_only, col_types) = filtered_walk_schema();
    filters_only.soft_delete = None;
    let (page, _) = key_page_of(&filters_only, &col_types, int8_walk(&column, &ops), None);
    assert_eq!(
        kept_condition(&page),
        condition_of(&filters_only, &col_types)
    );

    let (mut soft_only, col_types) = filtered_walk_schema();
    soft_only.filters = None;
    let (page, params) = key_page_of(&soft_only, &col_types, int8_walk(&column, &ops), None);
    assert_eq!(kept_condition(&page), condition_of(&soft_only, &col_types));
    assert!(params.is_empty());
    assert!(page.contains("(\"id\" <= $1::int8"), "{page}");
}

/// A walk of every key reads the statement an index with no filter reads,
/// whatever the index filters: no row is left out, so each builds its delete.
#[test]
fn a_key_page_of_every_key_reports_no_row_as_left_out() {
    let (schema, col_types) = filtered_walk_schema();
    let column = ColumnName::try_new("id").unwrap();
    let ops = WalkOperators::qualified("pg_catalog");
    let page = key_page_query(
        &schema,
        int8_walk(&column, &ops),
        &col_types,
        None,
        &GenericValue::BigInt(99),
        1024,
        KeyScope::Every,
    )
    .unwrap();
    assert!(!page.filtered);
    assert!(page.filters.is_empty());
    assert_eq!(page.sql.as_str(), key_page(None, &ops));
}

/// Raw SQL can change its answer with no change the index resolves, so an
/// index that leaves rows out by it reads every key: its page reports no
/// row as left out, under either scope, whether the raw fragment is a root
/// filter or the soft delete's condition.
#[test]
fn a_key_page_of_an_index_filtered_by_raw_sql_reports_no_row_as_left_out() {
    let raw = || {
        Filter::Raw(kernel::RawFilter {
            raw: kernel::RawFilterValue::try_new("root.expires_at > now()").unwrap(),
        })
    };
    let (mut filtered, col_types) = filtered_walk_schema();
    filtered.filters.as_mut().unwrap().push(raw());
    let (mut soft_deleted, _) = filtered_walk_schema();
    soft_deleted.filters = None;
    soft_deleted.soft_delete = Some(SoftDelete::Column(SoftDeleteColumn {
        column: ColumnName::try_new("deleted_at").unwrap(),
        when: Some(vec![raw()]),
    }));
    let column = ColumnName::try_new("id").unwrap();
    let ops = WalkOperators::qualified("pg_catalog");
    for schema in [filtered, soft_deleted] {
        let page = key_page_query(
            &schema,
            int8_walk(&column, &ops),
            &col_types,
            None,
            &GenericValue::BigInt(99),
            1024,
            KeyScope::Documents,
        )
        .unwrap();
        assert!(!page.filtered);
        assert!(page.filters.is_empty());
        assert_eq!(page.sql.as_str(), key_page(None, &ops));
    }
}

/// `ORDER BY` takes a bare name for an output column first, and a page
/// selects `key`, `within` and `kept`: a root keyed by a column of one of
/// those names is still ordered by the column, named through its relation.
#[test]
fn a_key_column_named_as_an_output_column_is_ordered_by_the_column() {
    let ops = WalkOperators::qualified("pg_catalog");
    for name in ["kept", "key", "within"] {
        let column = ColumnName::try_new(name).unwrap();
        let (mut schema, col_types) = filtered_walk_schema();
        schema.primary_key = Some(column.clone());
        let (filtered, _) = key_page_of(&schema, &col_types, int8_walk(&column, &ops), None);
        assert!(
            filtered.contains(&format!(" ORDER BY \"root\".\"{name}\" USING ")),
            "{filtered}"
        );
        let mut plain = walk_schema();
        plain.primary_key = Some(column.clone());
        let (unfiltered, _) = key_page_of(&plain, &HashMap::new(), int8_walk(&column, &ops), None);
        assert!(
            unfiltered.contains(&format!(" ORDER BY \"app\".\"users\".\"{name}\" USING ")),
            "{unfiltered}"
        );
        let last = last_key_query(&plain, int8_walk(&column, &ops));
        assert!(
            last.as_str()
                .contains(&format!(" ORDER BY \"app\".\"users\".\"{name}\" USING ")),
            "{}",
            last.as_str()
        );
    }
}

#[test]
fn the_first_key_page_reads_from_the_start_in_key_order() {
    assert_eq!(
        key_page(None, &WalkOperators::qualified("pg_catalog")),
        "SELECT format('%s', \"id\") AS \"key\", \"id\"::pg_catalog.int8 AS \"key:typed\", \
         (\"id\" OPERATOR(pg_catalog.<=) $1::int8::pg_catalog.int8) AS \"within\" \
         FROM \"app\".\"users\" ORDER BY \"app\".\"users\".\"id\" USING OPERATOR(pg_catalog.<) \
         LIMIT 1024"
    );
}

#[test]
fn a_later_key_page_binds_the_last_key_and_the_bound_with_their_types_spelled_out() {
    let ops = WalkOperators::qualified("\"ext\"");
    let page = key_page(Some(&GenericValue::BigInt(7)), &ops);
    assert!(
        page.contains("WHERE \"id\" OPERATOR(\"ext\".>) $1::int8::pg_catalog.int8 ORDER BY"),
        "{page}"
    );
    assert!(
        page.contains("OPERATOR(\"ext\".<=) $2::int8::pg_catalog.int8"),
        "{page}"
    );
    assert!(
        key_page(Some(&GenericValue::String("infinity".to_owned())), &ops)
            .contains(".>) $1::text::pg_catalog.int8")
    );
}

#[test]
fn a_walk_whose_operators_the_role_may_not_name_uses_the_bare_ones() {
    let page = key_page(Some(&GenericValue::BigInt(7)), &WalkOperators::bare());
    assert!(page.contains("WHERE \"id\" > $1"), "{page}");
    assert!(page.contains("(\"id\" <= $2"), "{page}");
    assert!(
        page.contains("ORDER BY \"app\".\"users\".\"id\" USING < LIMIT"),
        "{page}"
    );
}

#[test]
fn the_last_key_is_the_first_in_the_walks_reverse_order() {
    let column = ColumnName::try_new("id").unwrap();
    let ops = WalkOperators::qualified("\"ext\"");
    let key = WalkKey {
        column: &column,
        key_type: "\"ext\".\"citext\"",
        base_name: "citext",
        operators: &ops,
    };
    assert_eq!(
        last_key_query(&walk_schema(), key).as_str(),
        "SELECT format('%s', \"id\") AS \"key\", \"id\"::\"ext\".\"citext\" AS \"key:typed\" \
         FROM \"app\".\"users\" ORDER BY \"app\".\"users\".\"id\" USING OPERATOR(\"ext\".>) \
         LIMIT 1"
    );
}

fn pair_types() -> HashMap<(String, String), String> {
    types(&[
        ("users", "tenant", "pg_catalog.int4"),
        ("users", "id", "pg_catalog.text"),
    ])
}

fn pair_columns() -> [ColumnName; 2] {
    [c("tenant"), c("id")]
}

/// A key of several columns is looked up as a row value in the unnested
/// constructors, one per column, numbered id by id and column by column,
/// and joined back on every column.
#[test]
fn a_key_of_several_columns_is_a_row_value_in_one_constructor_per_column() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let (sql, params) = documents_query(
        &schema,
        &pair_columns(),
        &[
            GenericValue::Int(1),
            GenericValue::String("a".into()),
            GenericValue::Int(2),
            GenericValue::String("b".into()),
            GenericValue::Int(3),
            GenericValue::String("c".into()),
        ],
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Unique),
    )
    .unwrap();
    let constructors = r#"ARRAY[$1::int4::pg_catalog.int4, $3::int4::pg_catalog.int4, $5::int4::pg_catalog.int4, $7::int4::pg_catalog.int4], ARRAY[$2::text::pg_catalog.text, $4::text::pg_catalog.text, $6::text::pg_catalog.text, $8::text::pg_catalog.text]"#;
    assert_eq!(
        sql.as_str(),
        format!(
            r#"SELECT "doc_position", "document" FROM (SELECT "flusso_requested"."flusso_position" AS "doc_position", "flusso_built"."document" FROM (SELECT "root"."tenant" AS "flusso_key", "root"."id" AS "flusso_key_2", json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE ("root"."tenant", "root"."id") IN (SELECT * FROM unnest({constructors}) AS "flusso_keys") OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest({constructors}, $9::int8[]) AS "flusso_numbered"("flusso_key", "flusso_key_2", "flusso_position") WHERE "flusso_numbered"."flusso_position" > 0) AS "flusso_requested"("flusso_key", "flusso_key_2", "flusso_position") ON "flusso_built"."flusso_key" = "flusso_requested"."flusso_key" AND "flusso_built"."flusso_key_2" = "flusso_requested"."flusso_key_2" OFFSET 0) AS "flusso_paired" WHERE "flusso_paired"."document" IS NOT NULL"#
        )
    );
    assert_eq!(params.len(), 9, "three ids padded to four, then positions");
    assert_eq!(
        params.last(),
        Some(&GenericValue::Array(
            [1, 2, 3, 0].into_iter().map(GenericValue::BigInt).collect()
        ))
    );
}

/// Ids are grouped by the kinds of all their parts: as array parameters, one
/// group is one array per column unnested `WITH ORDINALITY`, several are
/// unnested beside their positions and looked up through `UNION ALL`.
#[test]
fn a_large_batch_of_several_columns_passes_one_array_per_kind_group_and_column() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let unique = RootKey::Unique;
    let parameters = Shape {
        root_key: &unique,
        form: KeyForm::Parameters,
        pairing: Pairing::Join,
    };
    let one_group = [
        GenericValue::Int(1),
        GenericValue::String("a".into()),
        GenericValue::Int(2),
        GenericValue::String("b".into()),
    ];
    let (sql, params) = documents_query(
        &schema,
        &pair_columns(),
        &one_group,
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        parameters,
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"IN (SELECT * FROM unnest($1::int4[]::pg_catalog.int4[], $2::text[]::pg_catalog.text[]) AS "flusso_keys") OFFSET 0) AS "flusso_built" FULL JOIN unnest($1::int4[]::pg_catalog.int4[], $2::text[]::pg_catalog.text[]) WITH ORDINALITY AS "flusso_requested"("flusso_key", "flusso_key_2", "flusso_position")"#
        ),
        "{}",
        sql.as_str()
    );
    assert_eq!(params.len(), 2);

    let (sql, params) = documents_query(
        &schema,
        &pair_columns(),
        &[
            GenericValue::Int(1),
            GenericValue::String("a".into()),
            GenericValue::BigInt(2),
            GenericValue::String("b".into()),
        ],
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        parameters,
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"IN (SELECT * FROM unnest($1::int4[]::pg_catalog.int4[], $2::text[]::pg_catalog.text[]) AS "flusso_keys" UNION ALL SELECT * FROM unnest($4::int8[]::pg_catalog.int4[], $5::text[]::pg_catalog.text[]) AS "flusso_keys") OFFSET 0) AS "flusso_built" FULL JOIN (SELECT * FROM unnest($1::int4[]::pg_catalog.int4[], $2::text[]::pg_catalog.text[], $3::int8[]) UNION ALL SELECT * FROM unnest($4::int8[]::pg_catalog.int4[], $5::text[]::pg_catalog.text[], $6::int8[]))"#
        ),
        "{}",
        sql.as_str()
    );
    assert_eq!(params.len(), 6);
}

/// A shared key of several columns keeps one row per key: the first its
/// tie-break orders, every key column ordered first.
#[test]
fn a_shared_key_of_several_columns_keeps_the_row_its_tie_break_orders_first() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let (sql, _) = documents_query(
        &schema,
        &pair_columns(),
        &[
            GenericValue::Int(1),
            GenericValue::String("a".into()),
            GenericValue::Int(2),
            GenericValue::String("b".into()),
        ],
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        constructor(&RootKey::Shared(TieBreak::read_columns(&[c("id")]))),
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"(SELECT DISTINCT ON ("root"."tenant", "root"."id") "root"."tenant" AS "flusso_key", "root"."id" AS "flusso_key_2", "#
        ),
        "{}",
        sql.as_str()
    );
    assert!(
        sql.as_str().contains(
            r#"ORDER BY "root"."tenant", "root"."id", "root"."id"::text COLLATE "C") AS "flusso_built""#
        ),
        "{}",
        sql.as_str()
    );
}

/// Paired by key, a key of several columns selects each column under its own
/// alias, read back as its own type, with no join.
#[test]
fn a_batch_of_several_columns_paired_by_key_selects_each_key_column() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let (sql, _) = documents_by_key_query(
        &schema,
        &pair_columns(),
        &[
            GenericValue::Int(1),
            GenericValue::String("a".into()),
            GenericValue::Int(2),
            GenericValue::String("b".into()),
        ],
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        (
            constructor(&RootKey::Unique),
            &[("pg_catalog.int4", "int4"), ("pg_catalog.text", "text")],
        ),
    )
    .unwrap();
    assert!(
        sql.as_str().starts_with(
            r#"SELECT format('%s', "root"."tenant") AS "doc_key", "root"."tenant"::pg_catalog.int4 AS "doc_key:typed", format('%s', "root"."id") AS "doc_key_2", "root"."id"::pg_catalog.text AS "doc_key_2:typed", json_build_object"#
        ),
        "{}",
        sql.as_str()
    );
    assert!(!sql.as_str().contains("FULL JOIN"), "{}", sql.as_str());
    assert_eq!(doc_key_alias(0), "doc_key");
    assert_eq!(doc_key_alias(2), "doc_key_3");
}

/// A key of several columns builds one id alone; more are a constructor
/// under sixteen ids and parameters from there on, joined on an unpartitioned
/// root and looked up per key on a partitioned one.
#[test]
fn a_batch_of_several_columns_is_looked_up_per_key_on_a_partitioned_root() {
    let pair = |partitioned, keys| KeyForm::for_batch(keyed(partitioned), keys, 2);
    assert_eq!(pair(false, 1), None);
    assert_eq!(pair(false, 2), Some((KeyForm::Constructor, Pairing::Join)));
    assert_eq!(pair(false, 15), Some((KeyForm::Constructor, Pairing::Join)));
    assert_eq!(pair(false, 16), Some((KeyForm::Parameters, Pairing::Join)));
    assert_eq!(pair(true, 1), None);
    assert_eq!(pair(true, 2), Some((KeyForm::Constructor, Pairing::PerKey)));
    assert_eq!(
        pair(true, 15),
        Some((KeyForm::Constructor, Pairing::PerKey))
    );
    assert_eq!(pair(true, 16), Some((KeyForm::Parameters, Pairing::PerKey)));
    assert_eq!(
        pair(true, 512),
        Some((KeyForm::Parameters, Pairing::PerKey))
    );
    assert_eq!(
        KeyForm::for_batch(keyed(true), 512, 3),
        Some((KeyForm::Parameters, Pairing::PerKey))
    );
    assert_eq!(
        KeyForm::for_batch(shared_partitioned(), 512, 2),
        Some((KeyForm::Parameters, Pairing::PerKey)),
        "several columns are looked up per key whether or not they are the whole key"
    );
}

fn pair_keys(keys: &[(GenericValue, &str)]) -> Vec<GenericValue> {
    keys.iter()
        .flat_map(|(tenant, id)| [tenant.clone(), GenericValue::String((*id).into())])
        .collect()
}

fn per_key_sql(schema: &IndexSchema, keys: &[(GenericValue, &str)], shape: Shape<'_>) -> String {
    let (sql, _) = documents_query(
        schema,
        &pair_columns(),
        &pair_keys(keys),
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        shape,
    )
    .unwrap();
    sql.as_str().to_owned()
}

/// Looked up per key, the requested keys are unnested with their positions
/// and each is read in a lateral subquery comparing every key column, behind
/// an `OFFSET 0`; no join back, no outer level. A constructor holds at least
/// eight keys, pads included, so Postgres keeps the plan of a small batch.
#[test]
fn a_batch_looked_up_per_key_reads_each_key_in_a_fenced_lateral() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let (sql, params) = documents_query(
        &schema,
        &pair_columns(),
        &pair_keys(&[
            (GenericValue::Int(1), "a"),
            (GenericValue::Int(2), "b"),
            (GenericValue::Int(3), "c"),
        ]),
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        per_key(&RootKey::Unique, KeyForm::Constructor),
    )
    .unwrap();
    assert_eq!(
        sql.as_str(),
        r#"SELECT "flusso_requested"."flusso_position" AS "doc_position", "flusso_built"."document" FROM (SELECT * FROM unnest(ARRAY[$1::int4::pg_catalog.int4, $3::int4::pg_catalog.int4, $5::int4::pg_catalog.int4, $7::int4::pg_catalog.int4, $9::int4::pg_catalog.int4, $11::int4::pg_catalog.int4, $13::int4::pg_catalog.int4, $15::int4::pg_catalog.int4], ARRAY[$2::text::pg_catalog.text, $4::text::pg_catalog.text, $6::text::pg_catalog.text, $8::text::pg_catalog.text, $10::text::pg_catalog.text, $12::text::pg_catalog.text, $14::text::pg_catalog.text, $16::text::pg_catalog.text], $17::int8[]) AS "flusso_numbered"("flusso_key", "flusso_key_2", "flusso_position") WHERE "flusso_numbered"."flusso_position" > 0) AS "flusso_requested"("flusso_key", "flusso_key_2", "flusso_position") CROSS JOIN LATERAL (SELECT json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE "root"."tenant" = "flusso_requested"."flusso_key" AND "root"."id" = "flusso_requested"."flusso_key_2" OFFSET 0) AS "flusso_built""#
    );
    assert_eq!(
        params.len(),
        17,
        "three ids padded to eight, then positions"
    );
    assert_eq!(
        params.last(),
        Some(&GenericValue::Array(
            [1, 2, 3, 0, 0, 0, 0, 0]
                .into_iter()
                .map(GenericValue::BigInt)
                .collect()
        ))
    );
}

/// Keys of two kinds share one constructor per column, each kind padded on
/// its own to at least eight, the pads at position 0.
#[test]
fn a_per_key_constructor_pads_each_kind_of_keys_apart() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let (sql, params) = documents_query(
        &schema,
        &pair_columns(),
        &pair_keys(&[
            (GenericValue::BigInt(1), "a"),
            (GenericValue::Int(2), "b"),
            (GenericValue::Int(3), "c"),
            (GenericValue::Int(4), "d"),
        ]),
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        per_key(&RootKey::Unique, KeyForm::Constructor),
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"FROM (SELECT * FROM unnest(ARRAY[$1::int4::pg_catalog.int4, $3::int4::pg_catalog.int4, $5::int4::pg_catalog.int4, $7::int4::pg_catalog.int4, $9::int4::pg_catalog.int4, $11::int4::pg_catalog.int4, $13::int4::pg_catalog.int4, $15::int4::pg_catalog.int4, $17::int8::pg_catalog.int4, $19::int8::pg_catalog.int4, $21::int8::pg_catalog.int4, $23::int8::pg_catalog.int4, $25::int8::pg_catalog.int4, $27::int8::pg_catalog.int4, $29::int8::pg_catalog.int4, $31::int8::pg_catalog.int4], ARRAY[$2::text::pg_catalog.text, $4::text::pg_catalog.text, $6::text::pg_catalog.text, $8::text::pg_catalog.text, $10::text::pg_catalog.text, $12::text::pg_catalog.text, $14::text::pg_catalog.text, $16::text::pg_catalog.text, $18::text::pg_catalog.text, $20::text::pg_catalog.text, $22::text::pg_catalog.text, $24::text::pg_catalog.text, $26::text::pg_catalog.text, $28::text::pg_catalog.text, $30::text::pg_catalog.text, $32::text::pg_catalog.text], $33::int8[]) AS "flusso_numbered""#
        ),
        "{sql:?}"
    );
    assert_eq!(
        params.last(),
        Some(&GenericValue::Array(
            [2, 3, 4, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]
                .into_iter()
                .map(GenericValue::BigInt)
                .collect()
        ))
    );
}

/// As array parameters, one kind of keys is unnested `WITH ORDINALITY`, and
/// several are a `UNION ALL` of one `unnest` per kind beside its positions.
#[test]
fn a_large_batch_looked_up_per_key_unnests_one_array_per_kind_group_and_column() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let unique = RootKey::Unique;
    let parameters = per_key(&unique, KeyForm::Parameters);
    let lateral = r#"CROSS JOIN LATERAL (SELECT json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE "root"."tenant" = "flusso_requested"."flusso_key" AND "root"."id" = "flusso_requested"."flusso_key_2" OFFSET 0) AS "flusso_built""#;

    let one_kind = per_key_sql(
        &schema,
        &[(GenericValue::Int(1), "a"), (GenericValue::Int(2), "b")],
        parameters,
    );
    assert_eq!(
        one_kind,
        format!(
            r#"SELECT "flusso_requested"."flusso_position" AS "doc_position", "flusso_built"."document" FROM unnest($1::int4[]::pg_catalog.int4[], $2::text[]::pg_catalog.text[]) WITH ORDINALITY AS "flusso_requested"("flusso_key", "flusso_key_2", "flusso_position") {lateral}"#
        )
    );

    let two_kinds = per_key_sql(
        &schema,
        &[(GenericValue::Int(1), "a"), (GenericValue::BigInt(2), "b")],
        parameters,
    );
    assert_eq!(
        two_kinds,
        format!(
            r#"SELECT "flusso_requested"."flusso_position" AS "doc_position", "flusso_built"."document" FROM (SELECT * FROM unnest($1::int4[]::pg_catalog.int4[], $2::text[]::pg_catalog.text[], $3::int8[]) UNION ALL SELECT * FROM unnest($4::int8[]::pg_catalog.int4[], $5::text[]::pg_catalog.text[], $6::int8[])) AS "flusso_requested"("flusso_key", "flusso_key_2", "flusso_position") {lateral}"#
        )
    );
}

/// A shared key's lateral keeps the row its tie-break orders first, or any
/// row when there is nothing to order by; a unique key's is fenced by
/// `OFFSET 0`. Every one ends the subquery, so none is pulled up.
#[test]
fn a_per_key_lookup_is_fenced_by_what_its_root_key_needs() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let keys = [(GenericValue::Int(1), "a"), (GenericValue::Int(2), "b")];
    let ending = |root_key: RootKey| {
        let sql = per_key_sql(&schema, &keys, per_key(&root_key, KeyForm::Constructor));
        let (_, fence) = sql
            .rsplit_once(r#""root"."id" = "flusso_requested"."flusso_key_2""#)
            .unwrap();
        fence.to_owned()
    };

    assert_eq!(ending(RootKey::Unique), r#" OFFSET 0) AS "flusso_built""#);
    assert_eq!(
        ending(RootKey::Shared(TieBreak::primary_key(&[
            c("tenant"),
            c("id"),
            c("seq")
        ]))),
        r#" ORDER BY "root"."tenant", "root"."id", "root"."seq" LIMIT 1) AS "flusso_built""#
    );
    assert_eq!(
        ending(RootKey::Shared(TieBreak::read_columns(&[c("id")]))),
        r#" ORDER BY "root"."id"::text COLLATE "C" LIMIT 1) AS "flusso_built""#
    );
    assert_eq!(
        ending(RootKey::Shared(TieBreak::read_columns(std::iter::empty::<
            &ColumnName,
        >()))),
        r#" LIMIT 1) AS "flusso_built""#
    );
}

/// Soft delete and the root filters sit inside the lateral, after the key
/// comparison and before the fence, their parameters after the keys'.
#[test]
fn a_per_key_lookup_folds_soft_delete_and_root_filters_into_the_lateral() {
    let mut schema = index(None, None, vec![col_field("id", "id")]);
    schema.soft_delete = Some(SoftDelete::Column(SoftDeleteColumn {
        column: c("deleted_at"),
        when: None,
    }));
    schema.filters = Some(vec![eq("status", "active")]);
    let mut col_types = pair_types();
    col_types.extend(types(&[("users", "status", "pg_catalog.text")]));
    let (sql, params) = documents_query(
        &schema,
        &pair_columns(),
        &pair_keys(&[(GenericValue::Int(1), "a"), (GenericValue::Int(2), "b")]),
        &HashMap::new(),
        &col_types,
        &ValueColumns::default(),
        per_key(&RootKey::Unique, KeyForm::Constructor),
    )
    .unwrap();
    assert!(
        sql.as_str().ends_with(
            r#"WHERE "root"."tenant" = "flusso_requested"."flusso_key" AND "root"."id" = "flusso_requested"."flusso_key_2" AND NOT ((CASE WHEN "root"."deleted_at" IS NULL THEN false WHEN pg_typeof("root"."deleted_at") = 'boolean'::regtype THEN "root"."deleted_at"::text::boolean ELSE true END)) AND ("root"."status" = $18::pg_catalog.text) OFFSET 0) AS "flusso_built""#
        ),
        "{}",
        sql.as_str()
    );
    assert_eq!(params.len(), 18);
}

/// A batch looked up per key has no by-key form: its inner level alone is
/// the row-value `IN` that scans every partition.
#[test]
fn a_batch_looked_up_per_key_is_never_paired_by_value() {
    let schema = index(None, None, vec![col_field("id", "id")]);
    let result = documents_by_key_query(
        &schema,
        &pair_columns(),
        &pair_keys(&[(GenericValue::Int(1), "a"), (GenericValue::Int(2), "b")]),
        &HashMap::new(),
        &pair_types(),
        &ValueColumns::default(),
        (
            per_key(&RootKey::Unique, KeyForm::Constructor),
            &[("pg_catalog.int4", "int4"), ("pg_catalog.text", "text")],
        ),
    );
    assert!(result.is_err());
}

/// A chunk is the largest power of two whose keys fit in a statement's
/// parameters in the form a chunk of its size takes, and in the constructor
/// a remainder under sixteen takes, beside what the document binds.
#[test]
fn a_chunk_is_as_large_as_its_parameters_allow() {
    assert_eq!(chunk_len(512, keyed(false), 1, 0), 512);
    assert_eq!(chunk_len(512, keyed(true), 1, 0), 512);
    assert_eq!(chunk_len(512, keyed(false), 63, 0), 512);
    assert_eq!(chunk_len(512, keyed(false), 64, 0), 512);
    assert_eq!(chunk_len(512, keyed(false), 200, 0), 256);
    assert_eq!(chunk_len(512, keyed(false), 1_600, 0), 32);
    assert_eq!(chunk_len(512, keyed(false), 2, 65_000), 128);
    assert_eq!(chunk_len(500, keyed(false), 1, 0), 256);
    assert_eq!(chunk_len(512, keyed(false), 1, MAX_PARAMS), 1);
    assert_eq!(chunk_len(512, keyed(true), 1, 64_600), 256);
    assert_eq!(chunk_len(512, shared_partitioned(), 1, 64_600), 256);
    assert_eq!(chunk_len(512, shared_partitioned(), 1, 0), 512);
    // A chunk below the root's cut is a joined constructor: two placeholders
    // a key.
    assert_eq!(chunk_len(512, partitioned_by_key(4_096), 1, 0), 512);
    assert_eq!(chunk_len(512, partitioned_by_key(4_096), 1, 64_600), 256);
}

/// A chunk looked up per key leaves room for a remainder under sixteen whose
/// every key is a kind of its own, padded to eight.
#[test]
fn a_chunk_looked_up_per_key_fits_its_padded_constructor() {
    assert_eq!(chunk_len(512, keyed(true), 2, 0), 512);
    assert_eq!(chunk_len(512, keyed(true), 200, 0), 256);
    assert_eq!(chunk_len(512, keyed(true), 546, 0), 64);
    assert_eq!(chunk_len(512, keyed(true), 547, 0), 8);
    assert_eq!(chunk_len(512, keyed(true), 1_600, 0), 4);
    assert_eq!(chunk_len(512, keyed(true), 2, 65_000), 128);
    assert_eq!(chunk_len(512, keyed(true), 2, 65_400), 8);
}

/// A batch of 1,600 columns binds no more parameters than a statement takes
/// in either form at the most ids it is used for: parameters at its chunk's
/// size, a constructor at fifteen, or at its chunk's size where each key is
/// looked up on its own; keys of two kinds padded apart.
#[test]
fn the_widest_batch_stays_within_a_statements_parameters() {
    let columns: Vec<ColumnName> = (0..1_600).map(|n| c(&format!("c{n}"))).collect();
    let types: HashMap<(String, String), String> = columns
        .iter()
        .map(|column| {
            (
                ("users".to_owned(), column.to_string()),
                "pg_catalog.int8".to_owned(),
            )
        })
        .collect();
    let schema = index(None, None, vec![col_field("c0", "c0")]);
    let chunk = chunk_len(512, keyed(false), columns.len(), 0);
    let per_key_chunk = chunk_len(512, keyed(true), columns.len(), 0);
    let cases = [
        (KeyForm::Constructor, Pairing::Join, 15),
        (KeyForm::Parameters, Pairing::Join, chunk),
        (KeyForm::Constructor, Pairing::PerKey, per_key_chunk),
        (KeyForm::Constructor, Pairing::PerKey, per_key_chunk - 1),
    ];
    for (form, pairing, ids) in cases {
        assert_eq!(
            KeyForm::for_batch(keyed(pairing == Pairing::PerKey), ids, columns.len()),
            Some((form, pairing))
        );
        let keys: Vec<GenericValue> = (0..ids)
            .flat_map(|id| {
                let value = if id % 2 == 0 {
                    GenericValue::Int(1)
                } else {
                    GenericValue::BigInt(1)
                };
                std::iter::repeat_n(value, 1_600)
            })
            .collect();
        let shape = Shape {
            root_key: &RootKey::Unique,
            form,
            pairing,
        };
        let (_, params) = documents_query(
            &schema,
            &columns,
            &keys,
            &HashMap::new(),
            &types,
            &ValueColumns::default(),
            shape,
        )
        .unwrap();
        assert!(
            params.len() <= MAX_PARAMS,
            "{form:?} {pairing:?}: {}",
            params.len()
        );
    }
}

/// One key column looked up per key: the keys unnested beside their
/// positions, a constructor padded to eight or one array parameter, and each
/// compared with the root's key column in the fenced lateral.
#[test]
fn a_batch_of_one_column_looked_up_per_key_compares_it_in_the_lateral() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let types = types(&[("users", "id", "pg_catalog.int4")]);
    let unique = RootKey::Unique;
    let render = |form| {
        documents_query(
            &schema,
            &[c("id")],
            &[GenericValue::Int(1), GenericValue::Int(2)],
            &HashMap::new(),
            &types,
            &ValueColumns::default(),
            per_key(&unique, form),
        )
        .unwrap()
    };
    let lateral = r#"CROSS JOIN LATERAL (SELECT json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = "flusso_requested"."flusso_key" OFFSET 0) AS "flusso_built""#;

    let (sql, params) = render(KeyForm::Constructor);
    assert_eq!(
        sql.as_str(),
        format!(
            r#"SELECT "flusso_requested"."flusso_position" AS "doc_position", "flusso_built"."document" FROM (SELECT * FROM unnest(ARRAY[$1::int4::pg_catalog.int4, $2::int4::pg_catalog.int4, $3::int4::pg_catalog.int4, $4::int4::pg_catalog.int4, $5::int4::pg_catalog.int4, $6::int4::pg_catalog.int4, $7::int4::pg_catalog.int4, $8::int4::pg_catalog.int4], $9::int8[]) AS "flusso_numbered"("flusso_key", "flusso_position") WHERE "flusso_numbered"."flusso_position" > 0) AS "flusso_requested"("flusso_key", "flusso_position") {lateral}"#
        )
    );
    assert_eq!(params.len(), 9, "two ids padded to eight, then positions");
    assert_eq!(
        params.last(),
        Some(&GenericValue::Array(
            [1, 2, 0, 0, 0, 0, 0, 0]
                .into_iter()
                .map(GenericValue::BigInt)
                .collect()
        ))
    );

    let (sql, params) = render(KeyForm::Parameters);
    assert_eq!(
        sql.as_str(),
        format!(
            r#"SELECT "flusso_requested"."flusso_position" AS "doc_position", "flusso_built"."document" FROM unnest($1::int4[]::pg_catalog.int4[]) WITH ORDINALITY AS "flusso_requested"("flusso_key", "flusso_position") {lateral}"#
        )
    );
    assert_eq!(params.len(), 1);
}

/// A shared key of one column looked up per key would keep the row its
/// tie-break orders first; joined, as such a batch is built, it is a
/// `DISTINCT ON` over `= ANY(…)`.
#[test]
fn a_shared_key_of_one_column_is_read_through_any_and_distinct_on() {
    let schema = index(Some("id"), None, vec![col_field("id", "id")]);
    let shared = RootKey::Shared(TieBreak::primary_key(&[c("id"), c("region")]));
    let (form, pairing) = KeyForm::for_batch(shared_partitioned(), 2, 1).unwrap();
    let (sql, _) = documents_query(
        &schema,
        &[c("id")],
        &[GenericValue::Int(1), GenericValue::Int(2)],
        &HashMap::new(),
        &types(&[("users", "id", "pg_catalog.int4")]),
        &ValueColumns::default(),
        Shape {
            root_key: &shared,
            form,
            pairing,
        },
    )
    .unwrap();
    assert!(
        sql.as_str().contains(
            r#"SELECT DISTINCT ON ("root"."id") "root"."id" AS "flusso_key", json_build_object('id', "root"."id") AS "document" FROM "public"."users" AS "root" WHERE "root"."id" = ANY(ARRAY[$1::int4::pg_catalog.int4, $2::int4::pg_catalog.int4]) ORDER BY "root"."id", "root"."id", "root"."region""#
        ),
        "{sql:?}"
    );
    assert!(!sql.as_str().contains("LATERAL"), "{sql:?}");
}
