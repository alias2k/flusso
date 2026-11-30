//! `docs/src/query/enums-and-values.md`. Each example sits in its own module:
//! two of them declare a `Tier`.

mod newtypes {
use flusso_query::FlussoRoot;
use serde_json::json;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "customers")]
struct Customer {
    balance: Money,
}

// ANCHOR: newtypes
use flusso_query::{Decimal, FlussoValue};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize, FlussoValue)]
struct Money(Decimal);            // a decimal value

#[derive(serde::Serialize, serde::Deserialize, FlussoValue)]
struct Sku(String);               // a keyword and text value
// ANCHOR_END: newtypes

fn query() -> Vec<serde_json::Value> {
rendered! {
// ANCHOR: newtype_query
Customer::balance().gte(Money(Decimal::ONE));
// ANCHOR_END: newtype_query
}
}

/// A newtype queries as its inner value, with no cast.
#[test]
fn a_decimal_newtype_queries_as_its_decimal() {
    let [range] = query().try_into().unwrap();
    assert_eq!(range, json!({ "range": { "balance": { "gte": 1 } } }));
}
}

mod tagged {
use flusso_query::{FlussoRoot, FlussoValue};
use serde_json::json;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "customers")]
struct Customer {
    tier: Tier,
}

// ANCHOR: enum
#[derive(serde::Serialize, serde::Deserialize, FlussoValue)]
#[serde(rename_all = "camelCase")]
#[flusso(keyword)]
enum Tier { Pro, Enterprise, Free }
// ANCHOR_END: enum

fn query() -> Vec<serde_json::Value> {
rendered! {
// ANCHOR: enum_query
Customer::tier().eq(Tier::Pro);   // term "pro"
// ANCHOR_END: enum_query
}
}

/// `// term "pro"`: matched against its serde string form.
#[test]
fn an_enum_variant_is_matched_by_its_serde_name() {
    assert_eq!(query(), [json!({ "term": { "tier": "pro" } })]);
}
}

mod arrays {
use flusso_query::{FlussoRoot, FlussoValue};
use serde_json::json;

#[derive(serde::Serialize, serde::Deserialize, FlussoValue)]
#[serde(rename_all = "lowercase")]
#[flusso(keyword)]
enum Tag { Urgent, Fragile }

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "orders")]
struct Order {
    tags: Option<Tags>,
}

// ANCHOR: array
#[derive(serde::Serialize, serde::Deserialize, FlussoValue)]
#[serde(transparent)]
struct Tags(Vec<Tag>);            // an array of `Tag`
// ANCHOR_END: array

fn query() -> Vec<serde_json::Value> {
rendered! {
// ANCHOR: array_query
Order::tags().any_of([Tag::Urgent]);   // operators take the element, never `Tags`
// ANCHOR_END: array_query
}
}

#[test]
fn an_array_field_is_queried_by_its_element() {
    assert_eq!(query(), [json!({ "terms": { "tags": ["urgent"] } })]);
}
}

mod hand_written {
use flusso_query::FlussoRoot;

// ANCHOR: hand_written
use flusso_query::{FlussoValue, FlussoValueMeta, KindTag, kind};

#[derive(serde::Serialize, serde::Deserialize)]
struct Count(i64);

impl FlussoValue<kind::Long> for Count {}
impl FlussoValueMeta for Count {
    const KINDS: &'static [KindTag] = &[KindTag::Long];
    const VARIANTS: &'static [&'static str] = &[];
}
flusso_query::embeddable!(Count);
// ANCHOR_END: hand_written

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "customers")]
struct Customer {
    #[serde(rename = "orderCount")]
    order_count: Count,
}
}

mod exhaustive {
use flusso_query::{FlussoRoot, FlussoValue};

// ANCHOR: exhaustive
// Schema: variants: [free, pro, enterprise]
#[derive(serde::Serialize, serde::Deserialize, FlussoValue)]
#[serde(rename_all = "camelCase")]
#[flusso(keyword, exhaustive)]
enum Tier { Free, Pro, Enterprise }   // drop one and the build fails
// ANCHOR_END: exhaustive

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "customers")]
struct Customer {
    tier: Tier,
}
}
