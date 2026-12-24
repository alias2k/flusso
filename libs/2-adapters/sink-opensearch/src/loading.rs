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
//!    in the seed marker (`loading: {generation, primary_terms, lost, left}`,
//!    every key written, since the partial update merges objects): the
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
//! What says a generation loads is the marker: its baseline, which is
//! written before the settings go on, kept by every marker write that keeps
//! the generation, and cleared only once the settings are taken back. A
//! generation with no baseline was never given them, whatever its live
//! settings say: an index template or an operator may set `async` too, and
//! such an index is left as it is.
//!
//! **Only where nothing can fail later.** A generation gets the settings only
//! when everything the guard and the seed need answers at that moment: the
//! terms (`GET /_cluster/state/metadata,routing_table/{index}`, which needs
//! `cluster:monitor/state`), a flush (`indices:admin/flush`) and the settings
//! update itself. A request the cluster refuses then (a `4xx`) leaves the
//! generation with its configured settings and a warning; nothing is at risk
//! yet. Once a generation loads, a refused read or flush fails the staging or
//! the seed, never skips the guard.
//!
//! **Never a generation readers rely on.** The first generation loads from
//! its creation, or at a later staging while it is still untouched (no
//! checkpoint, no document: the staging that created it failed first). Any
//! other unseeded generation the hash alias serves that holds documents (a
//! live-only index later run with backfill on, one keeping a gap) keeps its
//! settings; an empty one keeping a gap is tuned until the reindex of its
//! rebuild restores them. And a generation the marker leaves while it loads
//! gets its configured settings back first.
//!
//! **`async` in `index_settings`.** The loading settings then change no
//! durability, so nothing on the index says whether they are on. Every
//! staging of such a loading generation flushes it, compares its terms and
//! sets the loading settings again, as after a seed cut short.
//!
//! **Once.** A seed that took the settings back says so in the marker
//! (`left`), so a seed that then fails or waits never tunes the generation
//! again: its replicas are copied once.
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
    /// The generation loaded and its seed took the settings back, flushed
    /// and found no primary allocated again: it is never tuned again, so a
    /// seed that then fails or waits costs its replicas no second copy.
    Left,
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
        if loading.get("left").and_then(Value::as_bool) == Some(true) {
            return Some(Self::Left);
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
        let (terms, lost, left) = match self {
            Self::Terms(terms) => (json!(terms), false, false),
            Self::Lost => (Value::Null, true, false),
            Self::Left => (Value::Null, false, true),
        };
        json!({ "generation": generation, "primary_terms": terms, "lost": lost, "left": left })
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

/// Why the cluster gave no answer the guard can use.
#[derive(Debug)]
pub(crate) enum Unanswered {
    /// It refused the request itself (a `4xx` other than `408` and `429`:
    /// the role may not, the cluster forbids it), and will again.
    Refused(String),
    /// Anything else: no answer, a `5xx`, an answer that can't be read.
    Failed(String),
}

impl Unanswered {
    fn why(self) -> String {
        let (Unanswered::Refused(why) | Unanswered::Failed(why)) = self;
        why
    }

    /// The error of a staging or a seed that needed the terms: the
    /// generation has the loading settings, and can't be judged without them.
    pub(crate) fn into_error(self, index: &str) -> SinkError {
        let way_out = match &self {
            Unanswered::Refused(_) => {
                "The read needs cluster:monitor/state: grant it, or set `backfill_tuning = false` \
                 on the sink, which builds the index again without it"
            }
            Unanswered::Failed(_) => "It is read again at the next try",
        };
        let why = self.why();
        SinkError::Read(format!(
            "could not read the primary terms of {index}, which loads with \
             index.translog.durability = async, so whether a restarted shard lost writes is \
             unknown and it is not seeded: {why}. {way_out}"
        ))
    }
}

/// What staging does about an existing unseeded generation's settings.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Judged {
    /// It keeps the settings it has, which are its configured ones.
    Live,
    /// The marker keeps nothing of it: it may get the loading settings.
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

    /// Send `request` and read its answer's text.
    pub(crate) async fn ask(
        &self,
        request: reqwest::RequestBuilder,
        context: &str,
    ) -> std::result::Result<String, Unanswered> {
        self.ask_with_status(request, context)
            .await
            .map_err(|(_, unanswered)| unanswered)
    }

    /// As [`ask`](Self::ask), an unanswered request with the status the
    /// cluster gave, when it gave one.
    pub(crate) async fn ask_with_status(
        &self,
        request: reqwest::RequestBuilder,
        context: &str,
    ) -> std::result::Result<String, (Option<reqwest::StatusCode>, Unanswered)> {
        let failed = |error: reqwest::Error| {
            let unanswered = Unanswered::Failed(request_error(context, error).to_string());
            (None, unanswered)
        };
        let response = self.maybe_auth(request).send().await.map_err(failed)?;
        let status = response.status();
        let text = response.text().await.map_err(failed)?;
        let why = || format!("{context}: HTTP {status}: {text}");
        if status.is_success() {
            Ok(text)
        } else if status.is_client_error()
            && !matches!(
                status,
                reqwest::StatusCode::REQUEST_TIMEOUT | reqwest::StatusCode::TOO_MANY_REQUESTS
            )
        {
            Err((Some(status), Unanswered::Refused(why())))
        } else {
            Err((Some(status), Unanswered::Failed(why())))
        }
    }

    /// `index`'s shards now.
    pub(crate) async fn shards(&self, index: &str) -> std::result::Result<Shards, Unanswered> {
        let url = format!(
            "{}/_cluster/state/metadata,routing_table/{index}?filter_path=\
             metadata.indices.*.primary_terms,\
             routing_table.indices.*.shards.*.primary,\
             routing_table.indices.*.shards.*.state",
            self.base_url
        );
        let text = self
            .ask(self.client.get(&url), "reading the cluster state failed")
            .await?;
        serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|state| Shards::read(&state, index))
            .ok_or_else(|| {
                Unanswered::Failed(format!(
                    "the cluster state names no primary term for {index}: {text}"
                ))
            })
    }

    /// `index`'s live `index.translog.durability`, when it sets one.
    async fn durability(&self, index: &str) -> Result<Option<String>> {
        let url = format!("{}/{index}/_settings/{DURABILITY}", self.base_url);
        let text = self
            .ask(self.client.get(&url), "translog durability lookup failed")
            .await
            .map_err(|none| SinkError::Read(none.why()))?;
        let body: Value = serde_json::from_str(&text).map_err(|error| {
            SinkError::Read(format!("failed to parse the translog durability: {error}"))
        })?;
        Ok(body
            .get(index)
            .and_then(|entry| entry.pointer("/settings/index/translog/durability"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    async fn put_settings(
        &self,
        index: &str,
        settings: &Value,
    ) -> std::result::Result<(), Unanswered> {
        let url = format!("{}/{index}/_settings", self.base_url);
        let request = self
            .client
            .put(&url)
            .header("Content-Type", "application/json")
            .json(settings);
        self.ask(request, "index settings update failed").await?;
        debug!(index, %settings, "set index settings");
        Ok(())
    }

    /// Commit everything written to `index` so far. A flush OpenSearch
    /// answers `200` can still have failed on a shard, which is a failure.
    async fn flush(&self, index: &str) -> std::result::Result<(), Unanswered> {
        let url = format!("{}/{index}/_flush", self.base_url);
        let text = self.ask(self.client.post(&url), "flush failed").await?;
        let failed = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|body| body.pointer("/_shards/failed").and_then(Value::as_u64));
        match failed {
            Some(0) => Ok(()),
            _ => Err(Unanswered::Failed(format!(
                "flush failed on a shard of {index}: {text}"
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

    /// Give `index`, which the marker keeps no baseline for, the loading
    /// settings: the baseline first, so no write is ever acknowledged under
    /// them without one. `None` when it stays as it is, which costs only the
    /// tuning: a request the guard or the seed needs is refused (each with a
    /// warning naming it), the cluster refuses the settings, the index has
    /// an `async` durability its configuration doesn't name, or a primary
    /// isn't active yet.
    pub(crate) async fn enter_loading(
        &self,
        index: &str,
        hash_alias: &str,
        generation: u64,
        options: &IndexOptions,
    ) -> Result<Option<Vec<u64>>> {
        let shards = match self.shards(index).await {
            Ok(shards) => shards,
            Err(Unanswered::Refused(why)) => {
                warn!(
                    index,
                    %why,
                    "backfill_tuning needs cluster:monitor/state to notice a shard that restarted \
                     while its index loads; this index is backfilled with its configured settings"
                );
                return Ok(None);
            }
            Err(Unanswered::Failed(why)) => {
                return Err(SinkError::Read(format!(
                    "{why}; `backfill_tuning = false` on the sink skips this read"
                )));
            }
        };
        if !shards.active {
            info!(
                index,
                "a primary shard is not active yet; the index is backfilled with its configured \
                 settings"
            );
            return Ok(None);
        }
        if !configured_async(options) && self.durability(index).await?.as_deref() == Some("async") {
            info!(
                index,
                "the index has index.translog.durability = async, which its index_settings do not \
                 name (an index template?); backfill_tuning leaves its settings as they are"
            );
            return Ok(None);
        }
        // The seed flushes, and a seed that may not would never land: asked
        // here, while the index holds nothing unflushed and nothing is tuned.
        match self.flush(index).await {
            Ok(()) => {}
            Err(Unanswered::Refused(why)) => {
                warn!(
                    index,
                    %why,
                    "backfill_tuning needs indices:admin/flush on flusso's indexes to seed an \
                     index that loaded; this index is backfilled with its configured settings"
                );
                return Ok(None);
            }
            Err(Unanswered::Failed(why)) => return Err(SinkError::Write(why)),
        }
        let baseline = Baseline::Terms(shards.terms.clone());
        self.update_loading(hash_alias, generation, Some(&baseline))
            .await?;
        if !self
            .put_loading(index, hash_alias, generation, options)
            .await?
        {
            return Ok(None);
        }
        debug!(index, terms = ?shards.terms, "the generation loads");
        Ok(Some(shards.terms))
    }

    /// Put the loading settings on `index`, whose baseline the marker keeps.
    /// `false` when the cluster refuses them (a setting it forbids, a rule
    /// on the replica count): OpenSearch refuses a settings update whole, so
    /// the index has its configured settings, the baseline is cleared and it
    /// is backfilled as it is.
    async fn put_loading(
        &self,
        index: &str,
        hash_alias: &str,
        generation: u64,
        options: &IndexOptions,
    ) -> Result<bool> {
        let why = match self.put_settings(index, &loading_settings(options)).await {
            Ok(()) => return Ok(true),
            Err(Unanswered::Failed(why)) => return Err(SinkError::Write(why)),
            Err(Unanswered::Refused(why)) => why,
        };
        if !configured_async(options) && self.durability(index).await?.as_deref() == Some("async") {
            return Err(SinkError::Write(format!(
                "{why}, and {index} has index.translog.durability = async"
            )));
        }
        self.update_loading(hash_alias, generation, None).await?;
        warn!(
            index,
            %why,
            "the cluster refuses the settings backfill_tuning loads an index with; this index is \
             backfilled with its configured settings (`backfill_tuning = false` on the sink stops \
             the attempt)"
        );
        Ok(false)
    }

    /// Whether the generation reads see, `index`, may still get the loading
    /// settings: only one provably untouched, with no backfill checkpoint
    /// (`walked`) and no document, as a first generation is when the staging
    /// that created it failed before its baseline was recorded. Anything
    /// that holds documents is what readers rely on (a live-only index, one
    /// keeping a gap), and so is one whose count can't be read. An empty
    /// one keeping a gap passes: the reindex of its rebuild restores it.
    pub(crate) async fn untouched(&self, index: &str, walked: bool) -> bool {
        if walked {
            return false;
        }
        let url = format!("{}/{index}/_count", self.base_url);
        let count = match self
            .ask(self.client.get(&url), "document count failed")
            .await
        {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|body| body.get("count").and_then(Value::as_u64)),
            Err(none) => {
                debug!(index, why = %none.why(), "could not count the generation's documents");
                None
            }
        };
        count == Some(0)
    }

    /// Give `index` its configured settings, with no flush: for a generation
    /// the marker leaves, which reads may still see.
    pub(crate) async fn restore_settings(&self, index: &str, options: &IndexOptions) -> Result<()> {
        self.put_settings(index, &live_settings(options))
            .await
            .map_err(|none| SinkError::Write(none.why()))
    }

    /// Give `index` its configured settings, then flush: everything written
    /// before is committed, everything after is written under the configured
    /// durability.
    async fn leave_loading(&self, index: &str, options: &IndexOptions) -> Result<()> {
        self.restore_settings(index, options).await?;
        self.flush(index).await.map_err(|none| match none {
            Unanswered::Refused(why) => SinkError::Write(format!(
                "{why}; an index that loaded (`backfill_tuning`) is flushed before it is seeded, \
                 which needs indices:admin/flush on flusso's indexes"
            )),
            Unanswered::Failed(why) => SinkError::Write(why),
        })
    }

    /// The one order in which a generation stops loading: its configured
    /// settings, a flush, and only then its terms against `baseline`. Why
    /// its writes may be gone, if they may.
    ///
    /// A run with the option off counts a refused read as lost writes: the
    /// way out of a role that may not read the terms.
    async fn leave_and_compare(
        &self,
        index: &str,
        baseline: &[u64],
        options: &IndexOptions,
    ) -> Result<Option<String>> {
        self.leave_loading(index, options).await?;
        match self.shards(index).await {
            Ok(shards) => Ok(shards.lost_since(baseline)),
            Err(Unanswered::Refused(why)) if !self.backfill_tuning => Ok(Some(why)),
            Err(none) => Err(none.into_error(index)),
        }
    }

    /// The seed's half of the guard, for a generation loading from
    /// `baseline`. Lost writes are [`SinkError::TargetChanged`]; passed, the
    /// marker says the generation left loading ([`Baseline::Left`]) until
    /// the seed's own marker write drops the field.
    pub(crate) async fn finish_loading(
        &self,
        index: &str,
        hash_alias: &str,
        generation: u64,
        baseline: &[u64],
        options: &IndexOptions,
    ) -> Result<()> {
        if let Some(why) = self.leave_and_compare(index, baseline, options).await? {
            return Err(SinkError::TargetChanged(format!(
                "{index} may have lost writes it acknowledged while it loaded with \
                 index.translog.durability = async ({why}); it is not seeded"
            )));
        }
        self.update_loading(hash_alias, generation, Some(&Baseline::Left))
            .await
    }

    /// Decide what staging does about the settings of `index`, an existing
    /// unseeded generation whose marker keeps `baseline` for it.
    ///
    /// The marker alone says whether flusso gave a generation the loading
    /// settings: one with no baseline is never judged by its live settings,
    /// which an index template or an operator may have set.
    ///
    /// A run that gives no loading settings takes them back from a
    /// generation an earlier run left with them, in the seed's order. Lost
    /// writes replace the generation where this run backfills; where it
    /// doesn't, the generation stays (it is all reads have), marked so that
    /// a run that backfills replaces it.
    pub(crate) async fn judge_loading(
        &self,
        index: &str,
        hash_alias: &str,
        generation: u64,
        baseline: Option<Baseline>,
        options: &IndexOptions,
    ) -> Result<Judged> {
        match baseline {
            None if self.loads() => Ok(Judged::Enter),
            None => Ok(Judged::Live),
            Some(Baseline::Lost) if self.backfills => Ok(Judged::Replace(
                "an earlier run found a primary allocated again".to_owned(),
            )),
            Some(Baseline::Lost | Baseline::Left) => Ok(Judged::Live),
            Some(Baseline::Terms(terms)) if self.loads() => {
                let shards = self
                    .shards(index)
                    .await
                    .map_err(|none| none.into_error(index))?;
                if let Some(why) = shards.lost_since(&terms) {
                    return Ok(Judged::Replace(why));
                }
                let loaded = !configured_async(options)
                    && self.durability(index).await?.as_deref() == Some("async");
                if loaded {
                    return Ok(Judged::Loading(terms));
                }
                // A seed or a take-back cut short after its settings left
                // the configured ones on, perhaps before its flush; or
                // `index_settings` name `async`, which hides whether the
                // loading ones are on, so every staging comes here. The
                // loading ones go back, which the cluster may refuse, and a
                // refusal drops the baseline: so what was written under
                // `async` is flushed and compared first, as at a seed.
                self.flush(index)
                    .await
                    .map_err(|none| SinkError::Write(none.why()))?;
                let shards = self
                    .shards(index)
                    .await
                    .map_err(|none| none.into_error(index))?;
                if let Some(why) = shards.lost_since(&terms) {
                    return Ok(Judged::Replace(why));
                }
                if !self
                    .put_loading(index, hash_alias, generation, options)
                    .await?
                {
                    return Ok(Judged::Live);
                }
                Ok(Judged::Loading(terms))
            }
            Some(Baseline::Terms(terms)) => {
                match self.leave_and_compare(index, &terms, options).await? {
                    Some(why) if self.backfills => Ok(Judged::Replace(why)),
                    Some(why) => {
                        warn!(
                            index,
                            %why,
                            "this index may have lost writes it acknowledged while it loaded with \
                             index.translog.durability = async, and this run backfills nothing; it \
                             keeps what it holds until a run that backfills builds it again"
                        );
                        self.update_loading(hash_alias, generation, Some(&Baseline::Lost))
                            .await?;
                        Ok(Judged::Live)
                    }
                    None => {
                        self.update_loading(hash_alias, generation, None).await?;
                        Ok(Judged::Live)
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests;
