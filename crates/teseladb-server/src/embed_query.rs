//! The embedding of a query text on the coordinator (026 FR-039, `contracts/embed-index.md`, «Consulta»).
//!
//! `$vectorSearch` with `query` and the `vectorSearch` operator of `$search` with text hand their text here once, on
//! the core that coordinates the query, and the vector goes to the ranges with the query (011 FR-017). The model is
//! the one the index pins for the field (FR-017): the pin names its version and the SHA-256 of its file, and this
//! node's copy of Group 0 has to have that model `READY` with that file.
//!
//! What each level does on this node:
//!
//! - Level 1, the static model, runs on the core itself with [`teseladb_embed::query`], microseconds per text, and
//!   refuses a text longer than the model instead of cutting it. The core needs the model's tokenizer, and the file
//!   of a static model keeps its vocabulary but not the rest of its tokenizer (the Unigram scores and character map,
//!   the WordPiece settings; `contracts/model-catalog.md`, «Fichero de modelo»): until the file carries them (026
//!   T060, T076, T093) the query answers `EmbeddingModelNotReady`.
//! - Level 2 answers `EmbeddingInferenceUnavailable` until the inference threads of phase 4 run encoders (T316).
//! - Level 3 answers `EmbeddingProviderUnavailable` until the provider's client of phase 5 sends texts (T187).

use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelKey, ModelLevel, ModelState,
};
use teseladb_meta::indexes::SearchModelPin;
use teseladb_wire::commands::QueryToEmbed;
use teseladb_wire::error::{
    CommandError, EMBEDDING_INFERENCE_UNAVAILABLE, EMBEDDING_MODEL_NOT_FOUND,
    EMBEDDING_MODEL_NOT_READY, EMBEDDING_PROVIDER_UNAVAILABLE,
};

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
    let entry = pinned_entry(models, pin)?;
    match entry.level {
        ModelLevel::Static => Err(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!(
                "embedding model {} cannot embed queries on this node: its model file does not carry its tokenizer",
                entry.name
            ),
        )),
        ModelLevel::Encoder => Err(CommandError::new(
            EMBEDDING_INFERENCE_UNAVAILABLE,
            format!(
                "embedding model {} needs inference threads, which this node does not run",
                entry.name
            ),
        )),
        ModelLevel::Provider => Err(provider_unavailable(&entry.name)),
    }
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

fn provider_unavailable(name: &str) -> CommandError {
    CommandError::new(
        EMBEDDING_PROVIDER_UNAVAILABLE,
        format!(
            "embedding model {name} is a provider's, and this node does not send texts to providers"
        ),
    )
}
