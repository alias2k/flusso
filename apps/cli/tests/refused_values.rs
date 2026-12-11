//! Rows whose values used to make Postgres refuse the document query, through
//! the real `flusso run` over Postgres and OpenSearch: an integer overflow in
//! an aggregate, which is indexed as its true value, and a string an array
//! column's `transforms` can't take, which its index's `on_error` decides.
//! On backfill and on live changes, beside rows that build.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-cli --run-ignored all -E 'binary(refused_values)'
//! ```

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, unused_crate_dependencies)]

mod common;
#[path = "common/live.rs"]
mod live;

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::{Value, json};

use live::{Flusso, Project};

const LIMIT: Duration = Duration::from_secs(90);
const BAD: &str = r#"["A", "\u0000"]"#;

/// Two indexes, each over its own table: `t` under `skip`, `u` under `stop`.
fn project(pg_url: &str, os_url: &str) -> Project {
    let project = Project::new("refused", pg_url, os_url, "");
    for table in ["t", "u"] {
        std::fs::write(
            project.dir.join(format!("{table}.schema.yml")),
            format!(
                "version: 1\ntable: {table}\nprimary_key: id\nfields:\n\
                 \x20 - keyword: tags\n    array: true\n    required: false\n\
                 \x20   transforms: [lowercase]\n\
                 \x20 - sum: worth\n    table: {table}_lines\n    foreign_key: owner\n\
                 \x20   column: quantity * price\n    value_type: long\n"
            ),
        )
        .unwrap();
    }
    let config = project.dir.join("flusso.toml");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(
        "on_error = \"skip\"\n\n[[index]]\nname = \"u\"\nschema = \"u.schema.yml\"\n\
         enabled = true\non_error = \"stop\"\n\n[backoff]\ninitial_ms = 200\nmax_ms = 500\n",
    );
    std::fs::write(config, text).unwrap();
    project
}

/// The source of every document `index` serves, by id.
async fn documents(os_url: &str, index: &str) -> BTreeMap<String, Value> {
    let http = reqwest::Client::new();
    let _ = http.post(format!("{os_url}/{index}/_refresh")).send().await;
    let Ok(response) = http
        .get(format!("{os_url}/{index}/_search?size=100"))
        .send()
        .await
    else {
        return BTreeMap::new();
    };
    let body: Value = response.json().await.unwrap_or_default();
    body["hits"]["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hit| {
            let id = hit["_id"].as_str().unwrap_or_default().to_owned();
            (id, hit["_source"].clone())
        })
        .collect()
}

async fn until(flusso: &mut Flusso, os_url: &str, index: &str, want: &[(&str, Value)]) {
    let want: BTreeMap<String, Value> = want
        .iter()
        .map(|(id, source)| ((*id).to_owned(), source.clone()))
        .collect();
    let deadline = std::time::Instant::now() + LIMIT;
    loop {
        let got = documents(os_url, index).await;
        if got == want {
            return;
        }
        assert!(
            flusso.running() && std::time::Instant::now() < deadline,
            "{index}: want {want:?}, got {got:?}\n{}",
            flusso.stderr()
        );
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn until_failed(flusso: &mut Flusso, index: &str, id: &str) {
    flusso
        .until_status(&format!("{index}: {id} failed"), LIMIT, |status| {
            let last = &status["script_failures"][index]["last"];
            last["id"] == id && last["field"] == "tags"
        })
        .await;
}

fn document(tags: &[&str], worth: i64) -> Value {
    json!({ "tags": tags, "worth": worth })
}

// Regression: #606.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_row_postgres_refused_to_build_stalls_no_index() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let pool = live::pool(&pg_url).await;
    let mut statements = vec!["CREATE TABLE u (id int PRIMARY KEY, name text)".to_owned()];
    for table in ["t", "u"] {
        statements.extend([
            format!("ALTER TABLE {table} ADD tags json"),
            format!(
                "CREATE TABLE {table}_lines \
                 (id int PRIMARY KEY, owner int, quantity int, price int)"
            ),
            format!(
                "INSERT INTO {table} (id, tags) VALUES (1, '[\"A\"]'), (2, '{BAD}'), (3, '[]')"
            ),
            format!("INSERT INTO {table}_lines VALUES (1, 1, 2, 3), (3, 3, 2000000000, 3)"),
        ]);
    }
    for statement in statements {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&pool)
            .await
            .unwrap();
    }
    let project = project(&pg_url, &os_url);

    let mut flusso = Flusso::start(&project, &[]).await;

    // Backfill: the overflow is indexed; the bad array is left out under
    // `skip` and waited for under `stop`.
    let seeded = [
        ("1", document(&["a"], 6)),
        ("3", document(&[], 6_000_000_000)),
    ];
    until(&mut flusso, &os_url, "t", &seeded).await;
    until_failed(&mut flusso, "u", "2").await;
    live::commit(&pool, "UPDATE u SET tags = '[\"B\"]' WHERE id = 2").await;
    let mut stopped = seeded.to_vec();
    stopped.push(("2", json!({ "tags": ["b"], "worth": null })));
    until(&mut flusso, &os_url, "u", &stopped).await;

    // Live: a row that now overflows, beside one that now fails.
    live::commit(
        &pool,
        &format!(
            "WITH one AS (UPDATE t_lines SET quantity = 2147483647, price = 2 WHERE id = 1), \
             two AS (UPDATE t SET tags = '{BAD}' WHERE id = 3) \
             INSERT INTO t (id, tags) VALUES (4, '[\"D\"]')"
        ),
    )
    .await;
    until_failed(&mut flusso, "t", "3").await;
    until(
        &mut flusso,
        &os_url,
        "t",
        &[
            ("1", document(&["a"], 4_294_967_294)),
            ("3", document(&[], 6_000_000_000)),
            ("4", json!({ "tags": ["d"], "worth": null })),
        ],
    )
    .await;

    // Live under `stop`: the overflow lands, the bad array waits for its fix.
    live::commit(
        &pool,
        "UPDATE u_lines SET quantity = 2147483647 WHERE id = 1",
    )
    .await;
    stopped[0].1 = document(&["a"], 6_442_450_941);
    until(&mut flusso, &os_url, "u", &stopped).await;
    live::commit(&pool, &format!("UPDATE u SET tags = '{BAD}' WHERE id = 1")).await;
    until_failed(&mut flusso, "u", "1").await;
    live::commit(&pool, "UPDATE u SET tags = '[\"Z\"]' WHERE id = 1").await;
    stopped[0].1 = document(&["z"], 6_442_450_941);
    until(&mut flusso, &os_url, "u", &stopped).await;
}
