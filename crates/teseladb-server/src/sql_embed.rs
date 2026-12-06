//! The models `embed()` of the native SQL embeds with on this node (026 FR-056, FR-071, `contracts/sql-vector.md`): a
//! `READY` model of the catalog of kind `embedding`, by its name, the default model's alias reading the static one.
//!
//! What each level does here:
//!
//! - Level 1, the static model, runs in this process over its copy of the model's file
//!   ([`embed_models::static_model`]), in the model's own dimensions: `'query'` with the query embedding of
//!   `$vectorSearch` ([`teseladb_embed::query`]), which refuses a text longer than the model with `BadValue`, and
//!   `'document'` with the job the indexer runs ([`DocumentJob`]), with the model's document prefix and the text cut at
//!   its longest input. A text with no token the model knows has no vector and is refused with `BadValue`. A node that
//!   does not hold the copy yet answers `EmbeddingModelNotReady`, and so does a built-in model while the binary carries
//!   no table (026 T061).
//! - Level 2 runs on this node's inference threads, in their queue of queries ([`crate::embed_infer`]), when the
//!   statement runs, at most [`ROWS_PER_STATEMENT`] texts a statement and within the statement's deadline; a node
//!   whose threads cannot take the texts, or take them too late, answers `EmbeddingInferenceUnavailable` (FR-085).
//! - Level 3, a model of one of the tenant's providers, needs the `embed` privilege on the statement's database
//!   (`Unauthorized` without it). Its texts go to the provider when the statement runs, in the statement's mode and
//!   with the provider's `queryKey` (`contracts/provider.md`), at most [`ROWS_PER_STATEMENT`] a statement
//!   (`contracts/sql-vector.md`); a tenant without a provider of the model, or a provider that does not answer, gives
//!   `EmbeddingProviderUnavailable` with the reason.
//!
//! Each batch of texts is admitted by the tenant's account of `embedTokensPerSecond` before it is embedded, and its
//! tokens, counted with the model's tokenizer (a provider's as its client estimates them), are spent after (FR-071): a
//! tenant past its limit gets `EmbeddingQuotaExceeded`.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_auth::privileges::Privilege;
use teseladb_embed::cache::EmbedMode;
use teseladb_embed::encoder::input::Role;
use teseladb_embed::query::QueryScratch;
use teseladb_embed::tokenizer::stream::{Progress as TokenProgress, Scratch};
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_meta::embedding_providers::EmbeddingProviders;
use teseladb_search::embed_source::{EmbedJob, Progress};
use teseladb_sql::embed::{EMBED, ROWS_PER_STATEMENT, SqlEmbedder, SqlModel};
use teseladb_sqlplan::common::Result as PlanResult;
use teseladb_wire::commands::Backend as _;
use teseladb_wire::error::{
    BAD_VALUE, CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_MODEL_REJECTED,
    EMBEDDING_PROVIDER_UNAVAILABLE, UNAUTHORIZED,
};

use crate::embed_models::{self, LoadedStatic};
use crate::routes::SharedRoutes;
use crate::search_builder::{DocumentJob, STEP_TOKENS};
use crate::sql_host::from_command;
use crate::sql_passages::{CatalogOf, NO_DEFAULT_TABLE, entry_of};

/// The tenant's account of `embedTokensPerSecond` (026 FR-071).
pub trait TokenAccount {
    /// Whether a batch may be embedded now.
    ///
    /// # Errors
    ///
    /// `EmbeddingQuotaExceeded` when the tenant owes more tokens than its limit lets it.
    fn admit(&mut self) -> Result<(), CommandError>;

    /// Counts `tokens` embedded for the tenant.
    fn spend(&mut self, tokens: u64);

    /// Whether the tenant has a limit, so that the tokens are worth counting.
    fn limited(&self) -> bool;
}

/// The account of `tenant` on this node, in the node's routes, whose limiter every core shares.
pub struct TenantAccount {
    routes: SharedRoutes,
    tenant: u32,
}

impl TenantAccount {
    /// The account of `tenant`.
    #[must_use]
    pub fn new(routes: SharedRoutes, tenant: u32) -> TenantAccount {
        TenantAccount { routes, tenant }
    }

    /// `embedTokensPerSecond` of the tenant; 0 is no limit.
    fn rate(&self) -> u64 {
        let tenants = self.routes.tenants();
        tenants.get(&self.tenant).map_or(0, |s| s.limits.embed_tokens_per_second)
    }
}

impl TokenAccount for TenantAccount {
    fn admit(&mut self) -> Result<(), CommandError> {
        let rate = self.rate();
        if rate == 0 {
            return Ok(());
        }
        let limiter = self.routes.limiter();
        limiter.embed_query(self.tenant, rate, limiter.now()).map_err(|_| {
            let name =
                self.routes.tenant_name(self.tenant).unwrap_or_else(|| self.tenant.to_string());
            crate::tenant_limits::embed_refusal(&name, rate)
        })
    }

    fn spend(&mut self, tokens: u64) {
        let rate = self.rate();
        if rate > 0 {
            let limiter = self.routes.limiter();
            limiter.embed_spend(self.tenant, rate, tokens, limiter.now());
        }
    }

    fn limited(&self) -> bool {
        self.rate() > 0
    }
}

/// The tenant's embedding providers, to which `embed()` sends the texts of a provider's model (026 FR-056).
pub trait ProviderTexts {
    /// The dimensions of model `name` of the tenant's providers; `None` when none of them has it.
    ///
    /// # Errors
    ///
    /// Group 0 does not answer.
    fn dimensions(&mut self, name: &str) -> Result<Option<usize>, CommandError>;

    /// The name of the tenant's provider of model `name`; `None` when none of them has it.
    ///
    /// # Errors
    ///
    /// Group 0 does not answer.
    fn provider_name(&mut self, name: &str) -> Result<Option<String>, CommandError>;

    /// The vectors of `texts` from the tenant's provider of model `name` in `mode`, with the provider's `queryKey`,
    /// one after the other in `out`.
    ///
    /// # Errors
    ///
    /// `EmbeddingProviderUnavailable` with the reason, or `BadValue` for a text the provider refuses.
    fn embed(
        &mut self,
        name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> Result<(), CommandError>;
}

/// The providers of `tenant` on this node, read from Group 0 at the statement's first provider's model, with a
/// backend of the statement's own made then.
pub struct NodeProviders {
    make: Box<dyn FnMut() -> crate::backend::ServerBackend>,
    backend: Option<crate::backend::ServerBackend>,
    tenant: u32,
    providers: Option<EmbeddingProviders>,
}

impl NodeProviders {
    /// The providers of `tenant`, asked through the backend `make` gives.
    #[must_use]
    pub fn new(
        tenant: u32,
        make: Box<dyn FnMut() -> crate::backend::ServerBackend>,
    ) -> NodeProviders {
        NodeProviders { make, backend: None, tenant, providers: None }
    }

    fn backend(&mut self) -> &mut crate::backend::ServerBackend {
        let make = &mut self.make;
        self.backend.get_or_insert_with(make)
    }

    /// The configuration of the tenant's provider of model `name`.
    fn config(
        &mut self,
        name: &str,
    ) -> Result<Option<teseladb_meta::embedding_providers::ProviderConfig>, CommandError> {
        if self.providers.is_none() {
            let backend = self.backend();
            let view = backend.embed_models();
            backend.end_operation();
            self.providers = Some(view?.providers);
        }
        let providers = self.providers.as_ref().expect("read above");
        Ok(providers.with_model(self.tenant, name).cloned())
    }
}

/// The dimensions of model `name` of `config`.
fn provider_dimensions(
    config: &teseladb_meta::embedding_providers::ProviderConfig,
    name: &str,
) -> Option<usize> {
    let model = config.models.iter().find(|m| m.name == name)?;
    usize::try_from(model.dimensions).ok()
}

/// The answer for a model of the tenant's providers that none of them has now.
fn no_provider(name: &str) -> CommandError {
    CommandError::new(
        EMBEDDING_PROVIDER_UNAVAILABLE,
        format!("embedding model {name} has no provider in the tenant"),
    )
}

impl ProviderTexts for NodeProviders {
    fn dimensions(&mut self, name: &str) -> Result<Option<usize>, CommandError> {
        Ok(self.config(name)?.and_then(|c| provider_dimensions(&c, name)))
    }

    fn provider_name(&mut self, name: &str) -> Result<Option<String>, CommandError> {
        Ok(self.config(name)?.map(|c| c.name))
    }

    fn embed(
        &mut self,
        name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> Result<(), CommandError> {
        let config = self.config(name)?.ok_or_else(|| no_provider(name))?;
        let dimensions = provider_dimensions(&config, name).ok_or_else(|| no_provider(name))?;
        let tenant = self.tenant;
        let backend = self.backend();
        let rings = backend.provider_rings();
        crate::embed_providers::take_for(backend, rings.as_ref(), &config)?;
        let ask = crate::embed_provider::ProviderAsk {
            tenant,
            config: &config,
            model: name,
            dimensions: u32::try_from(dimensions).unwrap_or(u32::MAX),
            mode: match mode {
                EmbedMode::Query => teseladb_embed::provider::Mode::Query,
                EmbedMode::Document => teseladb_embed::provider::Mode::Document,
            },
        };
        crate::embed_provider::statement(rings.as_ref().map(|r| &r.keys), &ask, texts, out)
    }
}

/// Who runs the statement: its tenant, its database and the user's privileges (`None` without authorization).
pub struct Caller {
    /// The tenant, whose provider models the catalog lists.
    pub tenant: u32,
    /// The statement's database, on which a provider's model needs the `embed` privilege.
    pub database: String,
    /// The user's privileges.
    pub privileges: Option<Vec<Privilege>>,
}

impl Caller {
    /// Whether the user may embed with a provider's model in the statement's database.
    fn may_embed(&self) -> bool {
        self.privileges
            .as_deref()
            .is_none_or(|p| authz::allows(p, &Target::database(&self.database), ActionType::Embed))
    }
}

/// The models of one statement, each resolved once.
pub struct NodeEmbedder {
    catalog: CatalogOf,
    account: Box<dyn TokenAccount>,
    caller: Caller,
    providers: Box<dyn ProviderTexts>,
    models: Option<EmbeddingModels>,
    resolved: BTreeMap<String, Arc<LoadedStatic>>,
    scratch: QueryScratch,
    tokens: Scratch,
    deadline: Option<Instant>,
    /// The tokens of the last batch embedded, for [`SqlEmbedder::embedded_tokens`].
    embedded: Option<u64>,
}

/// How long the texts of a statement wait for the inference threads when the statement has no deadline.
const ENCODER_WAIT: Duration = Duration::from_secs(30);

impl NodeEmbedder {
    /// The models of a statement of `caller`, with the catalog `catalog` gives, the tenant's `account` and its
    /// `providers`.
    #[must_use]
    pub fn new(
        catalog: CatalogOf,
        account: Box<dyn TokenAccount>,
        caller: Caller,
        providers: Box<dyn ProviderTexts>,
    ) -> NodeEmbedder {
        NodeEmbedder {
            catalog,
            account,
            caller,
            providers,
            models: None,
            resolved: BTreeMap::new(),
            scratch: QueryScratch::default(),
            tokens: Scratch::new(),
            deadline: None,
            embedded: None,
        }
    }

    /// The same, whose texts of a model of level 2 wait for the inference threads until `deadline`, the statement's.
    #[must_use]
    pub fn with_deadline(mut self, deadline: Option<Instant>) -> NodeEmbedder {
        self.deadline = deadline;
        self
    }

    /// The catalog's entry of `asked` when it is a `READY` embedding model of level 2.
    fn encoder_entry(&mut self, asked: &str) -> Result<Option<ModelEntry>, CommandError> {
        if self.models.is_none() {
            self.models = Some((self.catalog)()?);
        }
        let models = self.models.as_ref().expect("read above");
        let Some(entry) = entry_of(models, catalog_name(asked)) else { return Ok(None) };
        if entry.level != ModelLevel::Encoder {
            return Ok(None);
        }
        // The kind and the state answer as for any model of the catalog.
        if entry.kind != ModelKind::Embedding || entry.state != ModelState::Ready {
            resolve(models, &self.caller, asked, catalog_name(asked))?;
        }
        Ok(Some(entry.clone()))
    }

    /// The vectors of `texts` with the model of level 2 `entry` in `mode`, from this node's inference threads in the
    /// queue of queries, in `out`; the tokens they took.
    fn encoded(
        &mut self,
        entry: &ModelEntry,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> Result<u64, CommandError> {
        let ask = crate::embed_infer::InferAsk {
            queue: crate::inference_pool::QueueKind::Query,
            tenant: self.caller.tenant,
            model: &entry.name,
            sha256: entry.sha256,
            role: match mode {
                EmbedMode::Query => Role::Query,
                EmbedMode::Document => Role::Document,
            },
            dimensions: None,
            deadline: self.deadline.unwrap_or_else(|| Instant::now() + ENCODER_WAIT),
        };
        let texts: Vec<String> = texts.iter().map(|t| (*t).to_owned()).collect();
        let outputs = crate::embed_infer::embed(&ask, texts).map_err(|e| e.into_command())?;
        let mut tokens = 0;
        for o in outputs {
            tokens += o.tokens as u64;
            out.extend(crate::embed_query::encoded_vector(&entry.name, Some(o))?);
        }
        Ok(tokens)
    }

    /// Whether `asked` names a model of the tenant's providers, or one of level 3 of the catalog; then the user needs
    /// the `embed` privilege on the statement's database.
    fn provided(&mut self, asked: &str) -> Result<bool, CommandError> {
        if self.models.is_none() {
            self.models = Some((self.catalog)()?);
        }
        let models = self.models.as_ref().expect("read above");
        let shown = catalog_name(asked);
        let listed =
            models.provider_models.get(&self.caller.tenant).is_some_and(|n| n.contains(shown));
        let level3 = entry_of(models, shown).is_some_and(|e| e.level == ModelLevel::Provider);
        if (listed || level3) && !self.caller.may_embed() {
            return Err(unauthorized(asked, &self.caller));
        }
        Ok(listed || level3)
    }

    /// The model of the tenant's provider `name` as the function plans it.
    fn provider_model(&mut self, name: &str) -> Result<SqlModel, CommandError> {
        let dimensions = self.providers.dimensions(name)?.ok_or_else(|| no_provider(name))?;
        Ok(SqlModel {
            dimensions,
            at_planning: false,
            rows_per_statement: Some(ROWS_PER_STATEMENT),
        })
    }

    /// This process's copy of the static model `asked` names.
    fn resolve(&mut self, asked: &str) -> Result<Arc<LoadedStatic>, CommandError> {
        let shown = catalog_name(asked);
        if let Some(loaded) = self.resolved.get(shown) {
            return Ok(Arc::clone(loaded));
        }
        if self.models.is_none() {
            self.models = Some((self.catalog)()?);
        }
        let models = self.models.as_ref().expect("read above");
        let loaded = resolve(models, &self.caller, asked, shown)?;
        self.resolved.insert(shown.to_owned(), Arc::clone(&loaded));
        Ok(loaded)
    }

    /// The vectors of `texts` with `loaded` (`name`) in `mode`, in `out`.
    fn vectors(
        &mut self,
        name: &str,
        loaded: &LoadedStatic,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> Result<(), CommandError> {
        let dimensions = loaded.model().dimensions();
        match mode {
            EmbedMode::Query => {
                let model = loaded.query_model(crate::embed_query::kernel()).map_err(|e| {
                    CommandError::new(
                        EMBEDDING_MODEL_REJECTED,
                        format!("embedding model {name}: {e}"),
                    )
                })?;
                for text in texts {
                    let vector = model
                        .embed(text, dimensions, &mut self.scratch)
                        .map_err(|e| crate::embed_query::query_error(name, &e))?;
                    out.extend_from_slice(&vector);
                }
            }
            EmbedMode::Document => {
                let mut job = DocumentJob::of(loaded, Some(dimensions))?;
                let mut vector = Vec::with_capacity(dimensions);
                for text in texts {
                    job.start();
                    while let Progress::More = job.step(text, STEP_TOKENS) {}
                    if !job.finish(&mut vector) {
                        return Err(CommandError::new(
                            BAD_VALUE,
                            format!("embedding model {name} gives no vector for the text"),
                        ));
                    }
                    out.extend_from_slice(&vector);
                }
            }
        }
        Ok(())
    }

    /// The tokens of `texts` with the tokenizer of `loaded`, which `embedTokensPerSecond` counts.
    fn count(&mut self, loaded: &LoadedStatic, texts: &[&str]) -> u64 {
        let words = || texts.iter().map(|t| t.split_whitespace().count() as u64).sum();
        let Ok(tokenizer) = loaded.model().tokenizer(loaded.bytes()) else { return words() };
        let mut tokens = 0;
        for text in texts {
            let mut stream = tokenizer.stream(text, &mut self.tokens);
            tokens += loop {
                if let TokenProgress::Done(summary) =
                    stream.step(&tokenizer, usize::MAX, &mut |_| {})
                {
                    break summary.tokens as u64;
                }
            };
        }
        tokens
    }
}

/// The catalog's name of `asked`: the default model's alias reads the static model's.
pub(crate) fn catalog_name(asked: &str) -> &str {
    match asked {
        teseladb_names::MODEL_DEFAULT => teseladb_names::MODEL_STATIC_MULTILINGUAL_1,
        other => other,
    }
}

/// This process's copy of the model `asked` names (`shown` in the catalog `models`), for `caller`.
fn resolve(
    models: &EmbeddingModels,
    caller: &Caller,
    asked: &str,
    shown: &str,
) -> Result<Arc<LoadedStatic>, CommandError> {
    let not_here = |why: &str| {
        CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("embedding model {asked} cannot embed on this node: {why}"),
        )
    };
    let Some(entry) = entry_of(models, shown) else {
        let provided =
            models.provider_models.get(&caller.tenant).is_some_and(|n| n.contains(shown));
        return Err(match (provided, asked == teseladb_names::MODEL_DEFAULT) {
            (true, _) => provider(asked, caller),
            (false, true) => not_here(NO_DEFAULT_TABLE),
            (false, false) => CommandError::new(
                EMBEDDING_MODEL_NOT_FOUND,
                format!("embedding model not found: {asked}"),
            ),
        });
    };
    if entry.kind != ModelKind::Embedding {
        return Err(CommandError::new(
            EMBEDDING_MODEL_KIND_MISMATCH,
            format!("{EMBED}() needs an embedding model, and {asked} is {:?}", entry.kind),
        ));
    }
    if entry.state != ModelState::Ready {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("embedding model not ready: {asked} is {:?}", entry.state),
        ));
    }
    match entry.level {
        ModelLevel::Provider => Err(provider(asked, caller)),
        ModelLevel::Encoder => Err(CommandError::new(
            EMBEDDING_INFERENCE_UNAVAILABLE,
            format!(
                "embedding model {asked} needs inference threads, which this node does not run"
            ),
        )),
        ModelLevel::Static => match embed_models::static_model(&entry.sha256) {
            Some(loaded) => Ok(loaded),
            None if entry.source == ModelSource::Builtin => Err(not_here(NO_DEFAULT_TABLE)),
            None => Err(not_here("it does not hold its copy yet")),
        },
    }
}

/// `Unauthorized` for a provider's model `name` without the `embed` privilege on the statement's database.
fn unauthorized(name: &str, caller: &Caller) -> CommandError {
    CommandError::new(
        UNAUTHORIZED,
        format!("not authorized on {} to embed with provider model {name}", caller.database),
    )
}

/// The answer for a provider's model `name` the catalog lists without any provider of the tenant having it.
fn provider(name: &str, caller: &Caller) -> CommandError {
    match caller.may_embed() {
        true => no_provider(name),
        false => unauthorized(name, caller),
    }
}

impl SqlEmbedder for NodeEmbedder {
    fn model(&mut self, name: &str) -> PlanResult<SqlModel> {
        if self.provided(name).map_err(from_command)? {
            return self.provider_model(catalog_name(name)).map_err(from_command);
        }
        if let Some(entry) = self.encoder_entry(name).map_err(from_command)? {
            // Computed when the statement runs, at most [`ROWS_PER_STATEMENT`] texts (026 FR-056).
            return Ok(SqlModel {
                dimensions: entry.dimensions as usize,
                at_planning: false,
                rows_per_statement: Some(ROWS_PER_STATEMENT),
            });
        }
        let loaded = self.resolve(name).map_err(from_command)?;
        let dimensions = loaded.model().dimensions();
        Ok(SqlModel { dimensions, at_planning: true, rows_per_statement: None })
    }

    fn embed(
        &mut self,
        name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> PlanResult<()> {
        self.embedded = None;
        let tokens = if self.provided(name).map_err(from_command)? {
            self.account.admit().map_err(from_command)?;
            self.providers.embed(catalog_name(name), mode, texts, out).map_err(from_command)?;
            texts.iter().map(|t| teseladb_embed::provider::estimate_tokens(t)).sum()
        } else if let Some(entry) = self.encoder_entry(name).map_err(from_command)? {
            self.account.admit().map_err(from_command)?;
            self.encoded(&entry, mode, texts, out).map_err(from_command)?
        } else {
            let loaded = self.resolve(name).map_err(from_command)?;
            self.account.admit().map_err(from_command)?;
            self.vectors(name, &loaded, mode, texts, out).map_err(from_command)?;
            self.count(&loaded, texts)
        };
        if self.account.limited() {
            self.account.spend(tokens);
        }
        self.embedded = Some(tokens);
        Ok(())
    }

    fn embedded_tokens(&self) -> Option<u64> {
        self.embedded
    }

    fn provider_of(&mut self, name: &str) -> Option<String> {
        if !self.provided(name).ok()? {
            return None;
        }
        self.providers.provider_name(catalog_name(name)).ok().flatten()
    }
}

#[cfg(test)]
mod tests;
