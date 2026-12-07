//! The import of a model of one's own (026 FR-089, FR-125, `contracts/onnx-import.md`): from a model in the graph
//! format to the model file of the executor `graph`.
//!
//! - [`pipeline`], the ten steps of the contract, from the bytes of the file to the model file.
//! - [`halfs`], the conversion of the 16-bit floats to `f32`; [`scope`], the check of the operators against the
//!   executor's; [`graph_edit`], the inference that keeps the shape it infers, the outputs the descriptor does not
//!   read and the compaction of the table of weights.
//! - [`descriptor`], the inputs and the output against the kind of output, and the descriptor with its `architecture`
//!   parameters; [`selftest`], the run of the result on the fixed set of texts.
//! - [`tokenizer_config`], the tokenizer read from `tokenizer.json`, which an import from ONNX takes through
//!   [`ImportTokenizer`]; [`config`], the import of a static model from safetensors with its `config.json`.
//! - [`sparse`], the query weight table and the activation of a sparse model.
//! - [`error`], why an import is refused.
//!
//! The importer runs outside the node and reads no file: the bytes of the model, of its files of external data and of
//! its `tokenizer.json` and `config.json` come from whoever calls it (the server's admin command).

pub mod config;
pub mod descriptor;
pub mod error;
pub mod graph_edit;
pub mod halfs;
pub mod pipeline;
pub mod scope;
pub mod selftest;
pub mod sparse;
pub mod tokenizer_config;

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
pub(crate) mod tests;

pub use config::{StaticConfig, StaticSources, import_static, read_config};
pub use error::ImportError;
pub use pipeline::{Imported, Step, import_onnx};
pub use sparse::{SparseActivation, read_query_weights};
pub use tokenizer_config::TokenizerConfig;

use crate::executor::{ACTIVATION_IDENTITY, ACTIVATION_SIGMOID};
use crate::tokenizer::graph_settings::GraphTokenizerSettings;
use crate::weights::descriptor::{Kind, Pooling, TokenizerKind};
use crate::weights::model_writer::TensorData;

/// Name of the input of the token identifiers that the exporters of the test list write.
pub const DEFAULT_INPUT_IDS: &str = "input_ids";
/// Name of the input of the attention mask, the same.
pub const DEFAULT_ATTENTION_MASK: &str = "attention_mask";
/// Name of the input of the token types, the same; a graph without it does not take them.
pub const DEFAULT_TOKEN_TYPE_IDS: &str = "token_type_ids";
/// Outputs of an embedding model that the exporters write, in the order they are looked for.
pub const DEFAULT_EMBEDDING_OUTPUTS: [&str; 3] =
    ["sentence_embedding", "last_hidden_state", "token_embeddings"];
/// Output of a cross encoder and of a sparse model that the exporters write.
pub const DEFAULT_LOGITS_OUTPUT: &str = "logits";
/// Maximum length when the options give none.
pub const DEFAULT_MAX_TOKENS: u32 = 512;

/// Whether the importer quantizes (`--quantize`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quantize {
    /// The graph keeps the types it has.
    None,
    /// The original's dynamic quantization in its default configuration.
    Dynamic,
}

/// The activation of the score of a cross encoder (`--score-activation`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScoreActivation {
    /// The score as the graph gives it.
    Identity,
    /// The score through the logistic function.
    Sigmoid,
}

impl ScoreActivation {
    /// Its name in the descriptor.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            ScoreActivation::Identity => ACTIVATION_IDENTITY,
            ScoreActivation::Sigmoid => ACTIVATION_SIGMOID,
        }
    }
}

/// What the file of the model does not say (`contracts/onnx-import.md`, «Entradas»).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportOptions {
    /// Name in the catalog, `<organization>/<name>`.
    pub name: String,
    /// Version of the model.
    pub version: u32,
    /// License that whoever imports declares.
    pub license: String,
    /// What the model produces.
    pub kind: Kind,
    /// How the vectors of the tokens become the vector of the text.
    pub pooling: Pooling,
    /// Whether the output is normalized.
    pub normalize: bool,
    /// Prefix of a query.
    pub query_prefix: String,
    /// Prefix of a document.
    pub document_prefix: String,
    /// Maximum length in tokens.
    pub max_tokens: u32,
    /// Matryoshka dimensions, increasing.
    pub matryoshka_dimensions: Vec<u32>,
    /// The input of the token identifiers.
    pub input_ids: String,
    /// The input of the attention mask.
    pub attention_mask: String,
    /// The input of the token types; `None` takes [`DEFAULT_TOKEN_TYPE_IDS`] when the graph has it.
    pub token_type_ids: Option<String>,
    /// The output that is read; `None` takes the one the exporters write for the kind.
    pub output: Option<String>,
    /// The activation of the score of a cross encoder.
    pub score_activation: ScoreActivation,
    /// Whether the importer quantizes.
    pub quantize: Quantize,
    /// The first columns a static model's table keeps (026 FR-005); `None` keeps them all. A graph keeps its output.
    pub dimensions: Option<u32>,
    /// The query weight table of a sparse model (`--query-weights`), float32 in little-endian, one per token, as
    /// [`sparse::read_query_weights`] gives it.
    pub query_weights: Option<Vec<u8>>,
    /// The activation of a sparse model's output (`--sparse-activation`); `None` takes `relu` in a sparse model.
    pub sparse_activation: Option<SparseActivation>,
}

impl ImportOptions {
    /// The options of a model with the defaults of the command for everything else.
    #[must_use]
    pub fn new(name: &str, license: &str, kind: Kind) -> ImportOptions {
        ImportOptions {
            name: name.to_string(),
            version: 1,
            license: license.to_string(),
            kind,
            pooling: Pooling::Mean,
            normalize: false,
            query_prefix: String::new(),
            document_prefix: String::new(),
            max_tokens: DEFAULT_MAX_TOKENS,
            matryoshka_dimensions: Vec::new(),
            input_ids: DEFAULT_INPUT_IDS.to_string(),
            attention_mask: DEFAULT_ATTENTION_MASK.to_string(),
            token_type_ids: None,
            output: None,
            score_activation: ScoreActivation::Identity,
            quantize: Quantize::None,
            dimensions: None,
            query_weights: None,
            sparse_activation: None,
        }
    }
}

/// The tokenizer of the model, read from its `tokenizer.json` by whoever calls the importer.
pub trait ImportTokenizer {
    /// Its algorithm.
    fn kind(&self) -> TokenizerKind;
    /// The version of its implementation.
    fn version(&self) -> u32;
    /// The vocabulary already indexed, as the model file carries it.
    fn vocabulary(&self) -> &[u8];
    /// The number of tokens of the vocabulary.
    fn vocabulary_size(&self) -> usize;
    /// The token identifier of the padding.
    fn padding_token(&self) -> u32;
    /// The token identifiers of a text with the special tokens of the model, at most `max_tokens`.
    fn encode(&self, text: &str, max_tokens: usize) -> Vec<u32>;
    /// Its settings, which the model file carries in `architecture` under `tokenizer.*`.
    fn settings(&self) -> GraphTokenizerSettings<'_>;
    /// Its tensors beside the vocabulary, which the model file carries so the node cuts as the import did.
    fn tensors(&self) -> Vec<TensorData<'_>>;
}
