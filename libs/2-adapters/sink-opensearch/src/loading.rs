//! Loading settings: an unseeded generation tuned for its backfill, and the
//! guard that makes that safe (the `backfill_tuning` option).
//!
//! Nothing reads an unseeded generation's durability: reads see it only once
//! it is seeded. So while it loads it is given
//! `index.translog.durability = async`, a larger
//! `index.translog.flush_threshold_size` and no replicas
//! ([`loading_settings`]), and its seed gives each back its configured value
//! ([`live_settings`]) and flushes, before the alias moves.
//!
//! **The guard.** With `async` durability a shard whose primary is allocated
//! again (its node restarted) comes back without its last acknowledged
//! writes, which flusso acknowledged, checkpointed and confirmed to the
//! source. Every such allocation raises the shard's primary term. So:
//!
//! 1. Before the settings go on, each shard's primary term is read and kept
//!    in the seed marker (`loading: {generation, primary_terms}`): the
//!    baseline.
//! 2. Staging and the seed read the terms again. A term that moved, or a
//!    primary that isn't active, means writes may be gone: the generation is
//!    never seeded. Staging replaces it (a new generation, built from the
//!    first key), and the seed answers [`SinkError::TargetChanged`], which
//!    makes the engine stage the index again.
//! 3. The seed sets the live settings, flushes, and only then compares: a
//!    term unchanged after the flush means nothing written before it was
//!    lost, and everything after it is written under the live durability.
//!
//! A generation is replaced, never refilled in place: a lost delete would
//! leave its document behind, and a walk only writes rows that exist.
//!
//! What says a generation is loading is the generation: its live
//! `index.translog.durability`. One that is `async` where the configuration
//! says otherwise, with no baseline in the marker (a marker rewritten since),
//! can't be judged and is replaced too.
//!
//! The terms come from `GET /_cluster/state/metadata,routing_table/{index}`,
//! which needs `cluster:monitor/state`. A role without it never gets the
//! loading settings (a warning says so); once a generation has them, a
//! refused read fails the staging or the seed, never skips the guard.
//!
//! ```
//! use kernel::{AdapterConfig, Options};
//! use sink_opensearch::OpensearchConfig;
//!
//! let options: Options = toml::from_str(r#"
//!     url = "https://search:9200"
//!     backfill_tuning = false
//! "#).unwrap();
//! assert!(!OpensearchConfig::from_options(options).unwrap().backfill_tuning);
//! ```

use serde_json::{Value, json};
use sink::{Result, SinkError};
use tracing::{debug, info, warn};

use crate::OpensearchSink;
use crate::mapping::IndexOptions;
use crate::settings::IndexSettings;
use crate::transport::request_error;

const DURABILITY: &str = "index.translog.durability";
const FLUSH_THRESHOLD: &str = "index.translog.flush_threshold_size";
const REPLICAS: &str = "index.number_of_replicas";
const AUTO_EXPAND_REPLICAS: &str = "index.auto_expand_replicas";

/// The translog size a loading generation flushes at, unless the configured
/// one is larger. Twice OpenSearch's default: half the Lucene commits of a
/// long backfill, for at most 512 MB more translog on disk per shard, on any
/// node size.
const LOADING_FLUSH_THRESHOLD: &str = "1gb";

/// The settings a generation loads with, over `options`' own.
pub(crate) fn loading_settings(options: &IndexOptions) -> Value {
    let configured = options.settings.get(FLUSH_THRESHOLD);
    let threshold = match configured {
        Some(configured) if bytes(configured) > bytes(&json!(LOADING_FLUSH_THRESHOLD)) => {
            configured.clone()
        }
        _ => json!(LOADING_FLUSH_THRESHOLD),
    };
    let mut settings = vec![
        (DURABILITY.to_owned(), json!("async")),
        (FLUSH_THRESHOLD.to_owned(), threshold),
    ];
    if !expands_replicas(options) {
        settings.push((REPLICAS.to_owned(), json!(0)));
    }
    Value::Object(IndexSettings::from_trusted(settings).to_nested())
}

/// The settings a generation is seeded and served with: `options`' value of
/// each setting [`loading_settings`] changes, else OpenSearch's default.
pub(crate) fn live_settings(options: &IndexOptions) -> Value {
    let configured =
        |key: &str, default: Value| options.settings.get(key).cloned().unwrap_or(default);
    let mut settings = vec![
        (
            DURABILITY.to_owned(),
            configured(DURABILITY, json!("request")),
        ),
        (
            FLUSH_THRESHOLD.to_owned(),
            configured(FLUSH_THRESHOLD, Value::Null),
        ),
    ];
    if !expands_replicas(options) {
        settings.push((
            REPLICAS.to_owned(),
            configured(REPLICAS, json!(options.number_of_replicas)),
        ));
    }
    Value::Object(IndexSettings::from_trusted(settings).to_nested())
}

/// Whether `options` leave the replica count to OpenSearch
/// (`index.auto_expand_replicas`), which then ignores a count set by hand.
fn expands_replicas(options: &IndexOptions) -> bool {
    options
        .settings
        .get(AUTO_EXPAND_REPLICAS)
        .is_some_and(|value| value != &json!(false) && value != &json!("false"))
}

/// Whether `options` configure `async` durability themselves: a generation
/// then has it whether it loads or not.
fn configured_async(options: &IndexOptions) -> bool {
    options.settings.get(DURABILITY) == Some(&json!("async"))
}

/// An OpenSearch byte size (`512mb`, `2gb`, a bare number of bytes) in bytes;
/// `None` for anything else.
fn bytes(size: &Value) -> Option<u64> {
    let text = match size {
        Value::Number(number) => return number.as_u64(),
        Value::String(text) => text.trim().to_ascii_lowercase(),
        _ => return None,
    };
    let digits = text.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let unit: u64 = match text.get(digits.len()..)? {
        "" | "b" => 1,
        "kb" | "k" => 1 << 10,
        "mb" | "m" => 1 << 20,
        "gb" | "g" => 1 << 30,
        "tb" | "t" => 1 << 40,
        "pb" | "p" => 1 << 50,
        _ => return None,
    };
    digits.trim().parse::<u64>().ok()?.checked_mul(unit)
}

/// What the seed marker keeps of a loading generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Baseline {
    /// Each shard's primary term before the loading settings went on.
    Terms(Vec<u64>),
    /// The generation may have lost writes, found by a run that could not
    /// replace it (one that backfills nothing).
    Lost,
}

impl Baseline {
    /// The marker's `loading` field, when it is about `generation`.
    pub(crate) fn read(marker: &Value, generation: u64) -> Option<Self> {
        let loading = marker.get("loading")?;
        if loading.get("generation").and_then(Value::as_u64) != Some(generation) {
            return None;
        }
        if loading.get("lost").and_then(Value::as_bool) == Some(true) {
            return Some(Self::Lost);
        }
        let terms = loading.get("primary_terms")?.as_array()?;
        terms
            .iter()
            .map(Value::as_u64)
            .collect::<Option<Vec<u64>>>()
            .map(Self::Terms)
    }

    /// The `loading` field that reads back as this baseline of `generation`.
    /// Every key is written: the marker's partial update merges objects.
    fn to_value(&self, generation: u64) -> Value {
        match self {
            Self::Terms(terms) => {
                json!({ "generation": generation, "primary_terms": terms, "lost": false })
            }
            Self::Lost => json!({ "generation": generation, "primary_terms": null, "lost": true }),
        }
    }
}

/// A generation's shards as the cluster state has them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shards {
    /// Each shard's primary term, by shard number.
    pub(crate) terms: Vec<u64>,
    /// Whether every shard's primary is started.
    pub(crate) active: bool,
}

impl Shards {
    /// Read `index`'s shards out of a cluster state answer; `None` when it
    /// names no primary term for it.
    pub(crate) fn read(state: &Value, index: &str) -> Option<Self> {
        let terms = state
            .pointer("/metadata/indices")?
            .get(index)?
            .get("primary_terms")?
            .as_object()?;
        let mut numbered = terms
            .iter()
            .map(|(shard, term)| Some((shard.parse::<u32>().ok()?, term.as_u64()?)))
            .collect::<Option<Vec<(u32, u64)>>>()?;
        if numbered.is_empty() {
            return None;
        }
        numbered.sort_unstable();
        let routing = state
            .pointer("/routing_table/indices")
            .and_then(|indices| indices.get(index))
            .and_then(|index| index.get("shards"));
        let active = numbered.iter().all(|(shard, _)| {
            routing
                .and_then(|shards| shards.get(shard.to_string()))
                .and_then(Value::as_array)
                .is_some_and(|copies| {
                    copies.iter().any(|copy| {
                        copy.get("primary") == Some(&json!(true))
                            && matches!(
                                copy.get("state").and_then(Value::as_str),
                                Some("STARTED" | "RELOCATING")
                            )
                    })
                })
        });
        Some(Self {
            terms: numbered.into_iter().map(|(_, term)| term).collect(),
            active,
        })
    }

    /// Why writes made since `baseline` may be gone, if they may.
    pub(crate) fn lost_since(&self, baseline: &[u64]) -> Option<String> {
        if self.terms != baseline {
            return Some(format!(
                "its shards' primary terms were {baseline:?} when it began loading and are {:?} \
                 now: a primary was allocated again",
                self.terms
            ));
        }
        (!self.active).then(|| "a primary shard is not active".to_owned())
    }
}

/// Why a read of a generation's shards gave nothing.
#[derive(Debug)]
pub(crate) enum NoShards {
    /// The role may not read the cluster state.
    Forbidden(String),
    /// Anything else: no answer, another status, an answer with no terms.
    Failed(String),
}

impl NoShards {
    /// The error of a staging or a seed that needed the read: the generation
    /// has the loading settings, and can't be judged without it.
    pub(crate) fn into_error(self, index: &str) -> SinkError {
        let (NoShards::Forbidden(why) | NoShards::Failed(why)) = self;
        SinkError::Read(format!(
            "could not read the primary terms of {index}, which loads with \
             index.translog.durability = async, so whether a restarted shard lost writes is \
             unknown and it is not seeded: {why}. The read needs cluster:monitor/state; with \
             `backfill_tuning = false` on the sink the index is built again without it"
        ))
    }
}

/// What staging does about an existing unseeded generation's settings.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Judged {
    /// It has its configured settings and keeps them.
    Live,
    /// It has its configured settings and is to get the loading ones.
    Enter,
    /// It loads, from this baseline, and nothing was lost.
    Loading(Vec<u64>),
    /// Writes may be gone: build another generation, for this reason.
    Replace(String),
}

impl OpensearchSink {
    /// Whether this process gives an unseeded generation the loading
    /// settings: the option is on and a backfill will seed it.
    pub(crate) fn loads(&self) -> bool {
        self.backfill_tuning && self.backfills
    }

    /// `index`'s shards now.
    pub(crate) async fn shards(&self, index: &str) -> std::result::Result<Shards, NoShards> {
        let context = "reading the cluster state failed";
        let failed = |error: SinkError| NoShards::Failed(error.to_string());
        let url = format!(
            "{}/_cluster/state/metadata,routing_table/{index}?filter_path=\
             metadata.indices.*.primary_terms,\
             routing_table.indices.*.shards.*.primary,\
             routing_table.indices.*.shards.*.state",
            self.base_url
        );
        let response = self
            .maybe_auth(self.client.get(&url))
            .send()
            .await
            .map_err(|e| failed(request_error(context, e)))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| failed(request_error(context, e)))?;
        if matches!(
            status,
            reqwest::StatusCode::FORBIDDEN | reqwest::StatusCode::UNAUTHORIZED
        ) {
            return Err(NoShards::Forbidden(format!(
                "{context}: HTTP {status}: {text}"
            )));
        }
        if !status.is_success() {
            return Err(NoShards::Failed(format!(
                "{context}: HTTP {status}: {text}"
            )));
        }
        serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|state| Shards::read(&state, index))
            .ok_or_else(|| {
                NoShards::Failed(format!(
                    "the cluster state names no primary term for {index}: {text}"
                ))
            })
    }

    /// `index`'s live `index.translog.durability`, when it sets one.
    async fn durability(&self, index: &str) -> Result<Option<String>> {
        let url = format!("{}/{index}/_settings/{DURABILITY}", self.base_url);
        let body: Value = self
            .send_ok(self.client.get(&url), "translog durability lookup failed")
            .await?
            .json()
            .await
            .map_err(|e| request_error("failed to parse the translog durability", e))?;
        Ok(body
            .get(index)
            .and_then(|entry| entry.pointer("/settings/index/translog/durability"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    async fn put_settings(&self, index: &str, settings: &Value) -> Result<()> {
        let url = format!("{}/{index}/_settings", self.base_url);
        let req = self
            .client
            .put(&url)
            .header("Content-Type", "application/json")
            .json(settings);
        self.send_ok(req, "index settings update failed").await?;
        debug!(index, %settings, "set index settings");
        Ok(())
    }

    /// Commit everything written to `index` so far. A flush OpenSearch
    /// answers `200` can still have failed on a shard, which is an error.
    async fn flush(&self, index: &str) -> Result<()> {
        let url = format!("{}/{index}/_flush", self.base_url);
        let body: Value = self
            .send_ok(self.client.post(&url), "flush failed")
            .await?
            .json()
            .await
            .map_err(|e| request_error("failed to parse the flush's answer", e))?;
        match body.pointer("/_shards/failed").and_then(Value::as_u64) {
            Some(0) => Ok(()),
            _ => Err(SinkError::Write(format!(
                "flush failed on a shard of {index}: {body}"
            ))),
        }
    }

    /// Write the marker's `loading` field alone (`None` clears it): a partial
    /// update that keeps everything else, the marker's stamp included, and
    /// creates no document.
    async fn update_loading(
        &self,
        hash_alias: &str,
        generation: u64,
        baseline: Option<&Baseline>,
    ) -> Result<()> {
        let loading = baseline.map_or(Value::Null, |baseline| baseline.to_value(generation));
        let url = format!(
            "{}/{}/_update/{hash_alias}",
            self.base_url,
            self.meta_index()
        );
        let req = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .json(&json!({ "doc": { "loading": loading } }));
        self.send_ok(req, "meta update failed").await?;
        Ok(())
    }

    /// Give `index`, which holds nothing written under `async` durability
    /// that isn't flushed, the loading settings: the baseline first, so no
    /// write is ever acknowledged under them without one. `None` when it
    /// stays as it is: the role may not read the terms, or a primary isn't
    /// active yet (the next staging tries again).
    pub(crate) async fn enter_loading(
        &self,
        index: &str,
        hash_alias: &str,
        generation: u64,
        options: &IndexOptions,
    ) -> Result<Option<Vec<u64>>> {
        let shards = match self.shards(index).await {
            Ok(shards) => shards,
            Err(NoShards::Forbidden(why)) => {
                warn!(
                    index,
                    %why,
                    "backfill_tuning needs cluster:monitor/state to notice a shard that restarted \
                     while its index loads; this index is backfilled with its configured settings"
                );
                return Ok(None);
            }
            Err(NoShards::Failed(why)) => return Err(SinkError::Read(why)),
        };
        if !shards.active {
            info!(
                index,
                "a primary shard is not active yet; the index is backfilled with its configured \
                 settings until it is staged again"
            );
            return Ok(None);
        }
        let baseline = Baseline::Terms(shards.terms.clone());
        self.update_loading(hash_alias, generation, Some(&baseline))
            .await?;
        self.put_settings(index, &loading_settings(options)).await?;
        debug!(index, terms = ?shards.terms, "the generation loads");
        Ok(Some(shards.terms))
    }

    /// Give `index` its configured settings, then flush: everything written
    /// before is committed, everything after is written under the configured
    /// durability.
    pub(crate) async fn leave_loading(&self, index: &str, options: &IndexOptions) -> Result<()> {
        self.put_settings(index, &live_settings(options)).await?;
        self.flush(index).await
    }

    /// The seed's half of the guard, for a generation loading from
    /// `baseline`: its configured settings, a flush, then the terms. Lost
    /// writes are [`SinkError::TargetChanged`]; passed, the baseline is
    /// cleared.
    pub(crate) async fn finish_loading(
        &self,
        index: &str,
        hash_alias: &str,
        generation: u64,
        baseline: &[u64],
        options: &IndexOptions,
    ) -> Result<()> {
        self.leave_loading(index, options).await?;
        let shards = self
            .shards(index)
            .await
            .map_err(|none| none.into_error(index))?;
        if let Some(why) = shards.lost_since(baseline) {
            return Err(SinkError::TargetChanged(format!(
                "{index} may have lost writes it acknowledged while it loaded with \
                 index.translog.durability = async ({why}); it is not seeded"
            )));
        }
        self.update_loading(hash_alias, generation, None).await
    }

    /// Decide what staging does about the settings of `index`, an existing
    /// unseeded generation whose marker keeps `baseline` for it.
    ///
    /// A run that gives no loading settings takes them back from a
    /// generation an earlier run left with them. Lost writes replace the
    /// generation where this run backfills; where it doesn't, the generation
    /// stays (it is all reads have), marked so that a run that backfills
    /// replaces it.
    pub(crate) async fn judge_loading(
        &self,
        index: &str,
        hash_alias: &str,
        generation: u64,
        baseline: Option<Baseline>,
        options: &IndexOptions,
    ) -> Result<Judged> {
        let live_async = self.durability(index).await?.as_deref() == Some("async");
        let loaded = live_async && !configured_async(options);
        let lost = match &baseline {
            Some(Baseline::Terms(terms)) => match self.shards(index).await {
                Ok(shards) => shards.lost_since(terms),
                // With the option off the way out of a refused read is to
                // count the writes as lost.
                Err(NoShards::Forbidden(why)) if !self.backfill_tuning => Some(why),
                Err(none) => return Err(none.into_error(index)),
            },
            Some(Baseline::Lost) => {
                Some("an earlier run found a primary allocated again".to_owned())
            }
            None if loaded => Some(
                "it has index.translog.durability = async and the seed marker keeps no primary \
                 terms for it"
                    .to_owned(),
            ),
            None => None,
        };
        match (lost, baseline) {
            (Some(why), _) if self.backfills => Ok(Judged::Replace(why)),
            (Some(why), baseline) => {
                if baseline != Some(Baseline::Lost) {
                    warn!(
                        index,
                        %why,
                        "this index may have lost writes it acknowledged while it loaded with \
                         index.translog.durability = async, and this run backfills nothing; it \
                         keeps what it holds until a run that backfills builds it again"
                    );
                    self.update_loading(hash_alias, generation, Some(&Baseline::Lost))
                        .await?;
                }
                if loaded && let Err(error) = self.leave_loading(index, options).await {
                    warn!(index, %error, "could not give the index its configured settings; the next staging tries again");
                }
                Ok(Judged::Live)
            }
            (None, Some(Baseline::Terms(terms))) if self.loads() => {
                if !live_async {
                    self.put_settings(index, &loading_settings(options)).await?;
                }
                Ok(Judged::Loading(terms))
            }
            (None, Some(_)) => {
                if live_async {
                    self.leave_loading(index, options).await?;
                }
                self.update_loading(hash_alias, generation, None).await?;
                Ok(Judged::Live)
            }
            (None, None) if self.loads() => Ok(Judged::Enter),
            (None, None) => Ok(Judged::Live),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
