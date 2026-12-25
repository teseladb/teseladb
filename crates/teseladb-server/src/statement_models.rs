//! The models that the statements of SQL run on this node (026 FR-056, FR-087, 038 FR-006): `embed()` and `rerank()` with a
//! `READY` model of the catalog, by its name, or with one of a provider.
//!
//! - A static model runs in this process over its copy of the file. A query longer than the model is refused, and a document
//!   goes with the prefix of the model and is cut at its longest input. A text without a token the model knows has no vector.
//! - An encoder and a cross encoder run on the inference threads of this node, or of a node that has them, in the queue of
//!   the queries and within the time of the statement.
//! - A model of a provider needs a superuser: the roles of SQL have no privilege for it. The texts go with the `queryKey` of
//!   the provider, and each request leaves an `embeddingModelUse` for the audit, which never has the texts.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use crate::embed_models::EmbedModelsView;
use crate::error::{
    BAD_VALUE, CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_MODEL_REJECTED,
    EMBEDDING_PROVIDER_UNAVAILABLE, INTERRUPTED, MAX_TIME_MS_EXPIRED,
};
use teseladb_auth::audit::AuditType;
use teseladb_auth::audit_param::{ModelUseSource, embedding_model_use};
use teseladb_bson::Document;
use teseladb_embed::encoder::input::Role;
use teseladb_embed::provider::{Mode, estimate_tokens};
use teseladb_embed::query::QueryScratch;
use teseladb_embed::static_model::job::{JobProgress, StaticJob};
use teseladb_embed::tokenizer::stream::{Progress, Scratch};
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_meta::embedding_providers::ProviderConfig;
use teseladb_meta::tenants::DEFAULT_TENANT;
use teseladb_rel_core::{SqlError, SqlResult, SqlState, states};
use teseladb_rel_search::Use;

use crate::embed_metrics::text_embedded;
use crate::embed_models::{self, LoadedStatic};
use crate::embed_provider::ProviderAsk;
use crate::embed_rerank::{self, Limits};
use crate::node_client::NodeClient;
use crate::statement_watch::Watch;

/// Why a built-in model cannot embed: the binary carries no table yet (026 T061).
const NO_TABLE: &str = "this binary does not carry the table of the built-in models yet";
/// `--embed-step-tokens`: the tokens that a step of the job of a document reads before the shard looks at its other work
/// (026 FR-028).
static STEP_TOKENS: AtomicU32 = AtomicU32::new(crate::cli::EMBED_STEP_TOKENS_DEFAULT);

/// Sets the tokens of a step, at the start of the node.
pub fn set_step_tokens(tokens: u32) {
    STEP_TOKENS.store(tokens, Ordering::Relaxed);
}

fn step_tokens() -> u32 {
    STEP_TOKENS.load(Ordering::Relaxed)
}

/// The node that the models of a statement are on.
pub trait ModelSite {
    /// The catalog of the models and the providers.
    ///
    /// # Errors
    ///
    /// Group 0 did not answer in time.
    fn view(&mut self) -> Result<EmbedModelsView, CommandError>;
    /// Until when the statement waits for its models.
    fn limits(&self) -> Limits;
    /// The vector of a text with a model of a provider.
    ///
    /// # Errors
    ///
    /// The provider did not answer, or refused the text.
    fn embed(&mut self, ask: &ProviderAsk<'_>, text: &str) -> Result<Vec<f32>, CommandError>;
    /// How well a text answers a query with a model of a provider, and the tokens it took.
    ///
    /// # Errors
    ///
    /// The provider did not answer, or refused the text.
    fn rerank(
        &mut self,
        ask: &ProviderAsk<'_>,
        query: &str,
        text: &str,
    ) -> Result<(f64, u64), CommandError>;
    /// Leaves an event for the audit.
    fn audit(&mut self, event: AuditType, param: Document);
}

/// How long a request to a provider has: the time of the provider within that of the statement.
fn time_of(config: &ProviderConfig, limits: &Limits) -> Duration {
    let own = Duration::from_millis(u64::from(config.timeout_ms));
    limits.max_until.map_or(own, |end| own.min(end.saturating_duration_since(Instant::now())))
}

impl ModelSite for NodeClient {
    fn view(&mut self) -> Result<EmbedModelsView, CommandError> {
        self.models()
    }

    fn limits(&self) -> Limits {
        let cancel: Option<Arc<AtomicBool>> = self.cancel_flag();
        Limits { max_until: self.ends_at(), until: self.wait_until(), cancel }
    }

    fn embed(&mut self, ask: &ProviderAsk<'_>, text: &str) -> Result<Vec<f32>, CommandError> {
        let rings = self.handle().routes.provider_keys();
        crate::embed_providers::take_for(self, rings.as_ref(), ask.config)?;
        let (keys, time) = (rings.as_ref().map(|r| &r.keys), time_of(ask.config, &self.limits()));
        let mut vector = Vec::new();
        crate::embed_provider::statement(keys, ask, &[text], time, &mut vector)?;
        Ok(vector)
    }

    fn rerank(
        &mut self,
        ask: &ProviderAsk<'_>,
        query: &str,
        text: &str,
    ) -> Result<(f64, u64), CommandError> {
        let rings = self.handle().routes.provider_keys();
        crate::embed_providers::take_for(self, rings.as_ref(), ask.config)?;
        let (keys, time) = (rings.as_ref().map(|r| &r.keys), time_of(ask.config, &self.limits()));
        let got = crate::embed_provider::rerank(keys, ask, query, &[text], time)?;
        Ok((got.scores.first().copied().ok_or_else(|| no_score(ask.model))?, got.tokens))
    }

    fn audit(&mut self, event: AuditType, param: Document) {
        NodeClient::audit(self, event, param);
    }
}

fn no_score(model: &str) -> CommandError {
    let text = format!("rerank model {model} gave no score");
    CommandError::new(EMBEDDING_INFERENCE_UNAVAILABLE, text)
}

/// The class of an error of the node.
fn state_of(code: i32) -> SqlState {
    let classes = [
        (EMBEDDING_MODEL_NOT_FOUND, states::UNDEFINED_OBJECT),
        (EMBEDDING_MODEL_NOT_READY, states::OBJECT_NOT_IN_PREREQUISITE_STATE),
        (EMBEDDING_MODEL_REJECTED, states::OBJECT_NOT_IN_PREREQUISITE_STATE),
        (EMBEDDING_MODEL_KIND_MISMATCH, states::WRONG_OBJECT_TYPE),
        (EMBEDDING_INFERENCE_UNAVAILABLE, states::CANNOT_CONNECT_NOW),
        (EMBEDDING_PROVIDER_UNAVAILABLE, states::CONNECTION_FAILURE),
        (BAD_VALUE, states::INVALID_PARAMETER_VALUE),
        (MAX_TIME_MS_EXPIRED, states::QUERY_CANCELED),
        (INTERRUPTED, states::QUERY_CANCELED),
    ];
    let known = classes.iter().find(|(known, _)| known.code == code);
    known.map_or(states::INTERNAL_ERROR, |(_, state)| *state)
}

/// An error of the node, as one of SQL.
fn failed(e: CommandError) -> SqlError {
    SqlError::new(state_of(e.code.code), e.errmsg)
}

fn not_ready(asked: &str, why: &str) -> SqlError {
    let text = format!("embedding model {asked} cannot embed on this node: {why}");
    SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text)
}

fn no_provider(asked: &str) -> SqlError {
    let text = format!("embedding model {asked} has no provider");
    SqlError::new(states::CONNECTION_FAILURE, text)
}

/// The newest `READY` version of a model, or its newest one when none is.
fn entry_of<'m>(models: &'m EmbeddingModels, name: &str) -> Option<&'m ModelEntry> {
    let rank = |e: &ModelEntry| (e.state == ModelState::Ready, e.version);
    models.models.values().filter(|e| e.name == name).max_by_key(|e| rank(e))
}

/// Where a model runs.
#[derive(Clone)]
enum Found {
    /// In this process.
    Static(Arc<LoadedStatic>),
    /// On the inference threads.
    Encoder(Box<ModelEntry>),
    /// At a provider, with vectors of so many numbers.
    Provider(Box<ProviderConfig>, u32),
}

/// The models of the statements of a message, each looked up once.
pub struct StatementModels<S> {
    site: S,
    /// What a statement looks at while it waits for a model.
    watch: Option<Rc<Watch>>,
    /// Whether the texts may go to a provider.
    superuser: bool,
    view: Option<EmbedModelsView>,
    found: BTreeMap<String, Found>,
    queries: QueryScratch,
    words: Scratch,
    /// The tokens of the last text.
    tokens: u64,
}

impl<S: ModelSite> StatementModels<S> {
    /// Those of a node, for a superuser or for another role.
    pub fn new(site: S, superuser: bool) -> StatementModels<S> {
        StatementModels {
            site,
            watch: None,
            superuser,
            view: None,
            found: BTreeMap::new(),
            queries: QueryScratch::default(),
            words: Scratch::new(),
            tokens: 0,
        }
    }

    /// The same, whose statements look at their session with `watch` while they wait.
    #[must_use]
    pub fn watched(self, watch: Rc<Watch>) -> StatementModels<S> {
        StatementModels { watch: Some(watch), ..self }
    }

    /// The error of a model that the statement waited for: that of its session, if that ended the wait.
    fn failed(&self, e: CommandError) -> SqlError {
        let own = self.watch.as_ref().and_then(|watch| watch.take_error());
        own.unwrap_or_else(|| failed(e))
    }

    /// The node.
    pub fn site(&mut self) -> &mut S {
        &mut self.site
    }

    /// The tokens that the last text took.
    #[must_use]
    pub fn tokens(&self) -> u64 {
        self.tokens
    }

    fn view(&mut self) -> SqlResult<&EmbedModelsView> {
        if self.view.is_none() {
            let view = self.site.view().map_err(|e| self.failed(e))?;
            self.view = Some(view);
        }
        self.view.as_ref().ok_or_else(|| SqlError::internal("the catalog of models is not there"))
    }

    fn may_send(&self, asked: &str) -> SqlResult<()> {
        if self.superuser {
            return Ok(());
        }
        let text = format!("must be superuser to use {asked}, the model of a provider");
        Err(SqlError::new(states::INSUFFICIENT_PRIVILEGE, text))
    }

    /// The model of a name, to embed with it.
    fn embedder(&mut self, asked: &str) -> SqlResult<Found> {
        let name = teseladb_names::catalog_model_name(asked);
        if let Some(found) = self.found.get(name) {
            return Ok(found.clone());
        }
        let view = self.view()?;
        let entry = entry_of(&view.models, name).cloned();
        let listed =
            view.models.provider_models.get(&DEFAULT_TENANT).is_some_and(|n| n.contains(name));
        let found = if listed || entry.as_ref().is_some_and(|e| e.level == ModelLevel::Provider) {
            let config = view.providers.with_model(DEFAULT_TENANT, name).cloned();
            self.may_send(asked)?;
            let config = config.ok_or_else(|| no_provider(asked))?;
            let model = config.models.iter().find(|m| m.name == name);
            let dimensions = model.map(|m| m.dimensions).ok_or_else(|| no_provider(asked))?;
            Found::Provider(Box::new(config), dimensions)
        } else {
            of_catalog(asked, entry)?
        };
        self.found.insert(name.to_owned(), found.clone());
        Ok(found)
    }

    /// How many numbers the vectors of a model have.
    ///
    /// # Errors
    ///
    /// The model is not one that embeds here.
    pub fn dimensions(&mut self, asked: &str) -> SqlResult<usize> {
        Ok(match self.embedder(asked)? {
            Found::Static(loaded) => loaded.model().dimensions(),
            Found::Encoder(entry) => entry.dimensions as usize,
            Found::Provider(_, dimensions) => dimensions as usize,
        })
    }

    /// The vector of a text.
    ///
    /// # Errors
    ///
    /// The model is not one that embeds here, or gives no vector for the text.
    pub fn embed(&mut self, asked: &str, text: &str, what_for: Use) -> SqlResult<Vec<f32>> {
        let found = self.embedder(asked)?;
        let began = Instant::now();
        match found {
            Found::Static(loaded) => {
                let vector = match what_for {
                    Use::Query => self.static_query(asked, &loaded, text),
                    Use::Document => static_document(asked, &loaded, text),
                };
                let vector = vector.map_err(failed)?;
                text_embedded(ModelLevel::Static, began.elapsed());
                self.tokens = self.count(&loaded, text);
                Ok(vector)
            }
            Found::Encoder(entry) => {
                let vector = self.encoded(&entry, text, what_for).map_err(|e| self.failed(e))?;
                text_embedded(ModelLevel::Encoder, began.elapsed());
                Ok(vector)
            }
            Found::Provider(config, dimensions) => {
                let mode = match what_for {
                    Use::Query => Mode::Query,
                    Use::Document => Mode::Document,
                };
                let model = teseladb_names::catalog_model_name(asked);
                let watch = self.watch.clone();
                let ask = ask_of(&config, model, dimensions, mode, watch.as_deref());
                let vector = self.site.embed(&ask, text).map_err(|e| self.failed(e))?;
                text_embedded(ModelLevel::Provider, began.elapsed());
                self.tokens = estimate_tokens(text);
                self.used(ModelUseSource::Embed, asked, &config.name);
                Ok(vector)
            }
        }
    }

    fn static_query(
        &mut self,
        asked: &str,
        loaded: &LoadedStatic,
        text: &str,
    ) -> Result<Vec<f32>, CommandError> {
        let dimensions = loaded.model().dimensions();
        let model = loaded.query_model(crate::embed_query::kernel()).map_err(|e| {
            CommandError::new(EMBEDDING_MODEL_REJECTED, format!("embedding model {asked}: {e}"))
        })?;
        model
            .embed(text, dimensions, &mut self.queries)
            .map_err(|e| crate::embed_query::query_error(asked, &e))
    }

    fn encoded(
        &mut self,
        entry: &ModelEntry,
        text: &str,
        what_for: Use,
    ) -> Result<Vec<f32>, CommandError> {
        let ask = crate::embed_infer::InferAsk {
            queue: crate::inference_pool::QueueKind::Query,
            tenant: DEFAULT_TENANT,
            model: &entry.name,
            sha256: entry.sha256,
            role: match what_for {
                Use::Query => Role::Query,
                Use::Document => Role::Document,
            },
            dimensions: None,
            deadline: self.site.limits().until,
            watch: self.watch.as_deref(),
        };
        let texts = vec![text.to_owned()];
        let mut outputs = crate::embed_infer::embed(&ask, texts).map_err(|e| e.into_command())?;
        let output = outputs.pop();
        self.tokens = output.as_ref().map_or(0, |o| o.tokens as u64);
        crate::embed_query::encoded_vector(&entry.name, output)
    }

    /// The tokens of a text with the tokenizer of a static model.
    fn count(&mut self, loaded: &LoadedStatic, text: &str) -> u64 {
        let Ok(tokenizer) = loaded.model().tokenizer(loaded.bytes()) else {
            return text.split_whitespace().count() as u64;
        };
        let mut stream = tokenizer.stream(text, &mut self.words);
        loop {
            if let Progress::Done(all) = stream.step(&tokenizer, usize::MAX, &mut |_| {}) {
                return all.tokens as u64;
            }
        }
    }

    /// How well a text answers a query: more is better.
    ///
    /// # Errors
    ///
    /// The model is not one that scores, or gives no score for the text.
    pub fn rerank(&mut self, asked: &str, query: &str, text: &str) -> SqlResult<f64> {
        let view = self.view()?;
        let config = view.providers.with_model(DEFAULT_TENANT, asked);
        let config = config.filter(|c| c.rerank_models.iter().any(|m| m == asked)).cloned();
        if let Some(config) = config {
            self.may_send(asked)?;
            let watch = self.watch.clone();
            let ask = ask_of(&config, asked, 1, Mode::Query, watch.as_deref());
            let scored = self.site.rerank(&ask, query, text);
            let (score, tokens) = scored.map_err(|e| self.failed(e))?;
            self.tokens = tokens;
            self.used(ModelUseSource::Rerank, asked, &config.name);
            return Ok(score);
        }
        let entry = embed_rerank::catalog_entry(&view.models, asked).map_err(failed)?;
        let model = embed_rerank::held(entry).map_err(failed)?;
        let pool = crate::inference_pool::node_pool().ok_or_else(|| {
            let text = format!(
                "rerank model {asked} needs inference threads, which this node does not run"
            );
            SqlError::new(states::CANNOT_CONNECT_NOW, text)
        })?;
        let limits = self.site.limits();
        let watch = self.watch.as_deref();
        let scored =
            embed_rerank::score(&pool, DEFAULT_TENANT, &model, query, &[text], &limits, watch);
        let scored = scored.map_err(|e| self.failed(e))?;
        self.tokens = scored.tokens;
        scored.scores.first().copied().ok_or_else(|| failed(no_score(asked)))
    }

    /// Leaves for the audit that a text went to a provider.
    fn used(&mut self, source: ModelUseSource, model: &str, provider: &str) {
        let line = embedding_model_use(source, model, Some(provider), 1);
        self.site.audit(AuditType::EmbeddingModelUse, line);
    }
}

fn ask_of<'a>(
    config: &'a ProviderConfig,
    model: &'a str,
    dimensions: u32,
    mode: Mode,
    watch: Option<&'a Watch>,
) -> ProviderAsk<'a> {
    ProviderAsk { tenant: DEFAULT_TENANT, config, model, dimensions, mode, watch }
}

/// A model of the catalog that embeds on this node.
fn of_catalog(asked: &str, entry: Option<ModelEntry>) -> SqlResult<Found> {
    let Some(entry) = entry else {
        if asked == teseladb_names::MODEL_DEFAULT {
            return Err(not_ready(asked, NO_TABLE));
        }
        let text = format!("embedding model not found: {asked}");
        return Err(SqlError::new(states::UNDEFINED_OBJECT, text));
    };
    if entry.kind != ModelKind::Embedding {
        let text = format!("embed() needs an embedding model, and {asked} is {:?}", entry.kind);
        return Err(SqlError::new(states::WRONG_OBJECT_TYPE, text));
    }
    if entry.state != ModelState::Ready {
        let text = format!("embedding model not ready: {asked} is {:?}", entry.state);
        return Err(SqlError::new(states::OBJECT_NOT_IN_PREREQUISITE_STATE, text));
    }
    match (entry.level, embed_models::static_model(&entry.sha256)) {
        (ModelLevel::Provider, _) => Err(no_provider(asked)),
        (ModelLevel::Encoder, _) => Ok(Found::Encoder(Box::new(entry))),
        (ModelLevel::Static, Some(loaded)) => Ok(Found::Static(loaded)),
        (ModelLevel::Static, None) if entry.source == ModelSource::Builtin => {
            Err(not_ready(asked, NO_TABLE))
        }
        (ModelLevel::Static, None) => Err(not_ready(asked, "it does not hold its copy yet")),
    }
}

/// Reads a text to its end with steps of `tokens`, and how many times the shard could look at its other work.
fn in_steps(job: &mut StaticJob<'_>, text: &str, tokens: u32) -> usize {
    job.start();
    let mut pauses = 0;
    while let JobProgress::More = job.step(text, tokens) {
        pauses += 1;
        teseladb_io::engine::wait::yield_if_asked();
    }
    pauses
}

/// The vector of a document with a static model, whose shard goes on with its other work between two steps.
fn static_document(
    asked: &str,
    loaded: &LoadedStatic,
    text: &str,
) -> Result<Vec<f32>, CommandError> {
    let (file, bytes) = (loaded.model(), loaded.bytes());
    let rejected = |e: String| {
        CommandError::new(EMBEDDING_MODEL_REJECTED, format!("embedding model {asked}: {e}"))
    };
    let tokenizer = file.tokenizer(bytes).map_err(|e| rejected(e.to_string()))?;
    let table = file.table(bytes).map_err(|e| rejected(e.to_string()))?;
    let mut job = StaticJob::new(tokenizer, table, crate::embed_query::kernel())
        .with_prefix(file.document_prefix());
    in_steps(&mut job, text, step_tokens());
    let mut vector = Vec::with_capacity(file.dimensions());
    if job.finish(&mut vector) {
        return Ok(vector);
    }
    Err(CommandError::new(
        BAD_VALUE,
        format!("embedding model {asked} gives no vector for the text"),
    ))
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;
