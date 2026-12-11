//! Reading JSON that holds the keys `serde_json` sets apart for itself
//! (issue #601).
//!
//! `raw_value` is on in this build (a dev-dependency turns it on), so `Value`
//! claims an object whose first key is [`RAW`]. Whether [`NUMBER`] is claimed
//! too depends on `arbitrary_precision`. Either way each reads marked.

use std::collections::{BTreeMap, HashMap};

use futures::TryStreamExt;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::StoreItem;
use crate::query::Root;
use crate::{Client, FlussoMultiDocument, Nested, Search, SearchResponse};

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

const RAW: &str = "$serde_json::private::RawValue";
const NUMBER: &str = "$serde_json::private::Number";

/// What a document may hold under a private key: text that isn't JSON, text
/// that is, and everything that isn't text.
const VALUES: [&str; 8] = [
    r#""x""#,
    r#""[1,2]""#,
    r#""{\"a\":1}""#,
    r#""""#,
    "1",
    "null",
    r#"["x",1.5]"#,
    r#"{"a":"b"}"#,
];

/// Every object of one private key, as JSON text.
fn private_objects() -> Vec<(&'static str, &'static str, String)> {
    [RAW, NUMBER]
        .into_iter()
        .flat_map(|key| VALUES.map(|value| (key, value, format!(r#"{{{}:{value}}}"#, json!(key)))))
        .collect()
}

/// How `key` reads.
fn marked(key: &str) -> String {
    format!("\u{FDD0}{key}")
}

/// The one-key object `key` and `value` (JSON text) read as.
fn object(key: &str, value: &str) -> Value {
    let value: Value = serde_json::from_str(value).unwrap();
    Value::Object([(marked(key), value)].into_iter().collect())
}

type Keys = BTreeMap<String, Value>;

fn keys(key: &str, value: &str) -> Keys {
    serde_json::from_value(object(key, value)).unwrap()
}

#[derive(Debug, Deserialize)]
struct Doc<P = Keys> {
    id: String,
    payload: P,
}

/// A server answering each request by its path, every document it serves
/// holding `payload`.
async fn stub(payload: &str) -> Result<Client> {
    Ok(Client::connect(serve(payload).await?)?)
}

/// The base URL of [`stub`]'s server.
async fn serve(payload: &str) -> std::io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let payload = payload.to_owned();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, payload.clone()));
        }
    });
    Ok(base)
}

/// A search response of two documents holding `payload` as a field and in what
/// surrounds them, the second from the index `second`.
fn page(payload: &str, second: &str) -> String {
    format!(
        r#"{{"took":1,"{RAW}":{payload},"hits":{{"total":{{"value":2}},"hits":[
            {{"_index":"users_xxxxxx_1","_id":"a","_score":1.0,"sort":[1.0,"a"],
              "_source":{{"id":"a","email":"a@x","payload":{payload},"lines":[]}},
              "highlight":{{"{RAW}":["x"]}},
              "inner_hits":{{"lines":{{"hits":{{"hits":[{{"_source":{payload}}}]}}}}}}}},
            {{"_index":"{second}","_id":"b","_score":1.0,"sort":[1.0,"b"],
              "_source":{{"id":"b","status":"open","payload":{payload},"lines":[]}}}}]}}}}"#
    )
}

async fn answer(mut socket: TcpStream, payload: String) {
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    while !whole(&request) {
        match socket.read(&mut chunk).await {
            Ok(read) if read > 0 => request.extend_from_slice(&chunk[..read]),
            _ => break,
        }
    }
    let request = String::from_utf8_lossy(&request).into_owned();
    let line = request.lines().next().unwrap_or_default();
    let body = if line.contains("/_msearch") {
        format!(
            r#"{{"responses":[{0},{0}]}}"#,
            page(&payload, "users_xxxxxx_1")
        )
    } else if line.contains("/_search/point_in_time") {
        format!(r#"{{"pit_id":"pinned","more":{payload}}}"#)
    } else if line.contains("/_alias") {
        format!(r#"{{"users_xxxxxx_1":{{"aliases":{{"users_xxxxxx":{payload}}}}}}}"#)
    } else if line.contains("/_doc/") {
        format!(r#"{{"found":true,"_source":{{"id":"a","payload":{payload}}}}}"#)
    } else if line.contains("/_count") {
        format!(r#"{{"count":2,"more":{payload}}}"#)
    } else if line.contains("/wait?") {
        format!(r#"{{"reached":true,"position":"0/20","more":{payload}}}"#)
    } else if line.contains("orders_yyyyyy") {
        page(&payload, "orders_yyyyyy_1")
    } else {
        page(&payload, "users_xxxxxx_1")
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
}

/// Whether `request` is all there: its head, and the body the head announces.
fn whole(request: &[u8]) -> bool {
    let text = String::from_utf8_lossy(request);
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let announced = head
        .lines()
        .find_map(|line| {
            line.to_ascii_lowercase()
                .strip_prefix("content-length:")?
                .trim()
                .parse()
                .ok()
        })
        .unwrap_or(0);
    body.len() >= announced
}

fn search<T>() -> Search<T> {
    Search::new("users", "xxxxxx")
}

/// Each hit's id and payload.
fn read<P>(page: SearchResponse<Doc<P>>) -> Vec<(String, P)> {
    page.hits
        .into_iter()
        .map(|hit| (hit.source.id, hit.source.payload))
        .collect()
}

/// The payload `text`, read through `Value` (a search) and straight from the
/// response's text (a get).
async fn both<P: DeserializeOwned>(text: &str) -> Result<[P; 2]> {
    let client = stub(text).await?;
    let searched = read(search::<Doc<P>>().send(&client).await?).remove(0).1;
    let got: Option<Doc<P>> = client.get_one("users", "xxxxxx", "a").await?;
    Ok([searched, got.unwrap().payload])
}

#[tokio::test]
async fn every_read_path_reads_a_private_key_marked() -> Result {
    for (key, value, text) in private_objects() {
        let client = stub(&text).await?;
        let expected = || ["a", "b"].map(|id| (id.to_owned(), keys(key, value)));

        assert_eq!(read(search().send(&client).await?), expected(), "{text}");
        assert_eq!(search::<Doc>().ids(&client).await?, ["a", "b"], "{text}");
        assert_eq!(search::<Doc>().count(&client).await?, 2, "{text}");
        let one: Option<Doc> = client.get_one("users", "xxxxxx", "a").await?;
        assert_eq!(one.unwrap().payload, keys(key, value), "{text}");
        let (first, second) = client.msearch((&search(), &search())).await?;
        assert_eq!(read(first), expected(), "{text}");
        assert_eq!(read(second), expected(), "{text}");
        for slot in client.msearch_all(&[search(), search()]).await? {
            assert_eq!(read(slot), expected(), "{text}");
        }
        let live = search().cursor(None);
        assert_eq!(read(live.send(&client).await?), expected(), "{text}");
        let ids = search::<Doc>().cursor(None).ids(&client).await?;
        assert_eq!(ids.ids, ["a", "b"], "{text}");
        let pinned = search().cursor(None).point_in_time();
        assert_eq!(read(pinned.send(&client).await?), expected(), "{text}");
        let hits: Vec<String> = search::<Doc>()
            .cursor(None)
            .hits(&client)
            .map_ok(|hit| hit.id)
            .try_collect()
            .await?;
        assert_eq!(hits, ["a", "b"], "{text}");
        client.current_generations("users_xxxxxx").await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_combined_search_written_by_hand_reads_a_private_key_marked() -> Result {
    #[derive(Debug)]
    struct Item(Doc);

    impl FlussoMultiDocument for Item {
        const TARGETS: &'static [(&'static str, &'static str)] = StoreItem::TARGETS;

        fn decode(_index: &str, source: Value) -> crate::Result<Self> {
            Ok(Self(serde_json::from_value(source)?))
        }
    }

    for (key, value, text) in private_objects() {
        let client = stub(&text).await?;
        let page = Item::query().send(&client).await?;
        assert_eq!(page.hits[0].source.0.payload, keys(key, value), "{text}");
        let page = Item::query().cursor(None).send(&client).await?;
        assert_eq!(page.hits[1].source.0.payload, keys(key, value), "{text}");
        assert_eq!(Item::query().count(&client).await?, 2, "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn inner_hits_hold_a_private_key_marked() -> Result {
    #[derive(Debug, Deserialize)]
    struct WithLines {
        lines: Vec<Keys>,
    }

    struct Line;
    impl crate::FlussoScope for Line {
        const PATH: &'static [crate::Segment] = &[crate::Segment {
            name: "lines",
            kind: crate::SegmentKind::Nested,
        }];
    }

    for (key, value, text) in private_objects() {
        let client = stub(&text).await?;
        let lines: Nested<Root, Line> = Nested::at("lines");
        let sku: crate::Keyword<Line> = crate::Keyword::at("lines.sku");
        let page: SearchResponse<WithLines> = search::<WithLines>()
            .filter_nested(lines.matching(sku.eq("a")))
            .send(&client)
            .await?;
        assert_eq!(page.hits[0].source.lines, [keys(key, value)], "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn a_fence_reply_holding_a_private_key_is_read() -> Result {
    for (key, value, text) in private_objects() {
        let flusso = serve(&text).await?;
        let client = stub(&text).await?.flusso(flusso)?.after("0/10");
        let one: Option<Doc> = client.get_one("users", "xxxxxx", "a").await?;
        assert_eq!(one.unwrap().payload, keys(key, value), "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn a_computed_field_reads_a_private_key_marked() -> Result {
    #[derive(Clone)]
    struct Anyone;
    #[derive(Deserialize)]
    struct Computed {
        held: Keys,
        payload: Keys,
    }
    for (key, value, text) in private_objects() {
        let computation = crate::rules::Computation::with(&Anyone)
            .computed("held", |doc: &Doc, _: &Anyone| doc.payload.clone())
            .finish();
        let read: Option<Computed> = stub(&text)
            .await?
            .get_one_with("users", "xxxxxx", "a", computation)
            .await?;
        let read = read.unwrap();
        assert_eq!(read.held, keys(key, value), "{text}");
        assert_eq!(read.payload, keys(key, value), "{text}");
    }
    Ok(())
}

#[tokio::test]
async fn every_type_reads_a_private_key_marked() -> Result {
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(untagged)]
    enum Any {
        Number(i64),
        Text(String),
        List(Vec<i64>),
        Known { a: i64 },
        Other(Value),
    }
    #[derive(Deserialize)]
    struct Flattened {
        #[serde(flatten)]
        rest: HashMap<String, Value>,
    }
    #[derive(Deserialize)]
    struct Remaining {
        #[serde(flatten)]
        rest: Value,
    }

    for (key, value, text) in private_objects() {
        let expected = object(key, value);
        for read in both::<Value>(&text).await? {
            assert_eq!(read, expected, "{text}");
        }
        let nested = format!(r#"[{{"a":{text},"{key}":{value}}}]"#);
        for read in both::<Value>(&nested).await? {
            assert_eq!(read[0]["a"], expected, "{nested}");
            assert_eq!(read[0][marked(key)], expected[marked(key)], "{nested}");
        }
        for read in both::<Any>(&text).await? {
            assert_eq!(read, Any::Other(expected.clone()), "{text}");
        }
        for read in both::<Flattened>(&text).await? {
            assert_eq!(read.rest[&marked(key)], expected[marked(key)], "{text}");
        }
        for read in both::<Remaining>(&text).await? {
            assert_eq!(read.rest, expected, "{text}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_private_key_is_found_however_it_is_spelled() -> Result {
    for spelled in [
        r"$serde_json::private::R\u0061wValue",
        r"\u0024serde_json::private::RawValue",
    ] {
        let text = format!(r#"{{"{spelled}":"[1,2]"}}"#);
        for read in both::<Value>(&text).await? {
            assert_eq!(read, object(RAW, r#""[1,2]""#), "{text}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_stored_mark_and_a_private_key_stay_two_keys() -> Result {
    let text = format!(r#"{{"{RAW}":1,"{}":2}}"#, marked(RAW));
    for read in both::<Keys>(&text).await? {
        assert_eq!(read.len(), 2);
        assert_eq!(read[&marked(RAW)], 1);
        assert_eq!(read[&marked(&marked(RAW))], 2);
    }
    Ok(())
}

#[derive(Deserialize)]
struct Exact {
    raw: Box<RawValue>,
    big: i128,
    note: String,
}

async fn get_exact(raw: &str, note: &str) -> Result<Exact> {
    let text = format!(r#"{{"raw":{raw},"big":{},"note":{note}}}"#, i128::MAX);
    let got: Option<Doc<Exact>> = stub(&text).await?.get_one("users", "xxxxxx", "a").await?;
    let got = got.unwrap().payload;
    assert_eq!(got.big, i128::MAX);
    assert_eq!(json!(got.note).to_string(), note);
    Ok(got)
}

#[tokio::test]
async fn a_get_reads_text_that_looks_like_a_private_key_as_it_arrived() -> Result {
    let raw = r#"{"b":1.50, "a":["\u0041"]}"#;
    for note in [
        json!(RAW).to_string(),
        json!(format!(r#""{RAW}":"#)).to_string(),
        r#""[\\u0041]""#.to_owned(),
    ] {
        assert_eq!(get_exact(raw, &note).await?.raw.get(), raw, "{note}");
    }
    Ok(())
}

#[tokio::test]
async fn a_get_reads_numbers_exactly_beside_a_private_key() -> Result {
    for key in [RAW, NUMBER] {
        let raw = format!(r#"{{"{key}":1.50}}"#);
        let read = get_exact(&raw, r#""x""#).await?;
        assert_eq!(read.raw.get(), format!(r#"{{"{}":1.50}}"#, marked(key)));
    }
    Ok(())
}

#[tokio::test]
async fn a_body_that_is_no_response_names_its_path() -> Result {
    let error = search::<Doc<i64>>()
        .ids(&stub("[").await?)
        .await
        .unwrap_err();
    assert!(matches!(error, crate::Error::Decode(_)), "{error}");
    let error = error.to_string();
    assert!(error.contains("/users_xxxxxx/_search: "), "{error}");
    let client = stub(r#""x""#).await?;
    let got = client.get_one::<Doc<i64>>("users", "xxxxxx", "a");
    let error = got.await.unwrap_err().to_string();
    assert!(
        error.contains("/users_xxxxxx/_doc/a: invalid type"),
        "{error}"
    );
    Ok(())
}

#[test]
fn a_cursor_holding_a_private_key_is_never_misread() -> Result {
    use base64::Engine as _;
    for (_, _, object) in private_objects() {
        let json = format!(r#"{{"v":1,"after":[0.1],"fp":"00","more":{object}}}"#);
        let token = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json);
        let cursor: crate::PageCursor = token.parse()?;
        assert!(!cursor.is_pinned());
    }
    Ok(())
}
