//! The node's side of `$rerank` (026 FR-086, FR-088, `contracts/rerank.md`): the model the stage names, checked
//! against the tenant's catalog before any text leaves the pipeline, and what the stage scored, which `explain` with
//! `executionStats` shows as `rerank: {model, documentsScored, millis}`.

use std::cell::RefCell;
use std::time::Duration;

use teseladb_bson::{Document, Value};
use teseladb_search::definition::{ModelKind, ModelLevel, ModelState};

use super::search_indexes::EmbedCatalog;
use crate::error::{
    CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_KIND_MISMATCH,
    EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY,
};

/// Checks that `model` is a `READY` cross encoder of `catalog` that this cluster can run: a model of the catalog
/// needs inference threads, and a model of the tenant's provider is the provider's to score.
///
/// # Errors
///
/// `EmbeddingModelNotFound`, `EmbeddingModelKindMismatch`, `EmbeddingModelNotReady` or
/// `EmbeddingInferenceUnavailable`, in that order (`contracts/rerank.md`, «Errores»).
pub(crate) fn check_model(catalog: &EmbedCatalog, model: &str) -> Result<(), CommandError> {
    // The default model's alias names a model of the catalog, listed under its own name (F003).
    let listed = teseladb_names::catalog_model_name(model);
    let Some(entry) = catalog.models.iter().find(|m| m.name == listed) else {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_FOUND,
            format!("rerank model not found: {model}"),
        ));
    };
    if entry.kind != ModelKind::CrossEncoder {
        return Err(CommandError::new(
            EMBEDDING_MODEL_KIND_MISMATCH,
            format!(
                "{} needs a {} model, and {model} is {}",
                teseladb_names::STAGE_RERANK,
                ModelKind::CrossEncoder.name(),
                entry.kind.name()
            ),
        ));
    }
    if entry.state != ModelState::Ready {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("rerank model not ready: {model} is {}", entry.state.name()),
        ));
    }
    if entry.level == ModelLevel::Encoder && !catalog.inference_threads {
        return Err(CommandError::new(
            EMBEDDING_INFERENCE_UNAVAILABLE,
            format!("rerank model {model} needs inference threads, which this node does not run"),
        ));
    }
    Ok(())
}

/// The checks of a `$rerank` with `model` over database `db` on `backend`'s tenant: [`check_model`] against its
/// catalog, then [`check_embed`] with the caller's privileges.
///
/// # Errors
///
/// Those of [`check_model`] and [`check_embed`], and the catalog's when it cannot be read.
pub(crate) fn check_stage<B: super::Backend + ?Sized>(
    backend: &mut B,
    db: &str,
    model: &str,
) -> Result<(), CommandError> {
    let tenant = backend.tenant();
    let catalog = backend.embed_catalog(tenant)?;
    check_model(&catalog, model)?;
    let privileges = backend.privileges();
    check_embed(&catalog, model, privileges.as_deref(), db)
}

/// Checks that a caller with `privileges` (`None`: a node without authorization) may send texts to `model` from
/// database `db`: a model of the tenant's provider needs the `embed` action on the database besides the privileges of
/// `aggregate` (`contracts/rerank.md`, «Privilegios»); a model of the catalog needs nothing more.
///
/// # Errors
///
/// `Unauthorized` for a provider's model without the `embed` action on `db`.
pub(crate) fn check_embed(
    catalog: &EmbedCatalog,
    model: &str,
    privileges: Option<&[teseladb_auth::privileges::Privilege]>,
    db: &str,
) -> Result<(), CommandError> {
    let listed = teseladb_names::catalog_model_name(model);
    let provider =
        catalog.models.iter().any(|m| m.name == listed && m.level == ModelLevel::Provider);
    let target = teseladb_auth::authz::Target::database(db);
    let embed = teseladb_auth::actions::ActionType::Embed;
    if !provider || privileges.is_none_or(|p| teseladb_auth::authz::allows(p, &target, embed)) {
        return Ok(());
    }
    Err(CommandError::new(
        crate::error::UNAUTHORIZED,
        format!("not authorized on {db} to rerank with provider model {model}"),
    ))
}

/// What the `$rerank` stages of one run scored on this thread: the model, the documents and the time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Scored {
    model: String,
    documents: u64,
    took: Duration,
}

thread_local! {
    /// The scoring since the last [`take`]: a pipeline runs on the thread of its command, and `explain` reads it
    /// right after running the stages up to the `$rerank` it shows.
    static SCORED: RefCell<Scored> = RefCell::new(Scored::default());
}

/// Notes that `documents` texts were scored with `model` in `took`.
pub(crate) fn note(model: &str, documents: usize, took: Duration) {
    SCORED.with(|s| {
        let mut s = s.borrow_mut();
        if s.model != model {
            s.model = model.to_owned();
        }
        s.documents = s.documents.saturating_add(u64::try_from(documents).unwrap_or(u64::MAX));
        s.took = s.took.saturating_add(took);
    });
}

/// What was scored since the last call, which it forgets.
pub(crate) fn take() -> Scored {
    SCORED.with(|s| std::mem::take(&mut *s.borrow_mut()))
}

impl Scored {
    /// `rerank: {model, documentsScored, millis}` of `explain`, the model being `model` when nothing was scored.
    pub(crate) fn explained(&self, model: &str) -> Document {
        let shown = if self.model.is_empty() { model } else { self.model.as_str() };
        let millis = i64::try_from(self.took.as_millis()).unwrap_or(i64::MAX);
        Document::new()
            .with("model", shown)
            .with(
                "documentsScored",
                Value::Int64(i64::try_from(self.documents).unwrap_or(i64::MAX)),
            )
            .with("millis", Value::Int64(millis))
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;

    #[test]
    fn the_scoring_adds_up_until_it_is_taken() {
        let _ = take();
        note("m", 3, Duration::from_millis(2));
        note("m", 4, Duration::from_millis(5));
        let got = take();
        assert_eq!(got, Scored { model: "m".into(), documents: 7, took: Duration::from_millis(7) });
        assert_eq!(take(), Scored::default());
        let shown = got.explained("other");
        assert_eq!(shown.get("documentsScored"), Some(&Value::Int64(7)));
        assert_eq!(shown.get("millis"), Some(&Value::Int64(7)));
        assert_eq!(Scored::default().explained("x").get("model"), Some(&Value::from("x")));
    }

    /// F003 (`contracts/rerank.md`, «Errores»): the default model's alias names the static model of the catalog, which
    /// is not a cross encoder, so `$rerank` with it is a kind mismatch; a name the catalog lacks is not found.
    #[test]
    fn the_default_alias_is_a_model_of_another_kind() {
        use teseladb_search::definition::CatalogModel;
        let catalog = EmbedCatalog {
            models: vec![CatalogModel {
                name: teseladb_names::MODEL_STATIC_MULTILINGUAL_1.to_owned(),
                level: ModelLevel::Static,
                kind: ModelKind::Embedding,
                state: ModelState::Ready,
                dimensions: 256,
                matryoshka_dimensions: Vec::new(),
                max_tokens: Some(512),
                normalized: true,
            }],
            provider_configured: false,
            inference_threads: true,
            pins: Vec::new(),
        };
        let code = |name: &str| check_model(&catalog, name).map_err(|e| e.code);
        assert_eq!(code(teseladb_names::MODEL_DEFAULT), Err(EMBEDDING_MODEL_KIND_MISMATCH));
        assert_eq!(
            code(teseladb_names::MODEL_STATIC_MULTILINGUAL_1),
            Err(EMBEDDING_MODEL_KIND_MISMATCH)
        );
        assert_eq!(code("acme/none"), Err(EMBEDDING_MODEL_NOT_FOUND));
        let alias = check_model(&catalog, teseladb_names::MODEL_DEFAULT).unwrap_err();
        assert!(alias.errmsg.contains(teseladb_names::MODEL_DEFAULT), "{}", alias.errmsg);
    }

    /// 026 T327 (`contracts/rerank.md`, «Privilegios»): a provider's rerank model needs the `embed` action on the
    /// database; a cross encoder of the catalog does not, and a node without authorization checks nothing.
    #[test]
    fn a_providers_rerank_model_needs_the_embed_action_on_the_database() {
        use teseladb_auth::actions::ActionType;
        use teseladb_auth::privileges::{Privilege, Resource};
        use teseladb_search::definition::CatalogModel;
        let model = |name: &str, level| CatalogModel {
            name: name.to_owned(),
            level,
            kind: ModelKind::CrossEncoder,
            state: ModelState::Ready,
            dimensions: 1,
            matryoshka_dimensions: Vec::new(),
            max_tokens: None,
            normalized: true,
        };
        let catalog = EmbedCatalog {
            models: vec![
                model("remote/rr", ModelLevel::Provider),
                model("acme/cross", ModelLevel::Encoder),
            ],
            provider_configured: true,
            inference_threads: true,
            pins: Vec::new(),
        };
        let on = |db: &str, action| Privilege {
            resource: Resource::Ns { db: db.to_owned(), collection: String::new() },
            actions: vec![action],
        };
        let reads = [on("shop", ActionType::Find)];
        let embeds = [on("shop", ActionType::Find), on("shop", ActionType::Embed)];
        let elsewhere = [on("other", ActionType::Embed)];
        let refused = check_embed(&catalog, "remote/rr", Some(&reads), "shop").unwrap_err();
        assert_eq!(refused.code, crate::error::UNAUTHORIZED);
        assert!(check_embed(&catalog, "remote/rr", Some(&elsewhere), "shop").is_err());
        assert!(check_embed(&catalog, "remote/rr", Some(&embeds), "shop").is_ok());
        assert!(check_embed(&catalog, "remote/rr", None, "shop").is_ok());
        assert!(check_embed(&catalog, "acme/cross", Some(&reads), "shop").is_ok());
    }
}
