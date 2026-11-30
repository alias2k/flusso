//! `docs/src/query/document-structs.md`.

mod structs {
use flusso_query::Decimal;
use flusso_query::chrono;

// ANCHOR: structs
use flusso_query::{FlussoFragment, FlussoRoot};

#[derive(Debug, Clone, serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
pub struct User {
    pub id: i32,                                // primary key → never null
    pub email: String,                          // keyword, required
    #[serde(rename = "fullName")]
    pub full_name: Option<String>,              // text, not required → nullable
    pub account: Account,                       // object → always present
    pub orders: Vec<Order>,                     // has_many → nested, never null
    #[serde(rename = "orderCount")]
    pub order_count: i64,                       // count → long, never null
    #[serde(rename = "lifetimeValue")]
    pub lifetime_value: Option<f64>,            // sum → nullable
}

#[derive(Debug, Clone, serde::Deserialize, FlussoFragment)]
pub struct Account {
    pub tier: String,
    pub country: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, serde::Deserialize, FlussoFragment)]
pub struct Order {
    pub status: String,
    pub total: Decimal,
    pub items: Vec<Item>,                       // a deeper has_many
}

#[derive(Debug, Clone, serde::Deserialize, FlussoFragment)]
pub struct Item {
    #[serde(rename = "productId")]
    pub product_id: i32,
    pub quantity: i32,
}
// ANCHOR_END: structs
}

mod stored {
use flusso_query::chrono::{DateTime, Utc};
use flusso_query::{FlussoFragment, FlussoRoot};

#[derive(serde::Deserialize, FlussoFragment)]
pub struct PriceChange {
    pub price: f64,
    #[serde(rename = "changedAt")]
    pub changed_at: DateTime<Utc>,
}

// ANCHOR: stored
#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "products")]
pub struct Product {
    pub sku: String,
    #[serde(rename = "priceHistory")]
    pub price_history: Vec<PriceChange>,   // indexed: false → read, never queried
}
// ANCHOR_END: stored
}

mod arrays {
#![allow(unused_must_use)]
use flusso_query::{FlussoRoot, FlussoValue};

#[derive(serde::Serialize, serde::Deserialize, FlussoValue)]
#[serde(rename_all = "lowercase")]
#[flusso(keyword)]
pub enum Tag { Urgent, Fragile }

fn arrays() {
// ANCHOR: arrays
#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "orders")]
pub struct Order {
    pub tags: Option<Vec<Tag>>,    // enum: tags, array: true
}

Order::tags().any_of([Tag::Urgent]);
// ANCHOR_END: arrays
}
}
