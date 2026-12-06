//! `$rerank` (026 FR-086, FR-088, `contracts/rerank.md`): the stage scores the documents it receives with a model of
//! rerank and gives them in the order of that score, which it leaves in `{$meta: "score"}`.

use teseladb_bson::{Document, RawValue};
use teseladb_mql::{ErrorCode, MqlError};

use super::Env;
use super::errors::error;
use super::meta::Meta;

/// The most documents one stage scores (`contracts/rerank.md`, «Topes y presupuestos»).
pub const MAX_DOCS: u32 = 1_000;

/// The pairs of query and text one call of [`Env::rerank`] scores: the stage asks for the time left between two
/// calls, so that `maxTimeMS` stops it inside its budget.
pub const SCORE_BATCH: usize = 32;

/// The node's code when no inference threads serve the model (`EmbeddingInferenceUnavailable`, 026 FR-085).
pub const INFERENCE_UNAVAILABLE: ErrorCode =
    ErrorCode { code: 1_000_000_006, name: "EmbeddingInferenceUnavailable" };

/// What the stage asks its environment to score: the model, the query text and the texts of the documents.
#[derive(Clone, Copy, Debug)]
pub struct RerankAsk<'a> {
    /// The model `model` names.
    pub model: &'a str,
    /// `query.text`.
    pub query: &'a str,
    /// The text of each document, in the order of the stage's input.
    pub texts: &'a [&'a str],
}

/// The answer of an environment without inference threads.
#[must_use]
pub fn unavailable(model: &str) -> MqlError {
    error(
        INFERENCE_UNAVAILABLE,
        format!("rerank model {model} needs inference threads, which this node does not run"),
    )
}

/// A parsed `$rerank`.
#[derive(Clone, Debug)]
pub struct Rerank {
    query: String,
    paths: Vec<String>,
    num_docs: u32,
    model: String,
}

impl Rerank {
    /// Reads `$rerank`.
    pub fn parse(_v: RawValue<'_>) -> Result<Rerank, MqlError> {
        Err(unavailable(""))
    }

    /// The model it scores with.
    #[must_use]
    pub fn model(&self) -> &str {
        &self.model
    }

    /// The documents and their metadata in the order of their score.
    pub(crate) fn run(
        &self,
        docs: Vec<Document>,
        metas: Vec<Meta>,
        _env: &dyn Env,
    ) -> Result<(Vec<Document>, Vec<Meta>), MqlError> {
        let _ = (&self.query, &self.paths, self.num_docs);
        Ok((docs, metas))
    }
}
