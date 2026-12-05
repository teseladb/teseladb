//! The models `chunks()` of the native SQL counts its tokens with on this node (026 FR-057, `contracts/sql-vector.md`):
//! the tokenizer of the `READY` model a call names, or of the default model without one, so that the passages are
//! those an index of that model makes.
//!
//! A model of level 1 counts with this process's copy of its file ([`embed_models::static_model`]), which carries its
//! whole tokenizer. A name the catalog does not have answers `EmbeddingModelNotFound`, and one that is not `READY`
//! `EmbeddingModelNotReady`. A model of level 3 is refused: its tokenizer is the provider's. A model of level 2, and a
//! model of level 1 whose copy this node does not hold yet, answer `EmbeddingModelNotReady`; so does the default model
//! while the binary carries no table for it (026 T061), which is the case today.

use std::collections::BTreeMap;
use std::sync::Arc;

use teseladb_embed::tokenizer::stream::Scratch;
use teseladb_meta::embedding_models::{
    EmbeddingModels, ModelEntry, ModelLevel, ModelSource, ModelState,
};
use teseladb_sql::table_chunks::{PassageModel, PassageModels};
use teseladb_sqlplan::common::Result as PlanResult;
use teseladb_wire::error::{
    BAD_VALUE, CommandError, EMBEDDING_MODEL_NOT_FOUND, EMBEDDING_MODEL_NOT_READY,
};

use crate::embed_models::{self, LoadedStatic};
use crate::sql_host::from_command;

/// Why the default model, or another built-in one, cannot count: the binary carries no table yet (026 T061).
pub(crate) const NO_DEFAULT_TABLE: &str =
    "this binary does not carry the table of the built-in models yet";

/// Where the catalog of models comes from: this node's copy of Group 0, asked for at the first call of a statement.
pub type CatalogOf = Box<dyn FnMut() -> Result<EmbeddingModels, CommandError>>;

/// The models of one statement, each resolved once.
pub struct NodePassages {
    catalog: CatalogOf,
    models: Option<EmbeddingModels>,
    resolved: BTreeMap<String, StaticPassage>,
}

impl NodePassages {
    /// The models of a statement, with the catalog `catalog` gives.
    #[must_use]
    pub fn new(catalog: CatalogOf) -> NodePassages {
        NodePassages { catalog, models: None, resolved: BTreeMap::new() }
    }
}

impl PassageModels for NodePassages {
    fn model(&mut self, name: Option<&str>) -> PlanResult<&mut dyn PassageModel> {
        let name = name.unwrap_or(teseladb_names::MODEL_DEFAULT);
        let shown = match name {
            teseladb_names::MODEL_DEFAULT => teseladb_names::MODEL_STATIC_MULTILINGUAL_1,
            other => other,
        };
        if !self.resolved.contains_key(shown) {
            if self.models.is_none() {
                self.models = Some((self.catalog)().map_err(from_command)?);
            }
            let models = self.models.as_ref().expect("read above");
            let passage = resolve(models, name, shown).map_err(from_command)?;
            self.resolved.insert(shown.to_owned(), passage);
        }
        let passage = self.resolved.get_mut(shown).expect("resolved above");
        Ok(passage)
    }
}

/// The newest `READY` version of `name`, or its newest version when none is.
pub(crate) fn entry_of<'m>(models: &'m EmbeddingModels, name: &str) -> Option<&'m ModelEntry> {
    let rank = |e: &ModelEntry| (e.state == ModelState::Ready, e.version);
    models.models.values().filter(|e| e.name == name).max_by_key(|e| rank(e))
}

/// The passage model of `shown` (the catalog's name for `asked`).
fn resolve(
    models: &EmbeddingModels,
    asked: &str,
    shown: &str,
) -> Result<StaticPassage, CommandError> {
    let not_here = |why: &str| {
        CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!(
                "embedding model {asked} cannot count the tokens of chunks() on this node: {why}"
            ),
        )
    };
    let default = asked == teseladb_names::MODEL_DEFAULT;
    let Some(entry) = entry_of(models, shown) else {
        return Err(match default {
            true => not_here(NO_DEFAULT_TABLE),
            false => CommandError::new(
                EMBEDDING_MODEL_NOT_FOUND,
                format!("embedding model not found: {asked}"),
            ),
        });
    };
    if entry.state != ModelState::Ready {
        return Err(CommandError::new(
            EMBEDDING_MODEL_NOT_READY,
            format!("embedding model not ready: {asked} is {:?}", entry.state),
        ));
    }
    match entry.level {
        ModelLevel::Provider => Err(CommandError::new(
            BAD_VALUE,
            format!("chunks() cannot count with {asked}: its tokenizer is the provider's"),
        )),
        ModelLevel::Encoder => {
            Err(not_here("this node reads the tokenizer of level-1 models only"))
        }
        ModelLevel::Static => match embed_models::static_model(&entry.sha256) {
            Some(loaded) => Ok(StaticPassage::new(loaded, entry.max_tokens)),
            None if default || entry.source == ModelSource::Builtin => {
                Err(not_here(NO_DEFAULT_TABLE))
            }
            None => Err(not_here("it does not hold its copy yet")),
        },
    }
}

/// A static model's tokenizer, over this process's copy of its file.
pub struct StaticPassage {
    loaded: Arc<LoadedStatic>,
    max_tokens: usize,
    scratch: Scratch,
    ids: Vec<u32>,
}

impl StaticPassage {
    /// The passage model of `loaded`, of `max_tokens` tokens at most.
    #[must_use]
    pub fn new(loaded: Arc<LoadedStatic>, max_tokens: u32) -> StaticPassage {
        let max_tokens = usize::try_from(max_tokens).unwrap_or(usize::MAX);
        StaticPassage { loaded, max_tokens, scratch: Scratch::new(), ids: Vec::new() }
    }
}

impl PassageModel for StaticPassage {
    fn count(&mut self, text: &str) -> usize {
        let model = self.loaded.model();
        // A file read whole builds its views; one that does not counts no token.
        let Ok(tokenizer) = model.tokenizer(self.loaded.bytes()) else { return 0 };
        self.ids.clear();
        let summary = tokenizer.encode(text, &mut self.scratch, &mut self.ids);
        // A text cut at the model's cap has more tokens than the cap: one more says it does not fit.
        summary.tokens + usize::from(summary.truncated)
    }

    fn max_tokens(&self) -> Option<usize> {
        Some(self.max_tokens)
    }
}

#[cfg(test)]
mod tests;
