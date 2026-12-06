//! The embedding of a query text on the coordinator (026 FR-039, `contracts/embed-index.md`, «Consulta»).
//!
//! `$vectorSearch` with `query` and the `vectorSearch` operator of `$search` with text hand their text here once, on
//! the core that coordinates the query, and the vector goes to the ranges with the query (011 FR-017). The model is
//! the one the index pins for the field (FR-017): the pin names its version and the SHA-256 of its file, and this
//! node's copy of Group 0 has to have that model `READY` with that file.
//!
//! What each level does on this node:
//!
//! - Level 1, the static model, runs on the core itself with [`teseladb_embed::query`], microseconds per text, over
//!   this node's copy of the pinned file ([`embed_models::static_model`]), which carries the whole tokenizer
//!   (`contracts/model-catalog.md`, «Tensores de cada ejecutor»). A text longer than the model is refused with
//!   `BadValue` instead of cut; an index of fewer dimensions than the model, one of its Matryoshka dimensions, takes
//!   the first ones normalized again ([`teseladb_embed::query::cut_dimensions`]), and any other number of dimensions
//!   is `EmbeddingDimensionMismatch`. A node that does not hold the copy yet answers `EmbeddingModelNotReady`, and so
//!   does a built-in model while the binary carries no table (026 T061).
//! - Level 2 runs on this node's inference threads, in their queue of queries ([`crate::embed_infer`]), within the
//!   query's deadline, and its vector goes to the core's cache as any other; threads that cannot take the text, or
//!   take it too late, answer `EmbeddingInferenceUnavailable` (FR-085).
//! - Level 3, a model of the tenant's provider that the index pins by name, asks the provider with its `queryKey`
//!   and the query mode ([`embed_provided`], [`crate::embed_provider`]); a tenant without a provider of the model,
//!   or a provider that does not answer, gives `EmbeddingProviderUnavailable` with the reason.
//!
//! Each core keeps the vectors it embedded in its own [`QueryCache`] (FR-040, T103), keyed by the tenant, the pinned
//! model's identity (name, version and SHA-256 of its file), the dimensions, the query mode and the SHA-256 of the
//! text, so that the same query on the same core does not embed again and a tenant never hits another's entry. The
//! cache lives in the core's thread and is bounded by `--embed-query-cache-bytes` ([`set_capacity`]); its hits and
//! bytes go to `teseladb_embed_query_cache_hits_total` and `teseladb_embed_query_cache_bytes`. A failed embedding is
//! not kept. The key of a provider's model names the provider, the model and the version of the provider's
//! configuration, which Group 0 raises with every change, so [`key_of`] gives none for it and [`embed_provided`]
//! makes it from the configuration it reads.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use teseladb_embed::cache::{EmbedMode, ModelIdentity, QueryCache, QueryKey};
use teseladb_embed::provider::Mode;
use teseladb_embed::query::{QueryEmbedError, QueryScratch};
use teseladb_embed::static_model::kernels::RowSums;
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKey, ModelLevel, ModelSource, ModelState,
};
#[cfg(doc)]
use teseladb_meta::embedding_providers::EmbeddingProviders;
use teseladb_meta::embedding_providers::ProviderConfig;
use teseladb_meta::indexes::SearchModelPin;
use teseladb_search::definition::PROVIDER_DEFAULT_DIMENSIONS;
use teseladb_wire::commands::{EmbeddedQuery, QueryToEmbed};
use teseladb_wire::error::{
    BAD_VALUE, CommandError, EMBEDDING_DIMENSION_MISMATCH, EMBEDDING_INFERENCE_UNAVAILABLE,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_MODEL_REJECTED,
    EMBEDDING_PROVIDER_UNAVAILABLE,
};

use crate::embed_provider::ProviderAsk;
use crate::{embed_metrics, embed_models};

/// How long a query text of a model of level 2 waits for the inference threads when its caller gives no deadline.
const QUERY_WAIT: Duration = Duration::from_secs(30);

/// `--embed-query-cache-bytes` by default: 16 MiB per core (`contracts/options-metrics.md`).
const DEFAULT_CAPACITY: u64 = 16 << 20;

/// The bytes of each core's cache, `--embed-query-cache-bytes`.
static CAPACITY: AtomicU64 = AtomicU64::new(DEFAULT_CAPACITY);

thread_local! {
    /// The cache of the core whose thread this is, made at its first query.
    static CACHE: RefCell<Option<QueryCache>> = const { RefCell::new(None) };
}

/// Sets the bytes of each core's cache (`--embed-query-cache-bytes`); a core's cache takes it at its next query.
pub fn set_capacity(bytes: u64) {
    CAPACITY.store(bytes, Ordering::Relaxed);
}

/// The core this thread is, for the series of its cache; 0 on a thread that is not a shard's.
fn core() -> usize {
    teseladb_io::engine::wait::this_shard().map_or(0, |s| s as usize)
}

/// The key of `ask` in a core's cache: `None` for a model the index does not pin, a provider's.
#[must_use]
pub fn key_of(ask: &QueryToEmbed<'_>) -> Option<QueryKey> {
    let pin = pin_of(ask).filter(|p| !p.is_provider())?;
    let model =
        ModelIdentity::Cluster { name: pin.name.clone(), version: pin.version, sha256: pin.sha256 };
    // A field without `numDimensions` takes the model's: 0 names them in the key.
    let dimensions = ask.field.dimensions.and_then(|d| u32::try_from(d).ok()).unwrap_or(0);
    Some(QueryKey::new(ask.tenant, model, dimensions, EmbedMode::Query, &ask.text.text))
}

/// The vector of `key` from this core's cache, or the one `embed` gives, kept for the next query, in a cache of
/// `--embed-query-cache-bytes`.
///
/// # Errors
///
/// What `embed` answers; the error is not kept.
pub fn cached(
    key: QueryKey,
    embed: impl FnOnce() -> Result<Vec<f32>, CommandError>,
) -> Result<EmbeddedQuery, CommandError> {
    cached_with(CAPACITY.load(Ordering::Relaxed), key, embed)
}

/// [`cached`] in a cache of `capacity` bytes.
///
/// # Errors
///
/// What `embed` answers.
pub fn cached_with(
    capacity: u64,
    key: QueryKey,
    embed: impl FnOnce() -> Result<Vec<f32>, CommandError>,
) -> Result<EmbeddedQuery, CommandError> {
    let core = core();
    let hit = CACHE.with_borrow_mut(|c| {
        let cache = c.get_or_insert_with(|| QueryCache::new(capacity));
        if cache.capacity() != capacity {
            cache.set_capacity(capacity);
        }
        cache.get(&key).map(<[f32]>::to_vec)
    });
    if let Some(vector) = hit {
        embed_metrics::query_cache_hit(core);
        return Ok(EmbeddedQuery { vector, cache_hit: true });
    }
    // Outside the borrow: embedding a query may wait for core 0, and another query of this core may run meanwhile.
    let vector = embed()?;
    let bytes = CACHE.with_borrow_mut(|c| {
        let cache = c.get_or_insert_with(|| QueryCache::new(capacity));
        cache.insert(key, vector.clone());
        cache.bytes()
    });
    embed_metrics::set_query_cache_bytes(core, bytes);
    Ok(EmbeddedQuery { vector, cache_hit: false })
}

/// The entries and bytes this core's cache holds.
#[must_use]
pub fn held() -> (usize, u64) {
    CACHE.with_borrow(|c| c.as_ref().map_or((0, 0), |c| (c.len(), c.bytes())))
}

/// The vector of `ask`: from this core's cache, or embedded with the catalog `models` gives and kept there once
/// `admit` lets it (the tenant's `embedTokensPerSecond`, 026 FR-071): a vector the cache has costs no tokens.
///
/// # Errors
///
/// What [`embed_missed`] and `admit` answer, and an error of `models`.
pub fn embed(
    ask: &QueryToEmbed<'_>,
    models: impl FnOnce() -> Result<EmbeddingModels, CommandError>,
    admit: impl FnOnce() -> Result<(), CommandError>,
) -> Result<EmbeddedQuery, CommandError> {
    embed_until(ask, models, admit, Instant::now() + QUERY_WAIT)
}

/// [`embed`] within the deadline of the query's operation, which a text of a model of level 2 waits for at most on
/// the inference threads (026 FR-085).
///
/// # Errors
///
/// What [`embed`] answers.
pub fn embed_until(
    ask: &QueryToEmbed<'_>,
    models: impl FnOnce() -> Result<EmbeddingModels, CommandError>,
    admit: impl FnOnce() -> Result<(), CommandError>,
    deadline: Instant,
) -> Result<EmbeddedQuery, CommandError> {
    let missed = || {
        admit()?;
        embed_missed_until(&models()?, ask, deadline)
    };
    match key_of(ask) {
        Some(key) => cached(key, missed),
        None => missed().map(|vector| EmbeddedQuery { vector, cache_hit: false }),
    }
}

/// Whether the model of `ask`'s field is one of its tenant's provider ([`SearchModelPin::provider`]), which
/// [`embed_provided`] embeds.
#[must_use]
pub fn is_provided(ask: &QueryToEmbed<'_>) -> bool {
    pin_of(ask).is_some_and(SearchModelPin::is_provider)
}

/// The dimensions a provider's vector of `ask` takes: the field's, or the default of a provider's model.
fn provider_dimensions(ask: &QueryToEmbed<'_>) -> u32 {
    let asked = ask.field.dimensions.unwrap_or(PROVIDER_DEFAULT_DIMENSIONS);
    u32::try_from(asked).unwrap_or(0)
}

/// The vector of `ask`, whose model is one of its tenant's provider (026 FR-039, FR-072): from this core's cache, or
/// asked of `provider`, the tenant's provider that has the model, by `send`, in the query mode, once `admit` lets it
/// ([`EmbeddingProviders::with_model`] finds it). The key
/// of the cache names the provider, the model and the version of the provider's configuration, so a configuration that
/// changes never answers with a vector of the one before.
///
/// # Errors
///
/// `EmbeddingProviderUnavailable` when the tenant has no provider of the model, and what `admit` and `send` answer.
pub fn embed_provided(
    ask: &QueryToEmbed<'_>,
    provider: Option<&ProviderConfig>,
    admit: impl FnOnce() -> Result<(), CommandError>,
    send: impl FnOnce(&ProviderAsk<'_>, &str) -> Result<Vec<f32>, CommandError>,
) -> Result<EmbeddedQuery, CommandError> {
    let name = ask.field.catalog_name();
    let Some(config) = provider else {
        return Err(provider_unavailable(name));
    };
    let dimensions = provider_dimensions(ask);
    let model = ModelIdentity::Provider {
        provider: config.name.clone(),
        model: name.to_owned(),
        config_version: config.version,
    };
    let key = QueryKey::new(ask.tenant, model, dimensions, EmbedMode::Query, &ask.text.text);
    let provider =
        ProviderAsk { tenant: ask.tenant, config, model: name, dimensions, mode: Mode::Query };
    cached(key, || {
        admit()?;
        send(&provider, &ask.text.text)
    })
}

/// The tokens of `ask`'s text, which its tenant's `embedTokensPerSecond` counts (026 FR-071): with the tokenizer of
/// the pinned model's copy on this node, or the words between spaces without one.
#[must_use]
pub fn tokens_of(ask: &QueryToEmbed<'_>) -> u64 {
    let text = &ask.text.text;
    let words = || text.split_whitespace().count() as u64;
    let Some(loaded) = pin_of(ask).and_then(|p| embed_models::static_model(&p.sha256)) else {
        return words();
    };
    let Ok(tokenizer) = loaded.model().tokenizer(loaded.bytes()) else { return words() };
    let mut scratch = teseladb_embed::tokenizer::stream::Scratch::new();
    let mut stream = tokenizer.stream(text, &mut scratch);
    loop {
        if let teseladb_embed::tokenizer::stream::Progress::Done(summary) =
            stream.step(&tokenizer, usize::MAX, &mut |_| {})
        {
            return summary.tokens as u64;
        }
    }
}

/// The pin of the model of `ask`'s field among the index's: the default model's alias reads the static model's.
#[must_use]
pub fn pin_of<'a>(ask: &QueryToEmbed<'a>) -> Option<&'a SearchModelPin> {
    let name = ask.field.catalog_name();
    ask.pins.iter().find(|p| p.name == name)
}

/// The vector of `ask` when the core's cache does not have it, with the catalog `models` of this node's copy of
/// Group 0.
///
/// # Errors
///
/// `EmbeddingModelNotFound` when the index pins no model for the field or the catalog lost the pinned one,
/// `EmbeddingModelNotReady` when it is not `READY` or this node cannot run its tokenizer, and the errors of the levels
/// that do not run on this node yet.
pub fn embed_missed(
    models: &EmbeddingModels,
    ask: &QueryToEmbed<'_>,
) -> Result<Vec<f32>, CommandError> {
    embed_missed_until(models, ask, Instant::now() + QUERY_WAIT)
}

/// [`embed_missed`] within `deadline`.
///
/// # Errors
///
/// What [`embed_missed`] answers.
pub fn embed_missed_until(
    models: &EmbeddingModels,
    ask: &QueryToEmbed<'_>,
    deadline: Instant,
) -> Result<Vec<f32>, CommandError> {
    let name = ask.field.catalog_name();
    let Some(pin) = pin_of(ask) else {
        let provided = models.provider_models.get(&ask.tenant).is_some_and(|n| n.contains(name));
        return Err(match provided {
            true => provider_unavailable(name),
            false => CommandError::new(
                EMBEDDING_MODEL_NOT_FOUND,
                format!("the index pins no embedding model {name} for field {}", ask.field.source),
            ),
        });
    };
    if pin.is_provider() {
        // A provider's model is asked of the provider ([`embed_provided`]), never of the catalog.
        return Err(provider_unavailable(name));
    }
    let entry = pinned_entry(models, pin)?;
    match entry.level {
        ModelLevel::Static => embed_static(entry, ask),
        ModelLevel::Encoder => embed_encoded(entry, ask, deadline),
        ModelLevel::Provider => Err(provider_unavailable(&entry.name)),
    }
}

/// The terms of `ask`'s text with their weights, for the `sparse` operator of `$search` over a field of a sparse
/// model of level 2 (026 FR-095, `contracts/embed-index.md`, «Vector disperso»): the text tokenized with the
/// tokenizer of this node's copy of the model file, without its special tokens and cut to the model's `maxTokens`,
/// and each distinct token's weight taken from the file's table of query weights. No model runs.
///
/// # Errors
///
/// `EmbeddingModelNotFound` when the index pins no model for the field or the catalog lost it,
/// `EmbeddingModelNotReady` when it is not `READY` or this node does not hold its copy, `EmbeddingModelRejected` when
/// the file has no table or tokenizer this node reads.
pub fn sparse_terms(
    models: &EmbeddingModels,
    ask: &QueryToEmbed<'_>,
) -> Result<Vec<(String, f32)>, CommandError> {
    let name = ask.field.catalog_name();
    let Some(pin) = pin_of(ask).filter(|p| !p.is_provider()) else {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_FOUND,
            format!("the index pins no sparse model {name} for field {}", ask.field.source),
        ));
    };
    let entry = pinned_entry(models, pin)?;
    let Some(prepared) = crate::embed_prepare::prepared(&entry.sha256) else {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!(
                "embedding model {name} cannot weigh queries on this node: it does not hold its copy"
            ),
        ));
    };
    let max_tokens = usize::try_from(entry.max_tokens).unwrap_or(usize::MAX);
    let text = ask.text.text.as_str();
    prepared
        .with_file_model(|file, _| {
            use teseladb_embed::encoder::file_tokenizer::{FileTokenizer, merges_of};
            let table = teseladb_embed::sparse::query_weights(file)?;
            let merges = merges_of(file)?;
            let tokenizer = FileTokenizer::new(file, merges.as_ref())?;
            Ok(teseladb_embed::sparse::query_terms(&tokenizer, max_tokens, &table, text))
        })
        .map_err(|why: String| {
            CommandError::new(EMBEDDING_MODEL_REJECTED, format!("embedding model {name}: {why}"))
        })
}

/// The vector of `ask`'s text with the model of level 2 of `entry`, on this node's inference threads in the queue of
/// queries, within `deadline` (026 FR-085).
fn embed_encoded(
    entry: &ModelEntry,
    ask: &QueryToEmbed<'_>,
    deadline: Instant,
) -> Result<Vec<f32>, CommandError> {
    let dimensions = ask.field.dimensions.and_then(|d| u32::try_from(d).ok());
    let infer = crate::embed_infer::InferAsk {
        queue: crate::inference_pool::QueueKind::Query,
        tenant: ask.tenant,
        model: &entry.name,
        sha256: entry.sha256,
        role: teseladb_embed::encoder::input::Role::Query,
        dimensions,
        deadline,
    };
    let texts = vec![ask.text.text.clone()];
    let mut out = crate::embed_infer::embed(&infer, texts).map_err(|e| e.into_command())?;
    encoded_vector(&entry.name, out.pop())
}

/// The dense vector of one text's output of the encoder of model `name`.
pub(crate) fn encoded_vector(
    name: &str,
    out: Option<teseladb_embed::encoder::job::TextOutput>,
) -> Result<Vec<f32>, CommandError> {
    use teseladb_embed::encoder::job::Embedding;
    match out.map(|o| o.result) {
        Some(Ok(Embedding::Dense(v))) => Ok(v),
        Some(Ok(Embedding::Sparse(_))) => Err(CommandError::new(
            BAD_VALUE,
            format!("embedding model {name} gives the weights of terms, not a vector"),
        )),
        Some(Ok(Embedding::Score(_))) => Err(CommandError::new(
            BAD_VALUE,
            format!("embedding model {name} scores pairs of texts, not a vector"),
        )),
        Some(Err(why)) => Err(CommandError::new(
            BAD_VALUE,
            format!("embedding model {name} gives no vector: {why}"),
        )),
        None => Err(CommandError::new(
            EMBEDDING_INFERENCE_UNAVAILABLE,
            format!("embedding model {name} gave no output"),
        )),
    }
}

/// The kernel of the row sums of this CPU, chosen once.
pub(crate) fn kernel() -> RowSums {
    static KERNEL: OnceLock<RowSums> = OnceLock::new();
    *KERNEL.get_or_init(RowSums::detect)
}

thread_local! {
    /// The buffers of the queries this core embeds, kept from one query to the next.
    static SCRATCH: RefCell<QueryScratch> = RefCell::new(QueryScratch::default());
}

/// The vector of `ask`'s text with the static model of `entry`, from this node's copy of its file.
fn embed_static(entry: &ModelEntry, ask: &QueryToEmbed<'_>) -> Result<Vec<f32>, CommandError> {
    let Some(loaded) = embed_models::static_model(&entry.sha256) else {
        let why = match entry.source {
            ModelSource::Builtin => "this binary does not carry its table",
            ModelSource::Loaded | ModelSource::Custom => "this node does not hold its copy yet",
        };
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("embedding model {} cannot embed queries on this node: {why}", entry.name),
        ));
    };
    let model_dims = loaded.model().dimensions();
    let asked = ask.field.dimensions.map_or(Ok(model_dims), usize::try_from).unwrap_or(0);
    let matryoshka = loaded.model().matryoshka_dimensions();
    if asked != model_dims && !matryoshka.iter().any(|&m| m as usize == asked) {
        return Err(CommandError::new(
            EMBEDDING_DIMENSION_MISMATCH,
            format!(
                "the index asks for {asked} dimensions of embedding model {}, which gives {model_dims} or one of its \
                 Matryoshka dimensions {matryoshka:?}",
                entry.name
            ),
        ));
    }
    let model = loaded.query_model(kernel()).map_err(|e| {
        CommandError::new(EMBEDDING_MODEL_REJECTED, format!("embedding model {}: {e}", entry.name))
    })?;
    let text = &ask.text.text;
    SCRATCH
        .with_borrow_mut(|s| model.embed(text, asked, s))
        .map_err(|e| query_error(&entry.name, &e))
}

/// The error of a query text model `name` does not embed: `BadValue` for a text longer than the model or without a
/// vector, `EmbeddingDimensionMismatch` for dimensions the model does not have.
pub(crate) fn query_error(name: &str, e: &QueryEmbedError) -> CommandError {
    let code = match e {
        QueryEmbedError::TooLong { .. } | QueryEmbedError::NoVector => BAD_VALUE,
        QueryEmbedError::Dimensions { .. } => EMBEDDING_DIMENSION_MISMATCH,
        QueryEmbedError::Model(_) => EMBEDDING_MODEL_REJECTED,
    };
    CommandError::new(code, format!("embedding model {name}: {e}"))
}

/// The catalog's entry of the model `pin` names, `READY` and with the pinned file.
fn pinned_entry<'m>(
    models: &'m EmbeddingModels,
    pin: &SearchModelPin,
) -> Result<&'m ModelEntry, CommandError> {
    let key = ModelKey { name: pin.name.clone(), version: pin.version };
    let entry = models.get(&key).filter(|e| e.sha256 == pin.sha256).ok_or_else(|| {
        CommandError::new(
            EMBEDDING_MODEL_NOT_FOUND,
            format!("embedding model {} version {} is not in the catalog", pin.name, pin.version),
        )
    })?;
    if entry.state != ModelState::Ready {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("embedding model {} version {} is not ready", pin.name, pin.version),
        ));
    }
    Ok(entry)
}

pub(crate) fn provider_unavailable(name: &str) -> CommandError {
    CommandError::new(
        EMBEDDING_PROVIDER_UNAVAILABLE,
        format!(
            "embedding model {name} is a provider's, and this node does not send texts to providers"
        ),
    )
}
