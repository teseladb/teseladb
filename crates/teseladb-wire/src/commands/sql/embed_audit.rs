//! The audit of `embed()` and `rerank()` with a provider's model (026 FR-078, 013 `contracts/audit-log.md`): the
//! statement's embedder is wrapped, and each batch of texts it sends to a provider leaves an `embeddingModelUse` with
//! the source of the function, the model, the provider and the number of texts, never the texts. The operation that computed the batch writes its lines: the `sql`
//! command for the rows of its first batch, each `getMore` for those it asks.

use std::sync::{Arc, Mutex, PoisonError};

use teseladb_auth::audit::AuditType;
use teseladb_auth::audit_param::{ModelUseSource, embedding_model_use};
use teseladb_bson::Document;
use teseladb_sql::embed::{EmbedMode, SqlEmbedder, SqlModel};
use teseladb_sqlplan::common::Result as PlanResult;

use super::super::Backend;

/// The lines of a statement's uses of providers' models not written yet.
#[derive(Clone, Debug, Default)]
pub struct EmbedUses(Arc<Mutex<Vec<Document>>>);

impl PartialEq for EmbedUses {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl EmbedUses {
    fn push(&self, line: Document) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).push(line);
    }

    /// Writes the lines kept so far with the operation of `backend`.
    pub fn write<B: Backend + ?Sized>(&self, backend: &mut B) {
        let lines = std::mem::take(&mut *self.0.lock().unwrap_or_else(PoisonError::into_inner));
        for line in lines {
            backend.audit_event(AuditType::EmbeddingModelUse, line);
        }
    }
}

/// A statement's embedder whose batches sent to a provider leave their lines in `uses`.
pub struct Audited {
    inner: Box<dyn SqlEmbedder>,
    uses: EmbedUses,
}

impl Audited {
    /// `inner`, keeping its uses of providers' models in `uses`.
    #[must_use]
    pub fn new(inner: Box<dyn SqlEmbedder>, uses: EmbedUses) -> Audited {
        Audited { inner, uses }
    }
}

impl SqlEmbedder for Audited {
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
        self.inner.embed(name, mode, texts, out)?;
        if let Some(provider) = self.inner.provider_of(name) {
            let line =
                embedding_model_use(ModelUseSource::Embed, name, Some(&provider), texts.len());
            self.uses.push(line);
        }
        Ok(())
    }

    fn provider_of(&mut self, name: &str) -> Option<String> {
        self.inner.provider_of(name)
    }

    fn rerank_model(&mut self, name: &str) -> PlanResult<()> {
        self.inner.rerank_model(name)
    }

    /// `rerank()` with a provider's model leaves its line as `embed()` does, with the source of `rerank()`.
    fn rerank(
        &mut self,
        name: &str,
        query: &str,
        texts: &[&str],
        out: &mut Vec<f64>,
    ) -> PlanResult<()> {
        self.inner.rerank(name, query, texts, out)?;
        if let Some(provider) = self.inner.provider_of(name) {
            let line =
                embedding_model_use(ModelUseSource::Rerank, name, Some(&provider), texts.len());
            self.uses.push(line);
        }
        Ok(())
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    /// A provider's model `remote/m` and a model of the cluster `local`, each vector one zero.
    struct Models;

    impl SqlEmbedder for Models {
        fn model(&mut self, _name: &str) -> PlanResult<SqlModel> {
            Ok(SqlModel { dimensions: 1, at_planning: false, rows_per_statement: None })
        }

        fn embed(
            &mut self,
            _name: &str,
            _mode: EmbedMode,
            texts: &[&str],
            out: &mut Vec<f32>,
        ) -> PlanResult<()> {
            out.extend(texts.iter().map(|_| 0.0));
            Ok(())
        }

        fn provider_of(&mut self, name: &str) -> Option<String> {
            (name == "remote/m" || name == "remote/r").then(|| "remote".to_owned())
        }

        fn rerank_model(&mut self, _name: &str) -> PlanResult<()> {
            Ok(())
        }

        fn rerank(
            &mut self,
            _name: &str,
            _query: &str,
            texts: &[&str],
            out: &mut Vec<f64>,
        ) -> PlanResult<()> {
            out.extend(texts.iter().map(|_| 0.5));
            Ok(())
        }
    }

    /// 026 T327 (FR-078): each batch `rerank()` sends to a provider leaves a line of the source of `rerank()`, with the
    /// model, the provider and the number of texts, never the texts; a cross encoder of the cluster leaves none.
    #[test]
    fn each_rerank_batch_sent_to_a_provider_leaves_a_line_without_its_texts() {
        let uses = EmbedUses::default();
        let mut e = Audited::new(Box::new(Models), uses.clone());
        let mut out = Vec::new();
        e.rerank("remote/r", "secret query", &["secret one", "secret two"], &mut out).unwrap();
        e.rerank("local/cross", "q", &["stays"], &mut out).unwrap();
        assert_eq!(out, [0.5, 0.5, 0.5]);
        assert!(e.rerank_model("remote/r").is_ok());
        let lines = std::mem::take(&mut *uses.0.lock().unwrap());
        let want = embedding_model_use(ModelUseSource::Rerank, "remote/r", Some("remote"), 2);
        assert_eq!(lines, [want]);
        assert!(!format!("{lines:?}").contains("secret"));
    }

    #[test]
    fn each_batch_sent_to_a_provider_leaves_a_line_without_its_texts() {
        let uses = EmbedUses::default();
        let mut e = Audited::new(Box::new(Models), uses.clone());
        let mut out = Vec::new();
        e.embed("remote/m", EmbedMode::Query, &["secret one", "secret two"], &mut out).unwrap();
        e.embed("local", EmbedMode::Query, &["stays"], &mut out).unwrap();
        e.embed("remote/m", EmbedMode::Document, &["secret three"], &mut out).unwrap();
        let lines = std::mem::take(&mut *uses.0.lock().unwrap());
        let want = |n| embedding_model_use(ModelUseSource::Embed, "remote/m", Some("remote"), n);
        assert_eq!(lines, [want(2), want(1)]);
        assert!(!format!("{lines:?}").contains("secret"));
        assert_eq!(uses, uses.clone());
        assert_ne!(uses, EmbedUses::default());
    }
}
