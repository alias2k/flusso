//! Every parameter against a real Postgres, beside sqlx's binding of the same
//! value. Requires Docker.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::postgres::{PgArguments, PgPoolOptions};
use sqlx::{Postgres, Row as _};
use testcontainers_modules::testcontainers::runners::AsyncRunner;

use super::*;
use crate::source_health::{Purpose, SourceHealth};
use crate::sql::{Pool, PoolOptions, Session, get};

type SqlxQuery<'q> = sqlx::query::Query<'q, Postgres, PgArguments>;

/// The settings sqlx's startup sent, which the layer's builder session sets.
const SQLX_SESSION: &str = "SET DateStyle = 'ISO, MDY'; SET TimeZone = 'UTC'; \
                            SET extra_float_digits = 2; SET bytea_output = 'hex'";

/// How sqlx bound a scalar parameter: a copy of the binding the builder used
/// while it ran on sqlx.
// TODO(#614): delete with sqlx, the proof then being the unit tests' bytes;
// it stays while sqlx is a dependency.
fn sqlx_bind<'q>(query: SqlxQuery<'q>, value: &GenericValue) -> SqlxQuery<'q> {
    match value {
        GenericValue::Bool(b) => query.bind(*b),
        GenericValue::SmallInt(i) => query.bind(*i),
        GenericValue::Int(i) => query.bind(*i),
        GenericValue::BigInt(i) => query.bind(*i),
        GenericValue::Float(f) => query.bind(*f),
        GenericValue::Double(f) => query.bind(*f),
        GenericValue::Decimal(d) => query.bind(*d),
        GenericValue::BigDecimal(d) => query.bind(d.as_str().to_owned()),
        GenericValue::String(s) => query.bind(s.clone()),
        GenericValue::Uuid(u) => query.bind(*u),
        GenericValue::Date(d) => query.bind(*d),
        GenericValue::Time(t) => query.bind(*t),
        GenericValue::Timestamp(ts) => query.bind(*ts),
        GenericValue::TimestampTz(ts) => query.bind(*ts),
        GenericValue::Bytes(bytes) => query.bind(bytes.clone()),
        GenericValue::Array(items) => sqlx_bind_array(query, items),
        GenericValue::Null | GenericValue::Map(_) => unreachable!("never bound"),
    }
}

/// How sqlx bound an array parameter of one kind.
fn sqlx_bind_array<'q>(query: SqlxQuery<'q>, items: &[GenericValue]) -> SqlxQuery<'q> {
    macro_rules! all {
        ($($variant:ident => $take:expr),* $(,)?) => {
            match items.first().unwrap() {
                $(GenericValue::$variant(_) => query.bind(
                    items
                        .iter()
                        .map(|item| match item {
                            GenericValue::$variant(v) => $take(v),
                            _ => unreachable!("one kind"),
                        })
                        .collect::<Vec<_>>(),
                ),)*
                GenericValue::String(_) | GenericValue::BigDecimal(_) => query.bind(
                    items
                        .iter()
                        .map(|item| match item {
                            GenericValue::String(s) => s.clone(),
                            GenericValue::BigDecimal(d) => d.as_str().to_owned(),
                            _ => unreachable!("one kind"),
                        })
                        .collect::<Vec<_>>(),
                ),
                _ => unreachable!("never bound"),
            }
        };
    }
    all!(
        Bool => |v: &bool| *v,
        SmallInt => |v: &i16| *v,
        Int => |v: &i32| *v,
        BigInt => |v: &i64| *v,
        Float => |v: &f32| *v,
        Double => |v: &f64| *v,
        Decimal => |v: &Decimal| *v,
        Uuid => |v: &Uuid| *v,
        Date => |v: &NaiveDate| *v,
        Time => |v: &NaiveTime| *v,
        Timestamp => |v: &NaiveDateTime| *v,
        TimestampTz => |v: &DateTime<Utc>| *v,
        Bytes => |v: &Vec<u8>| v.clone(),
    )
}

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
    let sqlx_pool = PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|connection, _| {
            Box::pin(async move {
                sqlx::Executor::execute(&mut *connection, sqlx::raw_sql(SQLX_SESSION)).await?;
                Ok(())
            })
        })
        .connect(&url)
        .await
        .unwrap();

    for value in corpus() {
        let sql = as_text(&value);
        let bound = params(std::slice::from_ref(&value)).unwrap();
        let row = pool
            .query_one(Purpose::Other("a test"), &sql, &binds(&bound))
            .await
            .unwrap_or_else(|error| panic!("{value:?}: {error}"));
        let ours: Option<String> = get(&row, 0).unwrap();

        let theirs: Option<String> = sqlx_bind(sqlx::query(sqlx::AssertSqlSafe(sql)), &value)
            .fetch_one(&sqlx_pool)
            .await
            .unwrap_or_else(|error| panic!("sqlx, {value:?}: {error}"))
            .get(0);

        assert_eq!(ours, theirs, "{value:?}");
    }
}
