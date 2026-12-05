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
//! - Level 2 answers `EmbeddingInferenceUnavailable` until the inference threads run encoders (T316).
//! - Level 3, a provider's model, needs the `embed` privilege on the statement's database (`Unauthorized` without it),
//!   and then answers `EmbeddingProviderUnavailable` until the provider's client sends texts (T187).
//!
//! Each batch of texts is admitted by the tenant's account of `embedTokensPerSecond` before it is embedded, and its
//! tokens, counted with the model's tokenizer, are spent after (FR-071): a tenant past its limit gets
//! `EmbeddingQuotaExceeded`.

use std::collections::BTreeMap;
use std::sync::Arc;

use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_auth::privileges::Privilege;
use teseladb_embed::cache::EmbedMode;
use teseladb_embed::query::QueryScratch;
use teseladb_embed::tokenizer::stream::{Progress as TokenProgress, Scratch};
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelKind, ModelLevel, ModelSource, ModelState,
};
use teseladb_search::embed_source::{EmbedJob, Progress};
use teseladb_sql::embed::{EMBED, SqlEmbedder, SqlModel};
use teseladb_sqlplan::common::Result as PlanResult;
use teseladb_wire::error::{
    BAD_VALUE, CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY, EMBEDDING_MODEL_REJECTED, UNAUTHORIZED,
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
    models: Option<EmbeddingModels>,
    resolved: BTreeMap<String, Arc<LoadedStatic>>,
    scratch: QueryScratch,
    tokens: Scratch,
}

impl NodeEmbedder {
    /// The models of a statement of `caller`, with the catalog `catalog` gives and the tenant's `account`.
    #[must_use]
    pub fn new(catalog: CatalogOf, account: Box<dyn TokenAccount>, caller: Caller) -> NodeEmbedder {
        NodeEmbedder {
            catalog,
            account,
            caller,
            models: None,
            resolved: BTreeMap::new(),
            scratch: QueryScratch::default(),
            tokens: Scratch::new(),
        }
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
fn catalog_name(asked: &str) -> &str {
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

/// The answer for a provider's model `name`: `Unauthorized` without the `embed` privilege on the statement's database,
/// `EmbeddingProviderUnavailable` with it until this node sends texts to providers (T187).
fn provider(name: &str, caller: &Caller) -> CommandError {
    if !caller.may_embed() {
        return CommandError::new(
            UNAUTHORIZED,
            format!("not authorized on {} to embed with provider model {name}", caller.database),
        );
    }
    crate::embed_query::provider_unavailable(name)
}

impl SqlEmbedder for NodeEmbedder {
    fn model(&mut self, name: &str) -> PlanResult<SqlModel> {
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
        let loaded = self.resolve(name).map_err(from_command)?;
        self.account.admit().map_err(from_command)?;
        self.vectors(name, &loaded, mode, texts, out).map_err(from_command)?;
        if self.account.limited() {
            let tokens = self.count(&loaded, texts);
            self.account.spend(tokens);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
