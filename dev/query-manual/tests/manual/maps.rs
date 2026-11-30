//! `docs/src/query/maps.md`, and the plugin skill's map example
//! (`plugin/skills/flusso-query/maps.md`, kept equal to the `plugin` anchor by
//! `pages::the_plugin_map_example_is_the_tested_one`). The `Translation` and
//! `Product` examples read a `null` map value (issue #294).
#![allow(unused_must_use)]
use std::collections::{BTreeMap, HashMap};

use flusso_query::{FieldSpec, FlussoFragment, FlussoMap, FlussoRoot, KindTag};

mod handles {
use flusso_query::FlussoRoot;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "products")]
struct Product {
    sku: String,
}

fn handles() {
// ANCHOR: handles
Product::name().key("it").matches("scarpe");           // one key: a Text leaf
Product::name().matches("scarpe");                     // every key
Product::prices().between(10, 50);                     // a price in any currency
Product::name().has_key("it");                         // presence of one key
Product::name().exists();                              // any key
// ANCHOR_END: handles
}

fn one_key() {
// ANCHOR: one_key
Product::name().key("en").matches("cafe");                         // finds "Café"
Product::name().key("en").keyword_lowercase().wildcard("*excav*"); // part of a word
Product::labels().key("color").eq("Dark Red");                     // exact term on a keyword
// ANCHOR_END: one_key
}

fn preferred() {
// ANCHOR: prefer
Product::name().matches("scarpe").prefer("it", 3.0).prefer("en", 1.0);
Product::name().match_phrase("scarpe rosse").prefer("it", 1.0).only_preferred();
// ANCHOR_END: prefer
}

fn views() {
// ANCHOR: views
Product::name().keyword().eq("Red Shoes");          // TextMap → exact, any key
Product::labels().keyword_lowercase().eq("sale");   // KeywordMap → case-insensitive, any key
Product::labels().text().matches("sale");           // KeywordMap → analyzed, any key
// ANCHOR_END: views
}

fn contains() {
// ANCHOR: contains
Product::query().query(Product::name().contains("excav"));  // "Excavator", in any key
// ANCHOR_END: contains
}
}

// ANCHOR: translation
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

// ANCHOR: plugin
#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "products")]
struct Product {
    sku: String,
    title: HashMap<String, Option<String>>,          // map<text>    → TextMap
    codes: Option<HashMap<String, Option<String>>>,  // map<keyword> → KeywordMap (nullable)
    prices: Option<HashMap<String, Option<f64>>>,    // map<double>  → NumberMap
}
// ANCHOR_END: plugin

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
