//! Every parameter against a real Postgres, beside the text sqlx 0.9.1's
//! binding of the same value read back. Requires Docker.
//!
//! sqlx's texts are a recording, `sqlx_texts.jsonl`, made with sqlx 0.9.1 at
//! `52e23ecde` on Postgres 14, 16 and 18 (all three identical): one JSON
//! value per corpus value, in corpus order. `null` is a SQL null, a string is
//! the text, and `{"sha256", "bytes"}` stands for a text past 1 KiB. sqlx is
//! gone, so a value added to [`corpus`] can't be recorded: it goes into the
//! unit tests' bytes instead.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sha2::Digest as _;
use testcontainers_modules::testcontainers::runners::AsyncRunner;

use super::*;
use crate::source_health::{Purpose, SourceHealth};
use crate::sql::{Pool, PoolOptions, Session, get};

/// What sqlx read back for each corpus value, one JSON value per line.
const SQLX_TEXTS: &str = include_str!("sqlx_texts.jsonl");

/// The values a key or a filter operand takes, at every edge the key
/// differential reads: infinite and BC dates, years past 9999, signed zeros,
/// `NaN`, a scale, a large `bytea`, text past ASCII; and an array of each.
fn corpus() -> Vec<GenericValue> {
    let far = NaiveDate::from_ymd_opt(10_000, 1, 1).unwrap();
    let bc = NaiveDate::from_ymd_opt(-43, 3, 15).unwrap();
    let mut values = every_kind()
        .into_iter()
        .map(|(value, _, _)| value)
        .collect::<Vec<_>>();
    values.extend([
        GenericValue::String("infinity".to_owned()),
        GenericValue::String("-infinity".to_owned()),
        GenericValue::String("NaN".to_owned()),
        GenericValue::String(String::new()),
        GenericValue::String("k\u{1F600}\u{0301}".to_owned()),
        GenericValue::Date(bc),
        GenericValue::Date(far),
        GenericValue::Timestamp(far.and_hms_micro_opt(23, 59, 59, 999_999).unwrap()),
        GenericValue::TimestampTz(bc.and_hms_opt(1, 2, 3).unwrap().and_utc()),
        GenericValue::TimestampTz(far.and_hms_opt(0, 0, 0).unwrap().and_utc()),
        GenericValue::Time(NaiveTime::from_hms_micro_opt(23, 59, 59, 999_999).unwrap()),
        GenericValue::Float(-0.0),
        GenericValue::Float(f32::NAN),
        GenericValue::Float(f32::MIN_POSITIVE),
        GenericValue::Double(-0.0),
        GenericValue::Double(f64::NAN),
        GenericValue::Double(f64::INFINITY),
        GenericValue::Double(0.1 + 0.2),
        GenericValue::Decimal(Decimal::from_str("-0.000000000000000000000000001").unwrap()),
        GenericValue::Decimal(Decimal::MAX),
        GenericValue::SmallInt(i16::MIN),
        GenericValue::Int(i32::MIN),
        GenericValue::BigInt(i64::MAX),
        GenericValue::Bytes(Vec::new()),
        GenericValue::Bytes((0..=255_u8).cycle().take(1 << 20).collect()),
    ]);
    let arrays: Vec<GenericValue> = values
        .iter()
        .map(|value| GenericValue::Array(vec![value.clone(), value.clone()]))
        .collect();
    values.extend(arrays);
    values
}

/// `SELECT $1::<type>::text` for `value`'s declared type.
fn as_text(value: &GenericValue) -> String {
    let ty = param(value).unwrap().ty;
    let spelled = match ty.kind() {
        Kind::Array(member) => format!("{}[]", member.name()),
        _ => ty.name().to_owned(),
    };
    format!("SELECT $1::{spelled}::text")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "requires docker"]
async fn every_parameter_reaches_postgres_as_sqlx_sent_it() {
    let container = test_postgres::image().start().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@127.0.0.1:{port}/postgres?sslmode=disable");
    let pool = Pool::connect(
        &url,
        PoolOptions::new(1, Session::Builder),
        SourceHealth::default(),
    )
    .await
    .unwrap();
    let corpus = corpus();
    let recorded: Vec<serde_json::Value> = SQLX_TEXTS
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(corpus.len(), recorded.len(), "one recorded text per value");

    for (value, theirs) in corpus.iter().zip(&recorded) {
        let sql = as_text(value);
        let bound = params(std::slice::from_ref(value)).unwrap();
        let row = pool
            .query_one(Purpose::Other("a test"), &sql, &binds(&bound))
            .await
            .unwrap_or_else(|error| panic!("{value:?}: {error}"));
        let ours: Option<String> = get(&row, 0).unwrap();

        assert_eq!(recorded_form(ours.as_deref()), *theirs, "{value:?}");
    }
}

/// `text` as the recording holds it.
fn recorded_form(text: Option<&str>) -> serde_json::Value {
    match text {
        None => serde_json::Value::Null,
        Some(text) if text.len() <= 1024 => serde_json::Value::String(text.to_owned()),
        Some(text) => {
            let digest = sha2::Sha256::digest(text.as_bytes());
            let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
            serde_json::json!({"sha256": hex, "bytes": text.len()})
        }
    }
}
