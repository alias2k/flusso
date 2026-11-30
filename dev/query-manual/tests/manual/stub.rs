//! A local stand-in for OpenSearch. It records every request an example
//! sends and answers each with nothing found, so a test runs a page's example
//! as written and checks what it asked for.

use std::sync::{Arc, Mutex};

use flusso_query::Client;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// One request: its first line (`POST /users_x/_search …`) and its body.
#[derive(Debug, Clone)]
pub(crate) struct Sent {
    pub(crate) line: String,
    pub(crate) body: String,
}

impl Sent {
    /// The body as one JSON value.
    pub(crate) fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }

    /// The body as NDJSON lines, as `_msearch` sends it.
    pub(crate) fn lines(&self) -> Vec<Value> {
        self.body
            .lines()
            .filter(|line| !line.is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

/// Every request the stub answered, in order, and the stub's address.
#[derive(Clone, Default)]
pub(crate) struct Recorded(Arc<Mutex<Vec<Sent>>>, String);

impl Recorded {
    /// The stub's base URL, `http://127.0.0.1:<port>`.
    pub(crate) fn base(&self) -> String {
        self.1.clone()
    }

    pub(crate) fn all(&self) -> Vec<Sent> {
        self.0.lock().unwrap().clone()
    }

    /// The one request sent.
    pub(crate) fn only(&self) -> Sent {
        let all = self.all();
        assert_eq!(all.len(), 1, "{all:?}");
        all.into_iter().next().unwrap()
    }
}

/// A client of a stub listening on a free local port.
pub(crate) async fn stub() -> (Client, Recorded) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let recorded = Recorded(Arc::default(), base.clone());
    let seen = recorded.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            tokio::spawn(answer(socket, seen.clone()));
        }
    });
    (Client::connect(&base).unwrap(), recorded)
}

const NOTHING_FOUND: &str = r#"{"hits":{"total":{"value":0,"relation":"eq"},"hits":[]}}"#;

async fn answer(mut socket: TcpStream, recorded: Recorded) {
    let mut request = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let text = String::from_utf8_lossy(&request);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let expected = head
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")?
                        .trim()
                        .parse()
                        .ok()
                })
                .unwrap_or(0);
            if body.len() >= expected {
                break;
            }
        }
        match socket.read(&mut chunk).await {
            Ok(read) if read > 0 => request.extend_from_slice(&chunk[..read]),
            _ => break,
        }
    }
    let request = String::from_utf8_lossy(&request).into_owned();
    let (head, body) = request.split_once("\r\n\r\n").unwrap_or((&request, ""));
    let line = head.lines().next().unwrap_or_default().to_owned();
    let answer = if line.contains("/_msearch") {
        let searches = body.lines().filter(|line| !line.is_empty()).count() / 2;
        format!(
            r#"{{"responses":[{}]}}"#,
            vec![NOTHING_FOUND; searches].join(",")
        )
    } else if line.contains("point_in_time") {
        r#"{"pit_id":"pinned"}"#.to_owned()
    } else if line.contains("/_doc/") {
        r#"{"found":false}"#.to_owned()
    } else if line.contains("/_count") {
        r#"{"count":0}"#.to_owned()
    } else {
        NOTHING_FOUND.to_owned()
    };
    recorded.0.lock().unwrap().push(Sent {
        line,
        body: body.to_owned(),
    });
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
        answer.len()
    );
    let _ = socket.write_all(response.as_bytes()).await;
}

/// Every value held under `key`, at any depth of `value`.
pub(crate) fn find<'a>(value: &'a Value, key: &str) -> Vec<&'a Value> {
    let mut found = Vec::new();
    match value {
        Value::Object(map) => {
            for (name, inner) in map {
                if name == key {
                    found.push(inner);
                }
                found.extend(find(inner, key));
            }
        }
        Value::Array(items) => {
            for item in items {
                found.extend(find(item, key));
            }
        }
        _ => {}
    }
    found
}
