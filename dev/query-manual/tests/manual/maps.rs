//! `docs/src/query/maps.md`, and the plugin skill's map example
//! (`plugin/skills/flusso-query/maps.md`, kept equal to the `skill_copy` anchor
//! by `pages::the_plugin_copies_are_the_tested_examples`). The `Translation` and
//! `Product` examples read a `null` map value (issue #294).
use std::collections::HashMap;

use flusso_query::{FieldSpec, FlussoRoot, KindTag};

mod handles {
use flusso_query::FlussoRoot;
use serde_json::json;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "products")]
struct Product {
    sku: String,
}

pub(super) fn handles() -> Vec<serde_json::Value> {
rendered! {
// ANCHOR: handles
Product::name().key("it").matches("scarpe");           // one key: a Text leaf
Product::name().matches("scarpe");                     // every key
Product::prices().between(10, 50);                     // a price in any currency
Product::name().has_key("it");                         // presence of one key
Product::name().exists();                              // any key
// ANCHOR_END: handles
}
}

pub(super) fn one_key() -> Vec<serde_json::Value> {
rendered! {
// ANCHOR: one_key
Product::name().key("en").matches("cafe");                         // finds "Café"
Product::name().key("en").keyword_lowercase().wildcard("*excav*"); // part of a word
Product::labels().key("color").eq("Dark Red");                     // exact term on a keyword
// ANCHOR_END: one_key
}
}

pub(super) fn preferred() -> Vec<serde_json::Value> {
rendered! {
// ANCHOR: prefer
Product::name().matches("scarpe").prefer("it", 3.0).prefer("en", 1.0);
Product::name().match_phrase("scarpe rosse").prefer("it", 1.0).only_preferred();
// ANCHOR_END: prefer
}
}

pub(super) fn views() -> Vec<serde_json::Value> {
rendered! {
// ANCHOR: views
Product::name().keyword().eq("Red Shoes");          // TextMap → exact, any key
Product::labels().keyword_lowercase().eq("sale");   // KeywordMap → case-insensitive, any key
Product::labels().text().matches("sale");           // KeywordMap → analyzed, any key
// ANCHOR_END: views
}
}

pub(super) fn contains() -> Vec<serde_json::Value> {
bodies! {
// ANCHOR: contains
Product::query().query(Product::name().contains("excav"));  // "Excavator", in any key
// ANCHOR_END: contains
}
}

/// What a map handle renders, per the page's own words beside each block.
#[test]
fn every_key_and_one_key_render_as_the_page_says() {
    let [one_key, every_key, ranged, has_key, any_key] = handles().try_into().unwrap();
    assert_eq!(one_key, json!({ "match": { "name.it": "scarpe" } }));
    assert_eq!(every_key["multi_match"]["query"], json!("scarpe"));
    assert_eq!(every_key["multi_match"]["fields"], json!(["name.*"]));
    assert_eq!(ranged["query_string"]["fields"], json!(["prices.*"]));
    assert_eq!(ranged["query_string"]["query"], json!(r#"["10" TO "50"]"#));
    assert_eq!(has_key, json!({ "exists": { "field": "name.it" } }));
    assert_eq!(any_key["exists"]["field"], json!("name"));
}

#[test]
fn a_key_is_a_plain_field_of_its_value_kind() {
    let [accent_folded, part_of_a_word, exact] = one_key().try_into().unwrap();
    assert_eq!(accent_folded, json!({ "match": { "name.en": "cafe" } }));
    assert_eq!(part_of_a_word, json!({ "wildcard": { "name.en.keyword_lowercase": "*excav*" } }));
    assert_eq!(exact, json!({ "term": { "labels.color": "Dark Red" } }));
}

/// "`prefer(key, weight)` weights one key (`name.it^3`)"; "`only_preferred()`
/// drops the all-keys fallback".
#[test]
fn prefer_weights_a_key_and_only_preferred_drops_the_rest() {
    let [ranked, only_italian] = preferred().try_into().unwrap();
    assert_eq!(ranked["multi_match"]["query"], json!("scarpe"));
    assert_eq!(ranked["multi_match"]["fields"], json!(["name.it^3", "name.en^1", "name.*"]));
    assert_eq!(only_italian["multi_match"]["query"], json!("scarpe rosse"));
    assert_eq!(only_italian["multi_match"]["type"], json!("phrase"));
    assert_eq!(only_italian["multi_match"]["fields"], json!(["name.it^1"]));
}

#[test]
fn subfield_views_render_over_every_keys_subfield() {
    let [exact, folded, analyzed] = views().try_into().unwrap();
    assert_eq!(exact["query_string"]["fields"], json!(["name.*.keyword"]));
    assert_eq!(exact["query_string"]["query"], json!(r#""Red Shoes""#));
    assert_eq!(folded["query_string"]["fields"], json!(["labels.*.keyword_lowercase"]));
    assert_eq!(folded["query_string"]["query"], json!(r#""sale""#));
    assert_eq!(analyzed["multi_match"]["fields"], json!(["labels.*.text"]));
    assert_eq!(analyzed["multi_match"]["query"], json!("sale"));
}

/// "a `query_string` of `*excav*` on `name.*.keyword_lowercase`".
#[test]
fn contains_is_a_query_string_over_every_keys_folded_subfield() {
    let [body] = contains().try_into().unwrap();
    let query = &body["query"]["bool"]["must"][0]["query_string"];
    assert_eq!(query["query"], json!("*excav*"));
    assert_eq!(query["fields"], json!(["name.*.keyword_lowercase"]));
}
}

// ANCHOR: translation
use std::collections::BTreeMap;

use flusso_query::{FlussoFragment, FlussoMap};

#[derive(serde::Deserialize, FlussoMap)]
#[flusso(text)]
struct Translation {
    fallback: Option<String>,
    #[serde(flatten)]
    langs: BTreeMap<String, Option<String>>,   // a jsonb column may hold {"it": null}
}

#[derive(serde::Deserialize, FlussoFragment)]
struct Localized { name: Translation }
// ANCHOR_END: translation

// The manual's `name` is a `map` of `text` values.
const LEVEL: &[FieldSpec] = &[FieldSpec {
    name: "name",
    kind: KindTag::Object,
    nullable: false,
    array: false,
    variants: &[],
    map_values: Some(KindTag::Text),
    children: &[],
}];

const _: () = Localized::__flusso_check(LEVEL);

// ANCHOR: skill_copy
#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "products")]
struct Product {
    sku: String,
    title: HashMap<String, Option<String>>,          // map<text>    → TextMap
    codes: Option<HashMap<String, Option<String>>>,  // map<keyword> → KeywordMap (nullable)
    prices: Option<HashMap<String, Option<f64>>>,    // map<double>  → NumberMap
}
// ANCHOR_END: skill_copy

#[test]
fn the_map_examples_read_a_null_value() {
    let localized: Localized =
        serde_json::from_str(r#"{"name":{"fallback":null,"it":null,"en":"Shoes"}}"#).unwrap();
    assert_eq!(localized.name.fallback, None);
    assert_eq!(localized.name.langs.get("it"), Some(&None));

    let product: Product = serde_json::from_str(
        r#"{"sku":"a","title":{"it":null},"codes":{"x":null},"prices":{"eur":null}}"#,
    )
    .unwrap();
    assert_eq!(product.title.get("it"), Some(&None));
    assert_eq!(product.prices.unwrap().get("eur"), Some(&None));
}
