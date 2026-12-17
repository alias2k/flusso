//! `--pg-delay-ms` / `BENCH_PG_DELAY_MS`: Postgres a network round trip away
//! from flusso (issue #622).
//!
//! Locally a round trip to Postgres costs about 0.03–0.2 ms, so a change that
//! saves round trips measures as noise. With a delay, a
//! [Toxiproxy](https://github.com/Shopify/toxiproxy) container sits between
//! **flusso** and the scenario's Postgres and adds the round trip asked for:
//! half of it (rounded down) on the way to Postgres, the rest on the way back,
//! in whole milliseconds (Toxiproxy's unit). The harness's own sessions (the
//! seed, the writers, the probes' stamps) stay direct, so only flusso pays it.
//!
//! - Toxiproxy runs on the host network (Linux only), listening on
//!   `127.0.0.1`, so it reaches a testcontainer's published port and a
//!   `BENCH_PG_URL` server alike.
//! - `0` still puts the proxy in the path, with no toxic: its own cost is
//!   about 0.1 ms per round trip, so a 0 ms run compares with other delayed
//!   runs, not with an undelayed one.
//! - At start the round trip is measured (`SELECT 1`, direct and proxied) and
//!   logged; a proxied round trip below 90% of the delay asked for stops the
//!   run, since the toxic didn't take.
//!
//! ```text
//! flusso-bench --scenario reference --scale ci --pg-delay-ms 5
//! ```

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use testcontainers_modules::testcontainers::runners::AsyncRunner;
use testcontainers_modules::testcontainers::{ContainerAsync, GenericImage, ImageExt};

/// The Toxiproxy image, recorded with the Postgres and OpenSearch images.
pub(crate) const TOXIPROXY_IMAGE: (&str, &str) = ("ghcr.io/shopify/toxiproxy", "2.9.0");

/// `SELECT 1`s timed after the warm-up, per side.
const SAMPLES: u32 = 20;

/// The round trip added and what was measured at start, in milliseconds.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct RoundTrip {
    pub(crate) added_ms: u64,
    pub(crate) direct_ms: f64,
    pub(crate) proxied_ms: f64,
}

/// A running proxy: flusso's URL through it, and what it measured.
#[derive(Debug)]
pub(crate) struct Delay {
    pub(crate) url: String,
    pub(crate) round_trip: RoundTrip,
    _proxy: ContainerAsync<GenericImage>,
}

/// Start Toxiproxy in front of `pg_url`, adding `added_ms` to each round trip.
pub(crate) async fn start(pg_url: &str, added_ms: u64) -> Result<Delay> {
    let target = Authority::of(pg_url)?;
    let api_port = free_port()?;
    let listen_port = free_port()?;
    let (name, tag) = TOXIPROXY_IMAGE;
    tracing::info!(image = %format!("{name}:{tag}"), added_ms, "starting Toxiproxy in front of Postgres");
    let proxy = GenericImage::new(name, tag)
        .with_network("host")
        .with_cmd(["-host=127.0.0.1".to_owned(), format!("-port={api_port}")])
        .start()
        .await
        .context("starting the Toxiproxy container")?;
    let api = format!("http://127.0.0.1:{api_port}");
    let client = reqwest::Client::new();
    wait_for_api(&client, &api).await?;
    post(
        &client,
        &format!("{api}/proxies"),
        serde_json::json!({
            "name": "postgres",
            "listen": format!("127.0.0.1:{listen_port}"),
            "upstream": format!("{}:{}", target.host, target.port),
            "enabled": true,
        }),
    )
    .await?;
    let (upstream_ms, downstream_ms) = split(added_ms);
    for (stream, latency) in [("upstream", upstream_ms), ("downstream", downstream_ms)] {
        if latency > 0 {
            post(
                &client,
                &format!("{api}/proxies/postgres/toxics"),
                serde_json::json!({
                    "name": format!("latency_{stream}"),
                    "type": "latency",
                    "stream": stream,
                    "toxicity": 1.0,
                    "attributes": { "latency": latency, "jitter": 0 },
                }),
            )
            .await?;
        }
    }
    let url = target.replaced(pg_url, &format!("127.0.0.1:{listen_port}"));
    let round_trip = RoundTrip {
        added_ms,
        direct_ms: select_1_ms(pg_url)
            .await
            .context("timing Postgres directly")?,
        proxied_ms: select_1_ms(&url)
            .await
            .context("timing Postgres through Toxiproxy")?,
    };
    tracing::info!(
        added_ms,
        upstream_ms,
        downstream_ms,
        direct_ms = %format!("{:.3}", round_trip.direct_ms),
        proxied_ms = %format!("{:.3}", round_trip.proxied_ms),
        "SELECT 1 round trip, direct and through Toxiproxy (flusso's sessions only)"
    );
    #[allow(clippy::cast_precision_loss)]
    let floor = added_ms as f64 * 0.9;
    if round_trip.proxied_ms < floor {
        bail!(
            "a round trip through Toxiproxy took {:.3} ms, below the {added_ms} ms asked for: \
             the latency toxic did not take",
            round_trip.proxied_ms
        );
    }
    Ok(Delay {
        url,
        round_trip,
        _proxy: proxy,
    })
}

/// The round trip split into Toxiproxy's two streams, whole milliseconds.
fn split(added_ms: u64) -> (u64, u64) {
    let upstream = added_ms / 2;
    (upstream, added_ms - upstream)
}

/// A port free now; Toxiproxy binds it a moment later (a race this tool takes).
fn free_port() -> Result<u16> {
    let listener =
        std::net::TcpListener::bind(("127.0.0.1", 0)).context("finding a free local port")?;
    Ok(listener.local_addr()?.port())
}

async fn wait_for_api(client: &reqwest::Client, api: &str) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let ready = client
            .get(format!("{api}/version"))
            .send()
            .await
            .is_ok_and(|response| response.status().is_success());
        if ready {
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("Toxiproxy's API at {api} did not answer within 60 s");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn post(client: &reqwest::Client, url: &str, body: serde_json::Value) -> Result<()> {
    let response = client
        .post(url)
        .json(&body)
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = response.status();
    if !status.is_success() {
        let text = response.text().await.unwrap_or_default();
        bail!("POST {url} answered {status}: {text}");
    }
    Ok(())
}

/// The mean of [`SAMPLES`] `SELECT 1` round trips on one session, in ms.
async fn select_1_ms(url: &str) -> Result<f64> {
    let client = test_postgres::sql::connect(url).await?;
    for _ in 0..3 {
        client.batch_execute("SELECT 1").await?;
    }
    let started = Instant::now();
    for _ in 0..SAMPLES {
        client.batch_execute("SELECT 1").await?;
    }
    Ok(started.elapsed().as_secs_f64() * 1_000.0 / f64::from(SAMPLES))
}

/// Where a `postgres://` URL's host and port sit, and what they are.
#[derive(Debug, PartialEq, Eq)]
struct Authority {
    host: String,
    port: u16,
    start: usize,
    end: usize,
}

impl Authority {
    fn of(url: &str) -> Result<Self> {
        let after_scheme = url
            .find("://")
            .map(|at| at + 3)
            .with_context(|| format!("no `scheme://` in the Postgres URL {url:?}"))?;
        let rest = url.get(after_scheme..).unwrap_or_default();
        let authority_len = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = rest.get(..authority_len).unwrap_or_default();
        let host_at = authority.rfind('@').map_or(0, |at| at + 1);
        let host_port = authority.get(host_at..).unwrap_or_default();
        let (host, port) = if let Some(bracketed) = host_port.strip_prefix('[') {
            let (host, after) = bracketed
                .split_once(']')
                .with_context(|| format!("an unclosed `[` in the Postgres URL {url:?}"))?;
            (host.to_owned(), after.strip_prefix(':'))
        } else {
            match host_port.rsplit_once(':') {
                Some((host, port)) => (host.to_owned(), Some(port)),
                None => (host_port.to_owned(), None),
            }
        };
        if host.is_empty() {
            bail!("the Postgres URL {url:?} names no host");
        }
        let port = match port {
            Some(port) => port
                .parse()
                .with_context(|| format!("the port in the Postgres URL {url:?}"))?,
            None => 5432,
        };
        Ok(Self {
            host,
            port,
            start: after_scheme + host_at,
            end: after_scheme + authority_len,
        })
    }

    fn replaced(&self, url: &str, host_port: &str) -> String {
        format!(
            "{}{host_port}{}",
            url.get(..self.start).unwrap_or_default(),
            url.get(self.end..).unwrap_or_default()
        )
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{Authority, split};

    #[test]
    fn the_round_trip_is_split_down_then_up() {
        assert_eq!(split(0), (0, 0));
        assert_eq!(split(1), (0, 1));
        assert_eq!(split(5), (2, 3));
        assert_eq!(split(10), (5, 5));
    }

    #[test]
    fn a_url_keeps_everything_but_its_host_and_port() {
        let url = "postgres://postgres:p%40ss@127.0.0.1:55432/postgres?sslmode=disable";
        let found = Authority::of(url).unwrap();
        assert_eq!((found.host.as_str(), found.port), ("127.0.0.1", 55432));
        assert_eq!(
            found.replaced(url, "127.0.0.1:1"),
            "postgres://postgres:p%40ss@127.0.0.1:1/postgres?sslmode=disable"
        );
    }

    #[test]
    fn a_url_without_a_port_or_with_brackets_is_read() {
        let found = Authority::of("postgresql://db.internal/app").unwrap();
        assert_eq!((found.host.as_str(), found.port), ("db.internal", 5432));
        let url = "postgres://u@[::1]:6543";
        let found = Authority::of(url).unwrap();
        assert_eq!((found.host.as_str(), found.port), ("::1", 6543));
        assert_eq!(
            found.replaced(url, "127.0.0.1:2"),
            "postgres://u@127.0.0.1:2"
        );
    }

    #[test]
    fn a_url_without_a_host_is_refused() {
        assert!(Authority::of("postgres:///db").is_err());
        assert!(Authority::of("not a url").is_err());
    }
}
