//! What the embedding of a text of a statement shares between the levels of its model (026 FR-039): the kernel of this CPU
//! for the static models, the vector an encoder gave and the errors of a text that no model embeds.

use std::sync::OnceLock;

use teseladb_embed::query::QueryEmbedError;
use teseladb_embed::static_model::kernels::RowSums;

use crate::error::{
    BAD_VALUE, CommandError, EMBEDDING_DIMENSION_MISMATCH, EMBEDDING_INFERENCE_UNAVAILABLE,
    EMBEDDING_MODEL_REJECTED,
};

/// The dense vector of one text's output of the encoder of model `name`.
pub(crate) fn encoded_vector(
    name: &str,
    out: Option<teseladb_embed::encoder::job::TextOutput>,
) -> Result<Vec<f32>, CommandError> {
    use teseladb_embed::encoder::job::Embedding;
    match out.map(|o| o.result) {
        Some(Ok(Embedding::Dense(v))) => Ok(v),
        Some(Ok(Embedding::Sparse(_))) => Err(CommandError::new(
            BAD_VALUE,
            format!("embedding model {name} gives the weights of terms, not a vector"),
        )),
        Some(Ok(Embedding::Score(_))) => Err(CommandError::new(
            BAD_VALUE,
            format!("embedding model {name} scores pairs of texts, not a vector"),
        )),
        Some(Err(why)) => Err(CommandError::new(
            BAD_VALUE,
            format!("embedding model {name} gives no vector: {why}"),
        )),
        None => Err(CommandError::new(
            EMBEDDING_INFERENCE_UNAVAILABLE,
            format!("embedding model {name} gave no output"),
        )),
    }
}

/// The kernel of the row sums of this CPU, chosen once.
pub(crate) fn kernel() -> RowSums {
    static KERNEL: OnceLock<RowSums> = OnceLock::new();
    *KERNEL.get_or_init(RowSums::detect)
}

/// The error of a query text model `name` does not embed: `BadValue` for a text longer than the model or without a
/// vector, `EmbeddingDimensionMismatch` for dimensions the model does not have.
pub(crate) fn query_error(name: &str, e: &QueryEmbedError) -> CommandError {
    let code = match e {
        QueryEmbedError::TooLong { .. } | QueryEmbedError::NoVector => BAD_VALUE,
        QueryEmbedError::Dimensions { .. } => EMBEDDING_DIMENSION_MISMATCH,
        QueryEmbedError::Model(_) => EMBEDDING_MODEL_REJECTED,
    };
    CommandError::new(code, format!("embedding model {name}: {e}"))
}
