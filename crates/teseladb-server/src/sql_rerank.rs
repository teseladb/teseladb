//! The models `rerank()` of the native SQL scores with on this node (026 FR-087, FR-088, `contracts/rerank.md`,
//! «`rerank()` en SQL»): the statement's embedder of `embed()` with the rerank models added, so that both functions
//! of a statement share it and its audit.
//!
//! - A rerank model of one of the tenant's providers needs the `embed` privilege on the statement's database, as
//!   `$rerank` with that model does (`Unauthorized` without it), checked when the statement is planned. Its texts go to
//!   the provider with the provider's `queryKey`; the statement's audited embedder leaves the `embeddingModelUse` line of
//!   `rerank()` for them.
//! - Otherwise the model is a cross encoder `READY` of the catalog, whose pairs are scored on this node's inference
//!   threads ([`crate::embed_rerank`]); a name neither has is `EmbeddingModelNotFound`.
//! - Both score as `$rerank` does ([`crate::backend::ServerBackend::rerank_pairs`]): within the statement's
//!   `maxTimeMS` and the tenant's `embedTokensPerSecond`, with a backend of the statement's own made at the first call.

use teseladb_auth::actions::ActionType;
use teseladb_auth::authz::{self, Target};
use teseladb_auth::privileges::Privilege;
use teseladb_embed::cache::EmbedMode;
use teseladb_exec::pipeline::rerank::RerankAsk;
use teseladb_meta::embedding_providers::ProviderConfig;
use teseladb_sql::embed::{SqlEmbedder, SqlModel};
use teseladb_sqlplan::common::Result as PlanResult;
use teseladb_wire::commands::Backend as _;
use teseladb_wire::error::{CommandError, UNAUTHORIZED};

use crate::backend::ServerBackend;
use crate::sql_host::from_command;

/// The embedder of a statement with the rerank models of its tenant.
pub struct NodeReranking {
    inner: Box<dyn SqlEmbedder>,
    make: Box<dyn FnMut() -> ServerBackend>,
    backend: Option<ServerBackend>,
    tenant: u32,
    database: String,
    privileges: Option<Vec<Privilege>>,
}

impl NodeReranking {
    /// `inner`, the statement's embedder, with the rerank models of `tenant` for a statement over `database` of a user
    /// with `privileges` (`None` without authorization), scored through the backend `make` gives.
    #[must_use]
    pub fn new(
        inner: Box<dyn SqlEmbedder>,
        make: Box<dyn FnMut() -> ServerBackend>,
        tenant: u32,
        database: String,
        privileges: Option<Vec<Privilege>>,
    ) -> NodeReranking {
        NodeReranking { inner, make, backend: None, tenant, database, privileges }
    }

    fn backend(&mut self) -> &mut ServerBackend {
        let make = &mut self.make;
        self.backend.get_or_insert_with(make)
    }

    /// The tenant's provider of the rerank model `name`, `None` when none of them has it.
    fn provider(&mut self, name: &str) -> Result<Option<ProviderConfig>, CommandError> {
        let tenant = self.tenant;
        let backend = self.backend();
        let view = backend.embed_models();
        backend.end_operation();
        let reranks = |p: &&ProviderConfig| p.rerank_models.iter().any(|m| m == name);
        Ok(view?.providers.with_model(tenant, name).filter(reranks).cloned())
    }

    /// Whether the user may send texts to a provider from the statement's database.
    fn may_embed(&self) -> bool {
        self.privileges
            .as_deref()
            .is_none_or(|p| authz::allows(p, &Target::database(&self.database), ActionType::Embed))
    }

    /// Resolves the rerank model `name`: a provider's, for a user with the `embed` privilege, or a cross encoder of
    /// the catalog.
    fn resolve(&mut self, name: &str) -> Result<(), CommandError> {
        if self.provider(name)?.is_some() {
            if !self.may_embed() {
                return Err(CommandError::new(
                    UNAUTHORIZED,
                    format!(
                        "not authorized on {} to rerank with provider model {name}",
                        self.database
                    ),
                ));
            }
            return Ok(());
        }
        let backend = self.backend();
        let view = backend.embed_models();
        backend.end_operation();
        crate::embed_rerank::catalog_entry(&view?.models, name).map(|_| ())
    }
}

impl SqlEmbedder for NodeReranking {
    fn model(&mut self, name: &str) -> PlanResult<SqlModel> {
        self.inner.model(name)
    }

    fn embed(
        &mut self,
        name: &str,
        mode: EmbedMode,
        texts: &[&str],
        out: &mut Vec<f32>,
    ) -> PlanResult<()> {
        self.inner.embed(name, mode, texts, out)
    }

    fn embedded_tokens(&self) -> Option<u64> {
        self.inner.embedded_tokens()
    }

    fn provider_of(&mut self, name: &str) -> Option<String> {
        match self.provider(name) {
            Ok(Some(config)) => Some(config.name),
            _ => self.inner.provider_of(name),
        }
    }

    fn rerank_model(&mut self, name: &str) -> PlanResult<()> {
        self.resolve(name).map_err(from_command)
    }

    fn rerank(
        &mut self,
        name: &str,
        query: &str,
        texts: &[&str],
        out: &mut Vec<f64>,
    ) -> PlanResult<()> {
        self.resolve(name).map_err(from_command)?;
        let tenant = self.tenant;
        let ask = RerankAsk { model: name, query, texts };
        let backend = self.backend();
        let scores = backend.rerank_pairs(tenant, &ask);
        backend.end_operation();
        out.extend(scores.map_err(from_command)?);
        Ok(())
    }
}
