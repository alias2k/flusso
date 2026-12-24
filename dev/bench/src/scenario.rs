//! The two scenarios: their store, deterministic seed, and change mix.
//!
//! A scenario owns a directory under `scenarios/` holding the `flusso.toml`
//! the child runs with; the schema and seed SQL are embedded here. Every
//! change the writer issues is a self-contained SQL string (values inlined —
//! they come from a seeded generator, never from outside), optionally carrying
//! a [`Probe`] when it stamped a root row the latency phase can time.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};

use rand::RngExt;
use rand::rngs::StdRng;

use crate::scale::Scale;

/// Which scenario to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ScenarioName {
    /// The dev store's three indexes: the everyday, mid-complexity shape.
    Reference,
    /// One worst-case `users` document: every assembly feature at once.
    Complex,
    /// `reference`, its writers committing behind an emulated synchronous
    /// standby: every change is in the WAL before it is visible (issue #343).
    #[serde(rename = "sync-standby")]
    SyncStandby,
}

impl ScenarioName {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Reference => "reference",
            Self::Complex => "complex",
            Self::SyncStandby => "sync-standby",
        }
    }

    /// The scenario whose store, seed, config and change mix this one runs.
    pub(crate) fn store(self) -> Self {
        match self {
            Self::SyncStandby => Self::Reference,
            other => other,
        }
    }
}

/// A root-row write the latency phase can time: the document `id` in `index`
/// carries `updatedAt == stamp` once this change is visible.
#[derive(Debug, Clone)]
pub(crate) struct Probe {
    pub(crate) index: &'static str,
    pub(crate) id: i64,
    pub(crate) stamp: String,
}

/// The root table of one index, as the trickle mode writes to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Root {
    pub(crate) index: &'static str,
    pub(crate) table: &'static str,
    /// Rows `1..=rows` exist and are documents of the index.
    pub(crate) rows: i64,
}

impl Root {
    /// The `nth` single-row change to this root: it moves `updated_at`, a
    /// column only the root's own index reads, so one commit is one document
    /// in one index. Successive changes go to successive rows.
    pub(crate) fn change(&self, nth: u64) -> String {
        let rows = u64::try_from(self.rows).unwrap_or(1).max(1);
        format!(
            "UPDATE {} SET updated_at = clock_timestamp() WHERE id = {}",
            self.table,
            nth % rows + 1
        )
    }
}

/// One change to commit.
#[derive(Debug)]
pub(crate) struct Change {
    pub(crate) sql: String,
    pub(crate) probe: Option<Probe>,
}

/// Fresh ids for inserts, shared by every writer.
#[derive(Debug)]
pub(crate) struct IdCounters {
    next_order: AtomicI64,
    next_item: AtomicI64,
    next_review: AtomicI64,
}

impl IdCounters {
    fn take(counter: &AtomicI64, n: i64) -> i64 {
        counter.fetch_add(n, Ordering::Relaxed)
    }
}

#[derive(Debug)]
pub(crate) struct Scenario {
    pub(crate) name: ScenarioName,
    pub(crate) dir: PathBuf,
    schema_sql: &'static str,
    seed_template: &'static str,
}

impl Scenario {
    pub(crate) fn new(name: ScenarioName) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("scenarios")
            .join(name.store().as_str());
        match name {
            ScenarioName::Reference | ScenarioName::SyncStandby => Self {
                name,
                dir,
                schema_sql: include_str!("../../postgres/init/01_schema.sql"),
                seed_template: include_str!("../scenarios/reference/seed.sql"),
            },
            ScenarioName::Complex => Self {
                name,
                dir,
                schema_sql: include_str!("../scenarios/complex/schema.sql"),
                seed_template: include_str!("../scenarios/complex/seed.sql"),
            },
        }
    }

    pub(crate) fn config_path(&self) -> PathBuf {
        self.dir.join("flusso.toml")
    }

    /// The scenario's config with each `KEY=TOML` of `sink_set` added to its
    /// `[sinks.primary]` table and every schema path made absolute, so the
    /// result loads from any folder.
    pub(crate) fn config_with(&self, sink_set: &[String]) -> anyhow::Result<String> {
        const SINK: &str = "[sinks.primary]";
        const SCHEMA: &str = "schema = \"";
        let text = std::fs::read_to_string(self.config_path())?;
        anyhow::ensure!(
            text.lines().any(|line| line.trim() == SINK),
            "{} has no {SINK} table",
            self.config_path().display()
        );
        let mut out = String::new();
        for line in text.lines() {
            match line
                .strip_prefix(SCHEMA)
                .and_then(|rest| rest.strip_suffix('"'))
            {
                Some(relative) => {
                    let path = self.dir.join(relative);
                    out.push_str(&format!("{SCHEMA}{}\"\n", path.display()));
                }
                None => {
                    out.push_str(line);
                    out.push('\n');
                }
            }
            if line.trim() == SINK {
                for entry in sink_set {
                    let (key, value) = entry
                        .split_once('=')
                        .ok_or_else(|| anyhow::anyhow!("--sink-set takes KEY=TOML, got {entry}"))?;
                    out.push_str(&format!("{} = {}\n", key.trim(), value.trim()));
                }
            }
        }
        Ok(out)
    }

    pub(crate) fn schema_sql(&self) -> &'static str {
        self.schema_sql
    }

    pub(crate) fn seed_sql(&self, scale: &Scale) -> String {
        self.seed_template
            .replace("{users}", &scale.users.to_string())
            .replace("{products}", &scale.products.to_string())
            .replace("{orders}", &scale.orders.to_string())
            .replace("{items_per_order}", &scale.items_per_order.to_string())
            .replace(
                "{reviews_per_product}",
                &scale.reviews_per_product.to_string(),
            )
            .replace("{orders_per_user}", &scale.orders_per_user.to_string())
            .replace("{tags}", &scale.tags.to_string())
            .replace("{tags_per_user}", &scale.tags_per_user.to_string())
    }

    /// Documents the backfill seeds, across every index.
    pub(crate) fn root_documents(&self, scale: &Scale) -> u64 {
        match self.name {
            ScenarioName::Reference | ScenarioName::SyncStandby => {
                (scale.users + scale.products + scale.orders) as u64
            }
            ScenarioName::Complex => scale.users as u64,
        }
    }

    pub(crate) fn id_counters(&self, scale: &Scale) -> IdCounters {
        IdCounters {
            next_order: AtomicI64::new(scale.orders + 1),
            next_item: AtomicI64::new(scale.orders * scale.items_per_order + 1),
            next_review: AtomicI64::new(scale.products * scale.reviews_per_product + 1),
        }
    }

    /// The root table of each index, in the order the config declares them.
    pub(crate) fn roots(&self, scale: &Scale) -> Vec<Root> {
        let users = |rows| Root {
            index: "users",
            table: "users",
            rows,
        };
        match self.name {
            ScenarioName::Reference | ScenarioName::SyncStandby => vec![
                users(stable_users(scale)),
                Root {
                    index: "products",
                    table: "products",
                    rows: scale.products,
                },
                Root {
                    index: "orders",
                    table: "orders",
                    rows: scale.orders,
                },
            ],
            ScenarioName::Complex => vec![users(scale.users)],
        }
    }

    /// The next change in the scenario's mix.
    pub(crate) fn change(&self, rng: &mut StdRng, scale: &Scale, ids: &IdCounters) -> Change {
        match self.name {
            ScenarioName::Reference | ScenarioName::SyncStandby => {
                reference_change(rng, scale, ids)
            }
            ScenarioName::Complex => complex_change(rng, scale),
        }
    }
}

/// Now, at millisecond precision, as both the SQL literal and the value the
/// document will carry — OpenSearch dates are millisecond-precise, so a finer
/// stamp would never match its own document.
fn stamp() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

fn pick(rng: &mut StdRng, upper: i64) -> i64 {
    rng.random_range(1..=upper.max(1))
}

/// Users below this id are never soft-deleted, so a probe on one of them can
/// always become visible; the top slice is where the soft-delete toggles churn.
fn stable_users(scale: &Scale) -> i64 {
    (scale.users * 95 / 100).max(1)
}

/// 70% root updates (users 40 / products 20 / orders 40), 20% related-table
/// updates, 10% inserts and deletes. Only root updates carry a probe, and only
/// on users outside the soft-delete churn slice.
fn reference_change(rng: &mut StdRng, scale: &Scale, ids: &IdCounters) -> Change {
    let roll = rng.random_range(0..100);
    if roll < 70 {
        let stamp = stamp();
        let which = rng.random_range(0..100);
        if which < 40 {
            let id = pick(rng, stable_users(scale));
            let tier = ["free", "pro", "enterprise"]
                .get(rng.random_range(0..3usize))
                .copied()
                .unwrap_or("pro");
            Change {
                sql: format!(
                    "UPDATE users SET tier = '{tier}', updated_at = '{stamp}'::timestamptz WHERE id = {id}"
                ),
                probe: Some(Probe {
                    index: "users",
                    id,
                    stamp,
                }),
            }
        } else if which < 60 {
            let id = pick(rng, scale.products);
            let price = 10 + rng.random_range(0..990);
            let in_stock = rng.random_range(0..10) != 0;
            Change {
                sql: format!(
                    "UPDATE products SET price = {price}.99, in_stock = {in_stock}, updated_at = '{stamp}'::timestamptz WHERE id = {id}"
                ),
                probe: Some(Probe {
                    index: "products",
                    id,
                    stamp,
                }),
            }
        } else {
            let id = pick(rng, scale.orders);
            let status = ["pending", "paid", "shipped", "delivered"]
                .get(rng.random_range(0..4usize))
                .copied()
                .unwrap_or("paid");
            Change {
                sql: format!(
                    "UPDATE orders SET status = '{status}', updated_at = '{stamp}'::timestamptz WHERE id = {id}"
                ),
                probe: Some(Probe {
                    index: "orders",
                    id,
                    stamp,
                }),
            }
        }
    } else if roll < 90 {
        let which = rng.random_range(0..100);
        let sql = if which < 40 {
            let id = pick(rng, scale.orders * scale.items_per_order);
            let qty = rng.random_range(1..=5);
            format!("UPDATE order_items SET quantity = {qty} WHERE id = {id}")
        } else if which < 65 {
            let id = pick(rng, scale.products * scale.reviews_per_product);
            let rating = rng.random_range(1..=5);
            format!("UPDATE reviews SET rating = {rating} WHERE id = {id}")
        } else if which < 85 {
            let id = pick(rng, scale.users * 2);
            let n = rng.random_range(0..1000);
            format!("UPDATE addresses SET city = 'City {n}' WHERE id = {id}")
        } else {
            let id = pick(rng, scale.users);
            let n = rng.random_range(0..1000);
            format!("UPDATE profiles SET bio = 'Bio revision {n}' WHERE user_id = {id}")
        };
        Change { sql, probe: None }
    } else {
        let which = rng.random_range(0..100);
        let sql = if which < 40 {
            let user = pick(rng, scale.users);
            let order = IdCounters::take(&ids.next_order, 1);
            let item = IdCounters::take(&ids.next_item, 2);
            let p1 = pick(rng, scale.products);
            let p2 = pick(rng, scale.products);
            format!(
                "INSERT INTO orders (id, user_id, status, total, placed_at) VALUES ({order}, {user}, 'pending', 0, now()); \
                 INSERT INTO order_items (id, order_id, product_id, quantity, unit_price) VALUES \
                   ({item}, {order}, {p1}, 1, 19.99), ({}, {order}, {p2}, 2, 9.50); \
                 UPDATE orders SET total = 38.99 WHERE id = {order}",
                item + 1
            )
        } else if which < 65 {
            let review = IdCounters::take(&ids.next_review, 1);
            let product = pick(rng, scale.products);
            let user = pick(rng, scale.users);
            let rating = rng.random_range(1..=5);
            format!(
                "INSERT INTO reviews (id, product_id, user_id, rating, body) VALUES ({review}, {product}, {user}, {rating}, 'benchmark review')"
            )
        } else if which < 80 {
            let id = pick(rng, scale.products * scale.reviews_per_product);
            format!("DELETE FROM reviews WHERE id = {id}")
        } else {
            let id = rng.random_range(stable_users(scale) + 1..=scale.users.max(2));
            format!("UPDATE users SET deleted = NOT deleted, updated_at = now() WHERE id = {id}")
        };
        Change { sql, probe: None }
    }
}

/// 40% `order_items` updates (the multi-hop resolve), 30% `orders`, 20% `users`
/// (the only probed change), 10% junction inserts and deletes.
fn complex_change(rng: &mut StdRng, scale: &Scale) -> Change {
    let roll = rng.random_range(0..100);
    let user = pick(rng, scale.users);
    let order = user * 1000 + rng.random_range(0..scale.orders_per_user.max(1));
    if roll < 40 {
        let item = order * 100 + rng.random_range(0..scale.items_per_order.max(1));
        let qty = rng.random_range(1..=9);
        Change {
            sql: format!("UPDATE order_items SET qty = {qty} WHERE id = {item}"),
            probe: None,
        }
    } else if roll < 70 {
        let status = if rng.random_range(0..2) == 0 {
            "fulfilled"
        } else {
            "pending"
        };
        let total = rng.random_range(10..500);
        Change {
            sql: format!(
                "UPDATE orders SET status = '{status}', total = {total}.50 WHERE id = {order}"
            ),
            probe: None,
        }
    } else if roll < 90 {
        let stamp = stamp();
        let n = rng.random_range(0..1000);
        Change {
            sql: format!(
                "UPDATE users SET name = 'Customer {user} rev {n}', updated_at = '{stamp}'::timestamptz WHERE id = {user}"
            ),
            probe: Some(Probe {
                index: "users",
                id: user,
                stamp,
            }),
        }
    } else {
        let tag = pick(rng, scale.tags);
        let sql = if rng.random_range(0..2) == 0 {
            format!(
                "INSERT INTO user_tags (user_id, tag_id) VALUES ({user}, {tag}) ON CONFLICT DO NOTHING"
            )
        } else {
            format!("DELETE FROM user_tags WHERE user_id = {user} AND tag_id = {tag}")
        };
        Change { sql, probe: None }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod sink_option_tests {
    use super::*;

    #[test]
    fn a_sink_option_lands_in_the_sink_table_and_schemas_resolve_from_anywhere() {
        for name in [ScenarioName::Reference, ScenarioName::Complex] {
            let scenario = Scenario::new(name);
            let text = scenario
                .config_with(&["batch_size=2048".to_owned()])
                .unwrap();
            assert!(
                text.contains("[sinks.primary]\nbatch_size = 2048\n"),
                "{text}"
            );
            let schemas: Vec<&str> = text
                .lines()
                .filter_map(|line| line.strip_prefix("schema = \""))
                .map(|rest| rest.trim_end_matches('"'))
                .collect();
            assert!(!schemas.is_empty(), "{text}");
            for schema in schemas {
                assert!(Path::new(schema).is_file(), "{schema}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scale::ScaleName;

    #[test]
    fn a_root_change_is_one_row_and_successive_ones_take_successive_rows() {
        let root = Root {
            index: "orders",
            table: "orders",
            rows: 3,
        };
        let ids: Vec<String> = (0..4).map(|nth| root.change(nth)).collect();
        assert_eq!(
            ids,
            [
                "UPDATE orders SET updated_at = clock_timestamp() WHERE id = 1",
                "UPDATE orders SET updated_at = clock_timestamp() WHERE id = 2",
                "UPDATE orders SET updated_at = clock_timestamp() WHERE id = 3",
                "UPDATE orders SET updated_at = clock_timestamp() WHERE id = 1",
            ]
        );
    }

    #[test]
    fn every_index_of_a_scenario_has_its_root() {
        let roots = |name| {
            let scale = Scale::for_scenario(name, ScaleName::Ci);
            Scenario::new(name)
                .roots(&scale)
                .iter()
                .map(|root| (root.index, root.rows))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            roots(ScenarioName::Reference),
            [("users", 4_750), ("products", 1_000), ("orders", 25_000)],
            "users outside the slice whose soft-delete flag churns"
        );
        assert_eq!(roots(ScenarioName::Complex), [("users", 2_000)]);
    }
}
