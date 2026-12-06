//! The texts this node sends to a tenant's embedding provider (026 FR-063, FR-072, `contracts/provider.md`): the
//! provider's configuration in Group 0 made into a job of [`teseladb_embed::provider`] and its target, run to its end
//! on the engine of the core that asks with [`embed_outbound::embed`].
//!
//! Each core keeps one [`ProviderOutbound`], made at its first request with the node's options
//! (`--embed-provider-allowed-networks` and the FIPS mode, [`configure`]). A request of the indexing takes the
//! provider's `indexingKey` and one of a query its `queryKey`, opened from their sealed form with the cluster's archive
//! key just before each request ([`crate::embed_providers::open`]). The keys are never logged: an error names the
//! provider and the status, never a key.

use std::cell::RefCell;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use teseladb::engine::core::future::make_ready_future;
use teseladb_embed::provider::{
    ApiShape, BatchLimits, ClientConfig, IndexError, Job, KeyChoice, Mode, Outcome, TextResult,
};
use teseladb_meta::embedding_providers::{KeyUse, ProviderApi, ProviderConfig};
use teseladb_tls::Trust;
use teseladb_wire::error::{BAD_VALUE, CommandError, EMBEDDING_PROVIDER_UNAVAILABLE};

use crate::archive_keys::KeyCell;
use crate::embed_outbound::{Endpoint, Network, ProviderOutbound, Target};

/// What every core's client is made with.
#[derive(Clone, Default)]
struct Options {
    allowed: Vec<Network>,
    fips: bool,
    /// The authorities a test trusts in place of the system's ([`trust_for_tests`]).
    trust: Option<Trust>,
    /// Raised by every change, so that a core's client made before is made again.
    generation: u64,
}

static OPTIONS: Mutex<Option<Options>> = Mutex::new(None);

thread_local! {
    /// The client of the core whose thread this is, with the generation of the options it was made with.
    static OUTBOUND: RefCell<Option<(u64, ProviderOutbound)>> = const { RefCell::new(None) };
}

/// Sets the options to `change` of the ones before, one generation later.
fn set(change: impl FnOnce(Options) -> Options) {
    let mut o = OPTIONS.lock().unwrap_or_else(PoisonError::into_inner);
    let before = o.take().unwrap_or_default();
    let generation = before.generation + 1;
    *o = Some(Options { generation, ..change(before) });
}

/// Sets the networks of `--embed-provider-allowed-networks` and the FIPS mode the cores' clients are made with.
pub fn configure(allowed: Vec<Network>, fips: bool) {
    set(|o| Options { allowed, fips, ..o });
}

/// Makes the cores' clients trust `trust` instead of the system's authorities and connect to `allowed`: only the
/// tests of a node, whose local provider has a certificate of a test authority, call it.
#[doc(hidden)]
pub fn trust_for_tests(trust: Trust, allowed: Vec<Network>) {
    set(|o| Options { allowed, fips: false, trust: Some(trust), ..o });
}

/// This core's client, made again when the options changed since.
fn outbound() -> Result<ProviderOutbound, String> {
    let o = OPTIONS.lock().unwrap_or_else(PoisonError::into_inner).clone().unwrap_or_default();
    OUTBOUND.with_borrow_mut(|slot| {
        if let Some((_, out)) = slot.as_ref().filter(|(g, _)| *g == o.generation) {
            return Ok(out.clone());
        }
        let out = match o.trust {
            Some(trust) => ProviderOutbound::with_trust(trust, o.allowed),
            None => ProviderOutbound::new(o.allowed, o.fips)?,
        };
        *slot = Some((o.generation, out.clone()));
        Ok(out)
    })
}

/// What one embedding of texts by a provider names.
#[derive(Clone, Debug)]
pub struct ProviderAsk<'a> {
    /// The tenant whose provider it is.
    pub tenant: u32,
    /// The provider's configuration.
    pub config: &'a ProviderConfig,
    /// The provider's name of the model.
    pub model: &'a str,
    /// The dimensions the index takes.
    pub dimensions: u32,
    /// What the texts are embedded for: it chooses the key.
    pub mode: Mode,
}

/// The client's configuration of `ask`.
///
/// # Errors
///
/// The configuration's endpoint is not one the client reads.
pub fn client_config(ask: &ProviderAsk<'_>) -> Result<(ClientConfig, Target), String> {
    let endpoint = Endpoint::parse(&ask.config.endpoint)?;
    let model_dimensions = ask
        .config
        .models
        .iter()
        .find(|m| m.name == ask.model)
        .map_or(ask.dimensions, |m| m.dimensions);
    let timeout_ms = u64::from(ask.config.timeout_ms);
    let shape = match ask.config.api {
        ProviderApi::WithRerank => ApiShape::WithMode,
        ProviderApi::Plain => ApiShape::Plain,
    };
    let client = ClientConfig {
        shape,
        base_path: endpoint.base_path.clone(),
        model: ask.model.to_owned(),
        dimensions: ask.dimensions,
        model_dimensions,
        limits: BatchLimits {
            max_texts: ask.config.max_batch_texts as usize,
            max_tokens: u64::from(ask.config.max_batch_tokens),
        },
        announced: None,
        timeout_ms,
    };
    let target = Target {
        provider: format!("{}/{}", ask.tenant, ask.config.name),
        endpoint,
        timeout: Duration::from_millis(timeout_ms),
        max_connections: ask.config.max_connections as usize,
    };
    Ok((client, target))
}

/// The vectors the provider of `ask` gives `texts`, one result per text, waiting on this engine thread for the job to
/// end; with `deadline`, the job fails as unavailable once no answer can come by then.
///
/// # Errors
///
/// The error of the whole job: the request was not sent, the provider refused it, or no answer came in time.
pub fn embed(
    keys: Option<&KeyCell>,
    ask: &ProviderAsk<'_>,
    texts: Vec<String>,
    deadline: Option<Duration>,
) -> Result<Vec<TextResult>, IndexError> {
    embed_keyed(keys, ask, texts, deadline, None)
}

/// [`embed`] with the provider's `queryKey` whatever the mode: the texts of `embed()` of the SQL, which go out in
/// the mode the statement names (`contracts/provider.md`, «Formas de la API»).
///
/// # Errors
///
/// What [`embed`] answers.
pub fn embed_with_query_key(
    keys: Option<&KeyCell>,
    ask: &ProviderAsk<'_>,
    texts: Vec<String>,
    deadline: Option<Duration>,
) -> Result<Vec<TextResult>, IndexError> {
    embed_keyed(keys, ask, texts, deadline, Some(KeyChoice::Query))
}

/// [`embed`] with the key `fixed` names, or without it the one each request's mode takes.
fn embed_keyed(
    keys: Option<&KeyCell>,
    ask: &ProviderAsk<'_>,
    texts: Vec<String>,
    deadline: Option<Duration>,
    fixed: Option<KeyChoice>,
) -> Result<Vec<TextResult>, IndexError> {
    embed_with(ask, texts, deadline, key_opener(keys, ask, fixed))
}

/// What opens the key of each request of `ask`: the one `fixed` names, or without it the one the request takes.
fn key_opener(
    keys: Option<&KeyCell>,
    ask: &ProviderAsk<'_>,
    fixed: Option<KeyChoice>,
) -> impl Fn(KeyChoice) -> Result<Vec<u8>, String> + Send + 'static {
    let (tenant, provider) = (ask.tenant, ask.config.name.clone());
    let sealed = (ask.config.indexing_key.clone(), ask.config.query_key.clone());
    let keys = keys.cloned();
    move |k: KeyChoice| {
        let (sealed, using) = match fixed.unwrap_or(k) {
            KeyChoice::Indexing => (&sealed.0, KeyUse::Indexing),
            KeyChoice::Query => (&sealed.1, KeyUse::Query),
        };
        let sealed =
            sealed.as_ref().ok_or_else(|| format!("provider {provider} has no such key"))?;
        let keys = keys.as_ref().ok_or_else(|| "this node holds no archive key".to_owned())?;
        crate::embed_providers::open(keys, (tenant, &provider, using), sealed)
    }
}

/// Runs `job` against `target` on the core's own client, waiting on this engine thread for it to end.
fn run_job(
    target: Target,
    open: impl Fn(KeyChoice) -> Result<Vec<u8>, String> + Send + 'static,
    job: Job,
) -> Outcome {
    // The client is the core's own, taken on the shard that runs the job.
    crate::outbound::call(move || match outbound() {
        Ok(out) => crate::embed_outbound::embed(out, target, open, job),
        Err(why) => make_ready_future(Outcome::Failed(IndexError::NotSent(why))),
    })
    .unwrap_or_else(|why| Outcome::Failed(IndexError::NotSent(why)))
}

/// The scores of a rerank by a provider: one per text, and the tokens its answers declared.
#[derive(Clone, Debug, PartialEq)]
pub struct ProviderScores {
    /// One score per text, in their order.
    pub scores: Vec<f64>,
    /// The tokens the answers declared, which `embedTokensPerSecond` counts.
    pub tokens: u64,
}

/// The scores the rerank model of `ask` gives `texts` against `query` (026 FR-086, `contracts/rerank.md`): `POST
/// <endpoint>/v1/rerank` with the provider's `queryKey`, in the batches and with the retries and checks of the
/// embeddings, until `deadline` from now.
///
/// # Errors
///
/// `EmbeddingProviderUnavailable` with the reason when the job fails or a score is missing, `BadValue` when the
/// provider refuses a text.
pub fn rerank(
    keys: Option<&KeyCell>,
    ask: &ProviderAsk<'_>,
    query: &str,
    texts: &[&str],
    deadline: Duration,
) -> Result<ProviderScores, CommandError> {
    rerank_with(ask, query, texts, deadline, key_opener(keys, ask, Some(KeyChoice::Query)))
}

/// [`rerank`] with each request's key from `open`.
///
/// # Errors
///
/// What [`rerank`] answers.
pub(crate) fn rerank_with(
    ask: &ProviderAsk<'_>,
    query: &str,
    texts: &[&str],
    deadline: Duration,
    open: impl Fn(KeyChoice) -> Result<Vec<u8>, String> + Send + 'static,
) -> Result<ProviderScores, CommandError> {
    let unavailable = |why: String| {
        CommandError::new(
            EMBEDDING_PROVIDER_UNAVAILABLE,
            format!("rerank model {} of provider {}: {why}", ask.model, ask.config.name),
        )
    };
    let (client, target) = client_config(ask).map_err(unavailable)?;
    let now = crate::embed_outbound::now_ms();
    let deadline_ms = now.saturating_add(u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX));
    let owned = texts.iter().map(|t| (*t).to_owned()).collect();
    let job =
        teseladb_embed::provider::rerank::job(client, query.to_owned(), owned, Some(deadline_ms));
    let (results, tokens) = match run_job(target, open, job) {
        Outcome::Embedded { results, tokens } => (results, tokens),
        Outcome::Failed(e) => return Err(unavailable(describe(&e))),
    };
    if results.len() != texts.len() {
        return Err(unavailable(format!(
            "{} scores came back for {} texts",
            results.len(),
            texts.len()
        )));
    }
    let mut scores = Vec::with_capacity(results.len());
    for r in &results {
        match (r, teseladb_embed::provider::rerank::score_of(r)) {
            (_, Ok(s)) => scores.push(s),
            (TextResult::Rejected(_), Err(why)) => {
                return Err(CommandError::new(
                    BAD_VALUE,
                    format!("rerank model {} refused a text: {why}", ask.model),
                ));
            }
            (TextResult::Vector(_) | TextResult::Score(_), Err(why)) => {
                return Err(unavailable(why));
            }
        }
    }
    Ok(ProviderScores { scores, tokens })
}

/// [`embed`] with each request's key from `open`.
///
/// # Errors
///
/// What [`embed`] answers.
pub(crate) fn embed_with(
    ask: &ProviderAsk<'_>,
    texts: Vec<String>,
    deadline: Option<Duration>,
    open: impl Fn(KeyChoice) -> Result<Vec<u8>, String> + Send + 'static,
) -> Result<Vec<TextResult>, IndexError> {
    let (client, target) = client_config(ask).map_err(IndexError::NotSent)?;
    let now = crate::embed_outbound::now_ms();
    let deadline_ms =
        deadline.map(|d| now.saturating_add(u64::try_from(d.as_millis()).unwrap_or(u64::MAX)));
    let job = Job::new(client, ask.mode, texts, deadline_ms);
    match run_job(target, open, job) {
        Outcome::Embedded { results, .. } => Ok(results),
        Outcome::Failed(e) => Err(e),
    }
}

/// The vector of a query's `text` from the provider of `ask` (026 FR-039, FR-072), within the provider's
/// `timeoutMillis`.
///
/// # Errors
///
/// `EmbeddingProviderUnavailable` with the reason when the job fails, `BadValue` when the provider refuses the text.
pub fn query(
    keys: Option<&KeyCell>,
    ask: &ProviderAsk<'_>,
    text: &str,
) -> Result<Vec<f32>, CommandError> {
    let deadline = Duration::from_millis(u64::from(ask.config.timeout_ms));
    let unavailable = |why: String| {
        CommandError::new(
            EMBEDDING_PROVIDER_UNAVAILABLE,
            format!("embedding model {} of provider {}: {why}", ask.model, ask.config.name),
        )
    };
    let results = embed(keys, ask, vec![text.to_owned()], Some(deadline))
        .map_err(|e| unavailable(describe(&e)))?;
    match results.into_iter().next() {
        Some(TextResult::Vector(v)) => Ok(v),
        Some(TextResult::Rejected(why)) => Err(CommandError::new(
            BAD_VALUE,
            format!("embedding model {} refused the query's text: {why}", ask.model),
        )),
        Some(TextResult::Score(_)) | None => Err(unavailable("no vector came back".to_owned())),
    }
}

/// The vectors of the texts of `embed()` of a statement from the provider of `ask` (026 FR-056), in the mode of `ask`
/// with the provider's `queryKey`, within its `timeoutMillis`: one after the other in `out`.
///
/// # Errors
///
/// `EmbeddingProviderUnavailable` with the reason when the job fails or a vector is missing, `BadValue` when the
/// provider refuses a text.
pub fn statement(
    keys: Option<&KeyCell>,
    ask: &ProviderAsk<'_>,
    texts: &[&str],
    out: &mut Vec<f32>,
) -> Result<(), CommandError> {
    let deadline = Duration::from_millis(u64::from(ask.config.timeout_ms));
    let unavailable = |why: String| {
        CommandError::new(
            EMBEDDING_PROVIDER_UNAVAILABLE,
            format!("embedding model {} of provider {}: {why}", ask.model, ask.config.name),
        )
    };
    let owned = texts.iter().map(|t| (*t).to_owned()).collect();
    let results = embed_with_query_key(keys, ask, owned, Some(deadline))
        .map_err(|e| unavailable(describe(&e)))?;
    if results.len() != texts.len() {
        return Err(unavailable(format!(
            "{} vectors came back for {} texts",
            results.len(),
            texts.len()
        )));
    }
    for r in results {
        match r {
            TextResult::Vector(v) => out.extend_from_slice(&v),
            TextResult::Score(_) => {
                return Err(unavailable("a score came back for a vector".to_owned()));
            }
            TextResult::Rejected(why) => {
                return Err(CommandError::new(
                    BAD_VALUE,
                    format!("embedding model {} refused a text: {why}", ask.model),
                ));
            }
        }
    }
    Ok(())
}

/// The text of `e` for a client: the provider's status and detail, never a request or a key.
#[must_use]
pub fn describe(e: &IndexError) -> String {
    match e {
        IndexError::Refused { status, detail } => {
            format!("the provider refused with {status}: {detail}")
        }
        IndexError::Redirect { status } => format!("the provider redirected with {status}"),
        IndexError::BadResponse(r) => format!("the provider's answer was refused: {r:?}"),
        IndexError::Unavailable(why) => format!("the provider did not answer in time: {why}"),
        IndexError::NotSent(why) => format!("nothing was sent to the provider: {why}"),
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
