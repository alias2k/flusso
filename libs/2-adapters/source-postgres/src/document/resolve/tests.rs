use kernel::{Aggregate, AggregateKey, AggregateOp, Through};

use super::*;

fn column(name: &str) -> ColumnName {
    ColumnName::try_new(name).unwrap()
}

fn table(name: &str) -> TableName {
    TableName::try_new(name).unwrap()
}

fn count(on: &str, key: AggregateKey) -> Relation {
    Relation::Aggregate(Aggregate {
        table: table(on),
        op: AggregateOp::Count,
        key,
        value_type: None,
        filters: None,
        distinct: false,
        via: Vec::new(),
        on: vec![],
    })
}

fn through() -> AggregateKey {
    AggregateKey::Through(Through {
        table: table("user_tags"),
        left_key: column("user_id"),
        right_key: column("tag_id"),
        filters: None,
    })
}

fn image(parent_id: GenericValue) -> RowImage {
    RowImage(vec![
        (column("id"), GenericValue::Int(7)),
        (column("parent_id"), parent_id),
    ])
}

#[test]
fn a_child_links_to_its_parent_through_its_foreign_key() {
    let relation = count("child", AggregateKey::Direct(column("parent_id")));
    assert_eq!(
        link_on_row(Step::Relation(&relation), &table("child")),
        Some(&column("parent_id"))
    );
}

#[test]
fn a_changed_junction_links_through_left_key_but_the_far_table_does_not() {
    let relation = count("tags", through());
    assert_eq!(
        link_on_row(Step::Relation(&relation), &table("user_tags")),
        Some(&column("user_id"))
    );
    assert_eq!(link_on_row(Step::Relation(&relation), &table("tags")), None);
}

#[test]
fn a_deleted_child_resolves_to_its_old_parent() {
    let parents = with_old_parent(
        Vec::new(),
        &image(GenericValue::Int(1)),
        &column("parent_id"),
    );
    assert_eq!(parents, vec![GenericValue::Int(1)]);
}

#[test]
fn a_reparented_child_resolves_to_both_parents_once() {
    let moved = with_old_parent(
        vec![GenericValue::Int(3)],
        &image(GenericValue::Int(1)),
        &column("parent_id"),
    );
    assert_eq!(moved, vec![GenericValue::Int(3), GenericValue::Int(1)]);

    let stayed = with_old_parent(
        vec![GenericValue::Int(1)],
        &image(GenericValue::Int(1)),
        &column("parent_id"),
    );
    assert_eq!(stayed, vec![GenericValue::Int(1)]);
}

#[test]
fn a_null_or_missing_old_link_adds_nothing() {
    let null = with_old_parent(Vec::new(), &image(GenericValue::Null), &column("parent_id"));
    assert!(null.is_empty());
    let missing = with_old_parent(
        Vec::new(),
        &RowImage(vec![(column("id"), GenericValue::Int(7))]),
        &column("parent_id"),
    );
    assert!(missing.is_empty());
}

#[test]
fn a_via_table_links_to_the_table_before_it_through_its_foreign_key() {
    let hop = kernel::ViaHop {
        table: table("projects"),
        foreign_key: column("user_id"),
        filters: None,
        on: vec![],
    };
    assert_eq!(
        link_on_row(
            Step::Via {
                hop: &hop,
                next_on: &[],
            },
            &table("projects")
        ),
        Some(&column("user_id"))
    );
    assert_eq!(
        link_on_row(
            Step::Via {
                hop: &hop,
                next_on: &[],
            },
            &table("tasks")
        ),
        None
    );
}

fn request(sql: &str, params: Vec<GenericValue>) -> Request {
    (query::SqlString::of(sql), params)
}

/// Answers every request it is asked with the number of requests it ran
/// so far, so a kept answer is told from a fresh one.
async fn ask(lookups: &mut Lookups, runs: &mut u32, request: Request) -> Vec<GenericValue> {
    lookups
        .answer(request, async |_: &Request| {
            *runs += 1;
            Ok(vec![GenericValue::Int(i32::try_from(*runs).unwrap())])
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn each_request_is_run_once_per_change() {
    let mut lookups = Lookups::default();
    let mut runs = 0;
    let order = || {
        request(
            "SELECT order_id FROM items WHERE id = $1",
            vec![GenericValue::Int(7)],
        )
    };

    let first = ask(&mut lookups, &mut runs, order()).await;
    let again = ask(&mut lookups, &mut runs, order()).await;
    let and_again = ask(&mut lookups, &mut runs, order()).await;

    assert_eq!(runs, 1);
    assert_eq!(first, vec![GenericValue::Int(1)]);
    assert_eq!(again, first);
    assert_eq!(and_again, first);
}

#[tokio::test]
async fn requests_sending_different_bytes_are_run_apart() {
    let by_id = "SELECT order_id FROM items WHERE id = $1";
    let by_other = "SELECT order_id FROM items WHERE other_id = $1";
    let apart = [
        request(by_id, vec![GenericValue::Double(0.0)]),
        request(by_id, vec![GenericValue::Double(-0.0)]),
        request(by_id, vec![GenericValue::String("Ab".into())]),
        request(by_id, vec![GenericValue::String("ab".into())]),
        request(by_id, vec![GenericValue::Int(5)]),
        request(by_id, vec![GenericValue::BigInt(5)]),
        request(by_other, vec![GenericValue::Int(5)]),
    ];
    let mut lookups = Lookups::default();
    let mut runs = 0;

    let mut answers = Vec::new();
    for request in apart.iter().cloned() {
        answers.push(ask(&mut lookups, &mut runs, request).await);
    }

    assert_eq!(runs, 7);
    let distinct: HashSet<_> = answers.into_iter().collect();
    assert_eq!(distinct.len(), 7);
}

#[tokio::test]
async fn a_failed_lookup_is_not_remembered() {
    let order = || {
        request(
            "SELECT order_id FROM items WHERE id = $1",
            vec![GenericValue::Int(7)],
        )
    };
    let mut lookups = Lookups::default();
    let mut runs = 0;

    let failed = lookups
        .answer(order(), async |_: &Request| {
            runs += 1;
            Err(SourceError::Query("connection lost".into()).into())
        })
        .await;
    let answered = ask(&mut lookups, &mut runs, order()).await;
    let kept = ask(&mut lookups, &mut runs, order()).await;

    assert!(failed.is_err());
    assert_eq!(runs, 2);
    assert_eq!(answered, vec![GenericValue::Int(2)]);
    assert_eq!(kept, answered);
}

fn probe<'a>(
    on: &'a TableName,
    selects: &'a ColumnName,
    key: &str,
    value: i32,
    from: &str,
) -> Probe<'a> {
    Probe {
        table: on,
        selects,
        key: vec![(column(key), GenericValue::Int(value))],
        cast_from: vec![(table("orders"), column(from))],
    }
}

#[test]
fn probes_of_one_column_read_from_one_column_are_sent_together() {
    let (items, order_id) = (table("items"), column("order_id"));
    let probes = [
        probe(&items, &order_id, "id", 1, "item_id"),
        probe(&items, &order_id, "id", 2, "item_id"),
    ];
    let shared = Probe::shared_column(&probes).unwrap();
    assert_eq!(shared.name, column("id"));
    assert_eq!(shared.cast_from, (table("orders"), column("item_id")));
}

#[test]
fn one_probe_or_probes_cast_apart_are_sent_one_by_one() {
    let (items, order_id) = (table("items"), column("order_id"));
    assert!(Probe::shared_column(&[probe(&items, &order_id, "id", 1, "item_id")]).is_none());
    let read_apart = [
        probe(&items, &order_id, "id", 1, "item_id"),
        probe(&items, &order_id, "id", 2, "other_id"),
    ];
    assert!(Probe::shared_column(&read_apart).is_none());
    let matched_apart = [
        probe(&items, &order_id, "id", 1, "item_id"),
        probe(&items, &order_id, "sku", 2, "item_id"),
    ];
    assert!(Probe::shared_column(&matched_apart).is_none());
    let mut two_columns = probe(&items, &order_id, "id", 1, "item_id");
    two_columns.key.push((column("sku"), GenericValue::Int(3)));
    two_columns.cast_from.push((table("orders"), column("sku")));
    assert!(
        Probe::shared_column(&[two_columns, probe(&items, &order_id, "id", 2, "item_id")])
            .is_none()
    );
}
