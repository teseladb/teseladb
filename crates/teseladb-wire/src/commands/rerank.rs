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
    let Some(entry) = catalog.models.iter().find(|m| m.name == model) else {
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
}
