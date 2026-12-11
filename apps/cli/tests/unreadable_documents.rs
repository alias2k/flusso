//! A row holding JSON flusso can't read, through the real `flusso run` over
//! Postgres and OpenSearch: JSON nested past the 127 levels flusso reads. Its
//! index's `on_error` decides it, on backfill and on a live change, and no
//! other document waits under `skip`.
//!
//! Requires Docker. Ignored by default; run with:
//!
//! ```text
//! cargo nextest run -p flusso-cli --run-ignored all -E 'binary(unreadable_documents)'
//! ```

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used, unused_crate_dependencies)]

mod common;
#[path = "common/live.rs"]
mod live;

use std::time::Duration;

use serde_json::Value;

use live::{Flusso, Project};

const DEEP: &str = "(repeat('[', 200) || repeat(']', 200))::jsonb";
const LIMIT: Duration = Duration::from_secs(90);

/// A deployment of two indexes: `t` under `skip` and `u` under `stop`.
fn project(pg_url: &str, os_url: &str) -> Project {
    let project = Project::new("unreadable", pg_url, os_url, "");
    for table in ["t", "u"] {
        std::fs::write(
            project.dir.join(format!("{table}.schema.yml")),
            format!(
                "version: 1\ntable: {table}\nprimary_key: id\nfields:\n\
                 \x20 - keyword: name\n    required: false\n\
                 \x20 - json: doc\n    required: false\n    indexed: false\n"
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

/// The `name` of every document `index` serves, by id.
async fn names(os_url: &str, index: &str) -> Vec<(String, String)> {
    let http = reqwest::Client::new();
    let _ = http.post(format!("{os_url}/{index}/_refresh")).send().await;
    let Ok(response) = http
        .get(format!("{os_url}/{index}/_search?size=100"))
        .send()
        .await
    else {
        return Vec::new();
    };
    let body: Value = response.json().await.unwrap_or_default();
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let mut found: Vec<(String, String)> = body["hits"]["hits"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hit| (text(&hit["_id"]), text(&hit["_source"]["name"])))
        .collect();
    found.sort();
    found
}

async fn until_names(flusso: &mut Flusso, os_url: &str, index: &str, want: &[(&str, &str)]) {
    let deadline = std::time::Instant::now() + LIMIT;
    loop {
        let got = names(os_url, index).await;
        let same = got
            .iter()
            .map(|(id, name)| (id.as_str(), name.as_str()))
            .eq(want.iter().copied());
        if same {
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

/// Wait until `/status` says `index` last failed on document `id`, at `field`.
async fn until_failed(flusso: &mut Flusso, index: &str, id: &str, field: &str) {
    flusso
        .until_status(&format!("{index}: {id} failed"), LIMIT, |status| {
            let last = &status["script_failures"][index]["last"];
            last["id"] == id && last["field"] == field
        })
        .await;
}

// Regression: #600.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires docker"]
async fn a_document_flusso_cannot_read_is_decided_by_on_error() {
    let (_pg, pg_url) = live::postgres(&[]).await;
    let (_os, os_url) = common::start_opensearch().await;
    let pool = live::pool(&pg_url).await;
    for statement in [
        "CREATE TABLE u (id int PRIMARY KEY, name text)".to_owned(),
        "ALTER TABLE t ADD doc jsonb".to_owned(),
        "ALTER TABLE u ADD doc jsonb".to_owned(),
        format!("INSERT INTO t VALUES (1, 'a', NULL), (2, 'deep', {DEEP}), (3, 'c', NULL)"),
        format!("INSERT INTO u VALUES (1, 'a', NULL), (2, 'deep', {DEEP})"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&pool)
            .await
            .unwrap();
    }
    let project = project(&pg_url, &os_url);

    let mut flusso = Flusso::start(&project, &[]).await;

    // Backfill: `skip` leaves out the one row, `stop` waits for its one.
    until_names(&mut flusso, &os_url, "t", &[("1", "a"), ("3", "c")]).await;
    until_failed(&mut flusso, "u", "2", "doc").await;
    assert_eq!(names(&os_url, "u").await, []);
    live::commit(&pool, "UPDATE u SET doc = NULL WHERE id = 2").await;
    until_names(&mut flusso, &os_url, "u", &[("1", "a"), ("2", "deep")]).await;

    // Live under `skip`: alone, over an indexed version, and beside good rows.
    live::commit(&pool, &format!("INSERT INTO t VALUES (5, 'deep', {DEEP})")).await;
    until_failed(&mut flusso, "t", "5", "doc").await;
    live::commit(
        &pool,
        &format!("UPDATE t SET name = 'changed', doc = {DEEP} WHERE id = 1"),
    )
    .await;
    until_failed(&mut flusso, "t", "1", "doc").await;
    let position = live::commit(
        &pool,
        &format!("INSERT INTO t VALUES (6, 'f', NULL), (7, 'deep', {DEEP}), (8, 'h', NULL)"),
    )
    .await;
    until_names(
        &mut flusso,
        &os_url,
        "t",
        &[("1", "a"), ("3", "c"), ("6", "f"), ("8", "h")],
    )
    .await;
    let (code, body) = flusso.wait(&position, "applied").await;
    assert_eq!(code, 200, "a skipped document holds nothing back: {body}");

    // Live under `stop`: the batch waits, the other index goes on.
    live::commit(
        &pool,
        &format!("INSERT INTO u VALUES (3, 'c', NULL), (4, 'deep', {DEEP})"),
    )
    .await;
    until_failed(&mut flusso, "u", "4", "doc").await;
    live::commit(&pool, "INSERT INTO t VALUES (9, 'i')").await;
    until_names(
        &mut flusso,
        &os_url,
        "t",
        &[("1", "a"), ("3", "c"), ("6", "f"), ("8", "h"), ("9", "i")],
    )
    .await;
    assert_eq!(
        names(&os_url, "u").await.len(),
        2,
        "nothing of the stopped batch is written"
    );
    let stopped = flusso.stderr();
    assert!(
        stopped.contains("document `4` in index `u` could not be built: `doc`:"),
        "{stopped}"
    );
    live::commit(&pool, "UPDATE u SET doc = NULL WHERE id = 4").await;
    until_names(
        &mut flusso,
        &os_url,
        "u",
        &[("1", "a"), ("2", "deep"), ("3", "c"), ("4", "deep")],
    )
    .await;
}
