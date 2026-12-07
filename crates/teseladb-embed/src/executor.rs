//! The executor a model names in the catalog and in its model file (`static` or `graph`), with the tensors each one
//! defines and the check of its parameters (`contracts/model-catalog.md`, «Ejecutores»; 026 FR-011, FR-119).
//!
//! `static` runs the sum of rows of `contracts/static-model.md`: its tensors are the int8 table of rows per token, the
//! weight of each token and the indexed vocabulary, and its parameter is the scale of the table. A node embeds
//! queries and documents with the file alone, so the file also carries the rest of its tokenizer: the Unigram scores
//! and character map of a Unigram tokenizer, the added tokens of either, and the scalar settings of each kind in
//! `architecture` under `tokenizer.*`. A file without one of them, or with one its tokenizer does not have, is refused.
//! `graph` runs the
//! graph of operators of the file between the native input and output steps of `contracts/encoder.md`: its tensors
//! are the vocabulary and the weights of the graph, named `graph/…` and referenced by index from the graph section,
//! and its parameters are those of `contracts/encoder.md`. It carries its whole tokenizer too: the tensors and
//! settings of a static model's for WordPiece and Unigram, the merges, added tokens and settings of a BPE tokenizer,
//! which only `graph` runs, and for any of them the special tokens, the pair template, the truncation and the padding.
//! A sparse model of `graph` also carries its query weight table, `query_weights`, and the activation of its output.
//! Adding an executor is adding a variant here with its code.

use teseladb_infer::model::{Graph, section::read_section};
use teseladb_infer::schema::{OPERATOR_SET_VERSION, SchemaError, resolve};

use crate::tokenizer::graph_settings::PairTemplate;
use crate::tokenizer::settings::ascii_mask;
use crate::weights::descriptor::{Descriptor, Kind, Level, ParamValue, TokenizerKind};
use crate::weights::format::DType;
use crate::weights::model_file::{Entry, ModelFileError};

/// Name of the executor of the static model.
pub const STATIC_NAME: &str = "static";
/// Name of the executor of graphs.
pub const GRAPH_NAME: &str = "graph";
/// Version of the operator set of this binary's executor of graphs, which each node announces: the set of operators of
/// `teseladb-infer` (026 FR-118).
pub const GRAPH_OPERATOR_SET: u32 = OPERATOR_SET_VERSION;

/// Scale of the int8 table of a static model (float32, finite and positive).
pub const PARAM_SCALE: &str = "scale";
/// Graph input that receives the token identifiers.
pub const PARAM_INPUT_IDS: &str = "inputIds";
/// Graph input that receives the attention mask.
pub const PARAM_ATTENTION_MASK: &str = "attentionMask";
/// Graph input that receives the token types, in the models that have it.
pub const PARAM_TOKEN_TYPE_IDS: &str = "tokenTypeIds";
/// Graph output that is read.
pub const PARAM_OUTPUT: &str = "output";
/// Token identifier of the padding.
pub const PARAM_PADDING_TOKEN: &str = "paddingToken";
/// Activation of the score of a cross encoder.
pub const PARAM_SCORE_ACTIVATION: &str = "scoreActivation";
/// Lowest operator set that runs the whole graph.
pub const PARAM_OPERATOR_SET: &str = "operatorSet";
/// Bound of the memory of the prepared model.
pub const PARAM_MEMORY_BYTES: &str = "memoryBytes";
/// Activation of a sparse model's output before the maximum over the tokens.
pub const PARAM_SPARSE_ACTIVATION: &str = "sparseActivation";

/// Id of the unknown token of a static model's tokenizer.
pub const PARAM_TOKENIZER_UNKNOWN_ID: &str = "tokenizer.unknownId";
/// Characters per token of the cut before tokenizing (the median length in characters of the pieces), 0 for a tokenizer
/// without a cap.
pub const PARAM_TOKENIZER_CHARS_PER_TOKEN: &str = "tokenizer.charsPerToken";
/// Whether the unknown token is dropped from the ids (1) or kept (0).
pub const PARAM_TOKENIZER_DROP_UNKNOWN: &str = "tokenizer.dropUnknown";
/// WordPiece: lowercase (1) or not (0).
pub const PARAM_TOKENIZER_LOWERCASE: &str = "tokenizer.lowercase";
/// WordPiece: strip the accents (1) or not (0), the value the original's unset switch resolves to.
pub const PARAM_TOKENIZER_STRIP_ACCENTS: &str = "tokenizer.stripAccents";
/// WordPiece: clean the text of control characters (1) or not (0).
pub const PARAM_TOKENIZER_CLEAN_TEXT: &str = "tokenizer.cleanText";
/// WordPiece: space the CJK ideographs apart (1) or not (0).
pub const PARAM_TOKENIZER_CHINESE_CHARS: &str = "tokenizer.handleChineseChars";
/// WordPiece: the prefix of a piece that continues a word.
pub const PARAM_TOKENIZER_CONTINUATION_PREFIX: &str = "tokenizer.continuationPrefix";
/// WordPiece: the longest word in characters; a longer one is the unknown token.
pub const PARAM_TOKENIZER_MAX_WORD_CHARS: &str = "tokenizer.maxWordChars";
/// Unigram: the ASCII characters that get a space on each side, each once.
pub const PARAM_TOKENIZER_SPACED_ASCII: &str = "tokenizer.spacedAscii";
/// Unigram: fold each run of white space into one space and strip the ends (1) or not (0).
pub const PARAM_TOKENIZER_COLLAPSE_WHITESPACE: &str = "tokenizer.collapseWhitespace";
/// Unigram: cut each word on its own, its paths starting at score 0, as the original does after a split on white
/// space (1), or carry the best score from word to word (0, also when the key is not there).
pub const PARAM_TOKENIZER_WORDS_APART: &str = "tokenizer.wordsApart";
/// BPE: the pieces are the bytes of the text written as characters (1) or its characters (0).
pub const PARAM_TOKENIZER_BYTE_LEVEL: &str = "tokenizer.byteLevel";
/// BPE: a space is put before the text (1) or not (0).
pub const PARAM_TOKENIZER_ADD_PREFIX_SPACE: &str = "tokenizer.addPrefixSpace";
/// BPE: the prefix of a piece that continues a word, empty without one.
pub const PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX: &str = "tokenizer.continuingSubwordPrefix";
/// BPE: a word that is a piece of the vocabulary is that piece without merging (1), or is always merged (0).
pub const PARAM_TOKENIZER_IGNORE_MERGES: &str = "tokenizer.ignoreMerges";
/// BPE: the expression that splits the text into words before the merges, one of [`SPLIT_PATTERNS`], empty for
/// none.
pub const PARAM_TOKENIZER_SPLIT_PATTERN: &str = "tokenizer.splitPattern";
/// Graph: the id of the special token before a text, [`NO_TOKEN`] without one.
pub const PARAM_TOKENIZER_CLS_ID: &str = "tokenizer.clsId";
/// Graph: the id of the special token after a text, [`NO_TOKEN`] without one.
pub const PARAM_TOKENIZER_SEP_ID: &str = "tokenizer.sepId";
/// Graph: the id of the padding token.
pub const PARAM_TOKENIZER_PAD_ID: &str = "tokenizer.padId";
/// Graph: the template of a pair of texts (`crate::tokenizer::graph_settings::PairTemplate`).
pub const PARAM_TOKENIZER_PAIR_TEMPLATE: &str = "tokenizer.pairTemplate";
/// Graph: the truncation of the original's tokenizer in tokens, 0 without one.
pub const PARAM_TOKENIZER_MAX_TOKENS: &str = "tokenizer.maxTokens";
/// Graph: the side the padding goes on, [`PADDING_RIGHT`] or [`PADDING_LEFT`].
pub const PARAM_TOKENIZER_PADDING_SIDE: &str = "tokenizer.paddingSide";

/// The value of `tokenizer.clsId` and `tokenizer.sepId` of a tokenizer without that special token: no id of a
/// vocabulary of the limits is this large.
pub const NO_TOKEN: u64 = u32::MAX as u64;
/// Padding after the ids.
pub const PADDING_RIGHT: &str = "right";
/// Padding before the ids.
pub const PADDING_LEFT: &str = "left";
/// The split of a text into words this binary runs before the BPE merges, by its expression as the original writes
/// it: letters with their case and marks and an English contraction, runs of up to three digits, punctuation with a
/// space before it and line breaks after it, and white space.
pub const SPLIT_LETTERS_DIGITS_PUNCTUATION: &str = "[^\\r\\n\\p{L}\\p{N}]?[\\p{Lu}\\p{Lt}\\p{Lm}\\p{Lo}\\p{M}]*[\\p{Ll}\\p{Lm}\\p{Lo}\\p{M}]+(?i:'s|'t|'re|'ve|'m|'ll|'d)?|[^\\r\\n\\p{L}\\p{N}]?[\\p{Lu}\\p{Lt}\\p{Lm}\\p{Lo}\\p{M}]+[\\p{Ll}\\p{Lm}\\p{Lo}\\p{M}]*(?i:'s|'t|'re|'ve|'m|'ll|'d)?|\\p{N}{1,3}| ?[^\\s\\p{L}\\p{N}]+[\\r\\n/]*|\\s*[\\r\\n]+|\\s+(?!\\S)|\\s+";
/// The splits before the merges this binary runs; the empty text is no split.
pub const SPLIT_PATTERNS: [&str; 2] = ["", SPLIT_LETTERS_DIGITS_PUNCTUATION];

/// The score of a cross encoder as the graph gives it.
pub const ACTIVATION_IDENTITY: &str = "identity";
/// The score of a cross encoder through the logistic function.
pub const ACTIVATION_SIGMOID: &str = "sigmoid";
/// `log(1 + ReLU(x))`, an activation of a sparse model's output, by its original's name.
pub const SPARSE_RELU: &str = "relu";
/// `log(1 + log(1 + ReLU(x)))`, the other one, by its original's name.
pub const SPARSE_LOG1P_RELU: &str = "log1p_relu";
/// The query weight table of a sparse model, one float32 per token of the vocabulary.
pub const TENSOR_QUERY_WEIGHTS: &str = "query_weights";

/// The int8 rows of a static model, one per token: `[vocabulary, dimensions]`.
pub const TENSOR_EMBEDDINGS: &str = "embeddings";
/// The weight of each token of a static model: `[vocabulary]`.
pub const TENSOR_TOKEN_WEIGHTS: &str = "token_weights";
/// The vocabulary as the search structure the tokenizer reads in place: `[bytes]`.
pub const TENSOR_VOCABULARY: &str = "vocabulary";
/// The score of each Unigram piece, in the order of the ids: `[vocabulary]` of f64.
pub const TENSOR_UNIGRAM_SCORES: &str = "unigram_scores";
/// The precompiled character map of a Unigram tokenizer's normalizer, as the original has it; empty without one.
pub const TENSOR_CHARSMAP: &str = "charsmap";
/// The added tokens of the tokenizer, each with its id and its flags; empty without any.
pub const TENSOR_ADDED_TOKENS: &str = "added_tokens";
/// The merges of a BPE tokenizer in their order of priority: a u32 count, then the ids of the two pieces of each.
pub const TENSOR_BPE_MERGES: &str = "bpe_merges";
/// Prefix of the names of the weights of a graph.
pub const GRAPH_WEIGHT_PREFIX: &str = "graph/";

/// Longest maximum length of a static model (`contracts/model-catalog.md`, «Límites»).
pub const STATIC_MAX_TOKENS: u32 = 16_384;
/// Longest maximum length of a graph model.
pub const GRAPH_MAX_TOKENS: u32 = 8_192;
/// Largest vocabulary of a static model.
pub const STATIC_MAX_VOCABULARY: u64 = 1_000_000;

/// A tensor an executor needs, with its type and its number of dimensions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TensorSpec {
    /// Its name.
    pub name: &'static str,
    /// Type of its elements.
    pub dtype: DType,
    /// Number of dimensions.
    pub rank: usize,
}

const STATIC_TENSORS: &[TensorSpec] = &[
    TensorSpec { name: TENSOR_EMBEDDINGS, dtype: DType::I8, rank: 2 },
    TensorSpec { name: TENSOR_TOKEN_WEIGHTS, dtype: DType::U8, rank: 1 },
    TensorSpec { name: TENSOR_VOCABULARY, dtype: DType::U8, rank: 1 },
];

const GRAPH_TENSORS: &[TensorSpec] =
    &[TensorSpec { name: TENSOR_VOCABULARY, dtype: DType::U8, rank: 1 }];

const ADDED_TOKENS: TensorSpec =
    TensorSpec { name: TENSOR_ADDED_TOKENS, dtype: DType::U8, rank: 1 };
const WORDPIECE_TENSORS: &[TensorSpec] = &[ADDED_TOKENS];
const UNIGRAM_TENSORS: &[TensorSpec] = &[
    TensorSpec { name: TENSOR_UNIGRAM_SCORES, dtype: DType::F64, rank: 1 },
    TensorSpec { name: TENSOR_CHARSMAP, dtype: DType::U8, rank: 1 },
    ADDED_TOKENS,
];

const BPE_TENSORS: &[TensorSpec] =
    &[TensorSpec { name: TENSOR_BPE_MERGES, dtype: DType::U8, rank: 1 }, ADDED_TOKENS];

const STATIC_PARAMETERS: &[&str] = &[PARAM_SCALE];

const BPE_PARAMETERS: &[&str] = &[
    PARAM_TOKENIZER_BYTE_LEVEL,
    PARAM_TOKENIZER_ADD_PREFIX_SPACE,
    PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX,
    PARAM_TOKENIZER_IGNORE_MERGES,
    PARAM_TOKENIZER_SPLIT_PATTERN,
];
/// The special tokens, the truncation and the padding every tokenizer of a graph model has.
const GRAPH_TOKENIZER_PARAMETERS: &[&str] = &[
    PARAM_TOKENIZER_CLS_ID,
    PARAM_TOKENIZER_SEP_ID,
    PARAM_TOKENIZER_PAD_ID,
    PARAM_TOKENIZER_PAIR_TEMPLATE,
    PARAM_TOKENIZER_MAX_TOKENS,
    PARAM_TOKENIZER_PADDING_SIDE,
];

/// The settings every tokenizer of a static model has.
const TOKENIZER_PARAMETERS: [&str; 3] =
    [PARAM_TOKENIZER_UNKNOWN_ID, PARAM_TOKENIZER_CHARS_PER_TOKEN, PARAM_TOKENIZER_DROP_UNKNOWN];
/// The switches of the BERT normalizer of a WordPiece tokenizer, each 0 or 1.
const WORDPIECE_SWITCHES: [&str; 4] = [
    PARAM_TOKENIZER_LOWERCASE,
    PARAM_TOKENIZER_STRIP_ACCENTS,
    PARAM_TOKENIZER_CLEAN_TEXT,
    PARAM_TOKENIZER_CHINESE_CHARS,
];
const WORDPIECE_PARAMETERS: &[&str] = &[
    PARAM_TOKENIZER_LOWERCASE,
    PARAM_TOKENIZER_STRIP_ACCENTS,
    PARAM_TOKENIZER_CLEAN_TEXT,
    PARAM_TOKENIZER_CHINESE_CHARS,
    PARAM_TOKENIZER_CONTINUATION_PREFIX,
    PARAM_TOKENIZER_MAX_WORD_CHARS,
];
const UNIGRAM_PARAMETERS: &[&str] = &[
    PARAM_TOKENIZER_SPACED_ASCII,
    PARAM_TOKENIZER_COLLAPSE_WHITESPACE,
    PARAM_TOKENIZER_WORDS_APART,
];

/// Most characters per token of the cut before tokenizing: the median length of a piece, well under this in every
/// vocabulary.
pub const MAX_CHARS_PER_TOKEN: u64 = 64;

const GRAPH_PARAMETERS: &[&str] = &[
    PARAM_INPUT_IDS,
    PARAM_ATTENTION_MASK,
    PARAM_TOKEN_TYPE_IDS,
    PARAM_OUTPUT,
    PARAM_PADDING_TOKEN,
    PARAM_SCORE_ACTIVATION,
    PARAM_OPERATOR_SET,
    PARAM_MEMORY_BYTES,
    PARAM_SPARSE_ACTIVATION,
];

/// The tensor a sparse model of `graph` has beside the others.
const SPARSE_TENSORS: &[TensorSpec] =
    &[TensorSpec { name: TENSOR_QUERY_WEIGHTS, dtype: DType::F32, rank: 1 }];

/// An executor this binary has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Executor {
    /// The sum of rows of the static model (level 1).
    Static,
    /// The executor of graphs (level 2).
    Graph,
}

impl Executor {
    /// The executors this binary has, which the node announces.
    pub const ALL: [Executor; 2] = [Executor::Static, Executor::Graph];

    /// The executor of a name, if the binary has it.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Executor> {
        Executor::ALL.into_iter().find(|e| e.name() == name)
    }

    /// Its name in the descriptor and in the catalog.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Executor::Static => STATIC_NAME,
            Executor::Graph => GRAPH_NAME,
        }
    }

    /// The level of the models it runs.
    #[must_use]
    pub const fn level(self) -> Level {
        match self {
            Executor::Static => Level::Static,
            Executor::Graph => Level::Encoder,
        }
    }

    /// The kinds of model it runs.
    #[must_use]
    pub const fn kinds(self) -> &'static [Kind] {
        match self {
            Executor::Static => &[Kind::Embedding],
            Executor::Graph => &[Kind::Embedding, Kind::CrossEncoder, Kind::Sparse],
        }
    }

    /// The tensors every file of this executor has. A `graph` file also has the weights of its graph, named with
    /// [`GRAPH_WEIGHT_PREFIX`].
    #[must_use]
    pub const fn tensors(self) -> &'static [TensorSpec] {
        match self {
            Executor::Static => STATIC_TENSORS,
            Executor::Graph => GRAPH_TENSORS,
        }
    }

    /// The parameters of `architecture` it reads.
    #[must_use]
    pub const fn parameters(self) -> &'static [&'static str] {
        match self {
            Executor::Static => STATIC_PARAMETERS,
            Executor::Graph => GRAPH_PARAMETERS,
        }
    }

    /// The tensors of a tokenizer of `kind` in a file of this executor, beside [`Executor::tensors`]: what the
    /// tokenizer needs to cut like the original, the same for WordPiece and Unigram in both executors, and the merges
    /// and added tokens of a BPE tokenizer, which only `graph` runs.
    #[must_use]
    pub const fn tokenizer_tensors(self, kind: TokenizerKind) -> &'static [TensorSpec] {
        match (self, kind) {
            (_, TokenizerKind::WordPiece) => WORDPIECE_TENSORS,
            (_, TokenizerKind::Unigram) => UNIGRAM_TENSORS,
            (Executor::Graph, TokenizerKind::Bpe) => BPE_TENSORS,
            (Executor::Static, TokenizerKind::Bpe) => &[],
        }
    }

    /// The settings of `architecture` of a tokenizer of `kind` in a file of this executor, beside
    /// [`Executor::parameters`]: those of its kind and, in a `graph` file, its special tokens, truncation and padding.
    #[must_use]
    pub fn tokenizer_parameters(self, kind: TokenizerKind) -> Vec<&'static str> {
        let own: Vec<&str> = match kind {
            TokenizerKind::WordPiece => {
                TOKENIZER_PARAMETERS.iter().chain(WORDPIECE_PARAMETERS).copied().collect()
            }
            TokenizerKind::Unigram => {
                TOKENIZER_PARAMETERS.iter().chain(UNIGRAM_PARAMETERS).copied().collect()
            }
            TokenizerKind::Bpe if self == Executor::Graph => BPE_PARAMETERS.to_vec(),
            TokenizerKind::Bpe => return Vec::new(),
        };
        match self {
            Executor::Static => own,
            Executor::Graph => {
                own.into_iter().chain(GRAPH_TOKENIZER_PARAMETERS.iter().copied()).collect()
            }
        }
    }

    /// Whether this executor runs a tokenizer of `kind`.
    #[must_use]
    pub const fn runs_tokenizer(self, kind: TokenizerKind) -> bool {
        match self {
            Executor::Static => !matches!(kind, TokenizerKind::Bpe),
            Executor::Graph => true,
        }
    }

    /// Longest maximum length of its models.
    #[must_use]
    pub const fn max_tokens(self) -> u32 {
        match self {
            Executor::Static => STATIC_MAX_TOKENS,
            Executor::Graph => GRAPH_MAX_TOKENS,
        }
    }

    /// Checks a descriptor, its graph section and its tensors against this executor.
    pub(crate) fn check(
        self,
        d: &Descriptor<'_>,
        graph: &[u8],
        tensors: &[Entry<'_>],
    ) -> Result<(), ModelFileError> {
        if d.level != self.level() {
            return Err(ModelFileError::ExecutorLevelMismatch {
                executor: self.name(),
                level: d.level.code(),
            });
        }
        if !self.kinds().contains(&d.kind) {
            return Err(ModelFileError::KindNotRun { executor: self.name(), kind: d.kind.code() });
        }
        if !self.runs_tokenizer(d.tokenizer) {
            return Err(ModelFileError::TokenizerNotRun {
                executor: self.name(),
                tokenizer: d.tokenizer.code(),
            });
        }
        match (self, graph.is_empty()) {
            (Executor::Static, false) => return Err(ModelFileError::GraphSectionUnexpected),
            (Executor::Graph, true) => return Err(ModelFileError::GraphSectionMissing),
            _ => {}
        }
        if d.max_tokens > self.max_tokens() {
            return Err(ModelFileError::MaxTokensOutOfRange(d.max_tokens));
        }
        self.check_parameters(d, graph, tensors.len())?;
        self.check_tensor_set(d, tensors)?;
        match self {
            Executor::Static => check_static_shapes(d, tensors),
            Executor::Graph => check_query_weights(d, tensors),
        }
    }

    /// The parameters of `architecture`; `graph` and `tensor_count` name the operators a later operator set needs.
    fn check_parameters(
        self,
        d: &Descriptor<'_>,
        graph: &[u8],
        tensor_count: usize,
    ) -> Result<(), ModelFileError> {
        let cross_encoder = d.kind == Kind::CrossEncoder;
        let tokenizer = self.tokenizer_parameters(d.tokenizer);
        for p in &d.architecture {
            let read = (self.parameters().contains(&p.key) || tokenizer.contains(&p.key))
                && (p.key != PARAM_SCORE_ACTIVATION || cross_encoder)
                && (p.key != PARAM_SPARSE_ACTIVATION || d.kind == Kind::Sparse);
            if !read {
                return Err(ModelFileError::UnexpectedParameter(p.key.to_owned()));
            }
        }
        match self {
            Executor::Static => {
                let scale = required(d, PARAM_SCALE)?.as_f32();
                if !scale.is_some_and(|s| s.is_finite() && s > 0.0) {
                    return Err(ModelFileError::InvalidParameter(PARAM_SCALE));
                }
                check_static_tokenizer(d)?;
            }
            Executor::Graph => {
                for key in [PARAM_INPUT_IDS, PARAM_ATTENTION_MASK, PARAM_OUTPUT] {
                    required_text(d, key)?;
                }
                if d.parameter(PARAM_TOKEN_TYPE_IDS).is_some() {
                    required_text(d, PARAM_TOKEN_TYPE_IDS)?;
                }
                if cross_encoder {
                    let activation = required_text(d, PARAM_SCORE_ACTIVATION)?;
                    if ![ACTIVATION_IDENTITY, ACTIVATION_SIGMOID].contains(&activation) {
                        return Err(ModelFileError::InvalidParameter(PARAM_SCORE_ACTIVATION));
                    }
                }
                if d.kind == Kind::Sparse {
                    let activation = required_text(d, PARAM_SPARSE_ACTIVATION)?;
                    if ![SPARSE_RELU, SPARSE_LOG1P_RELU].contains(&activation) {
                        return Err(ModelFileError::InvalidParameter(PARAM_SPARSE_ACTIVATION));
                    }
                }
                required_uint(d, PARAM_PADDING_TOKEN)?;
                let operator_set = required_uint(d, PARAM_OPERATOR_SET)?;
                if operator_set == 0 {
                    return Err(ModelFileError::InvalidParameter(PARAM_OPERATOR_SET));
                }
                if operator_set > u64::from(GRAPH_OPERATOR_SET) {
                    return Err(ModelFileError::OperatorSetTooNew {
                        file: operator_set,
                        node: GRAPH_OPERATOR_SET,
                        missing: missing_operators(graph, tensor_count),
                    });
                }
                if required_uint(d, PARAM_MEMORY_BYTES)? == 0 {
                    return Err(ModelFileError::InvalidParameter(PARAM_MEMORY_BYTES));
                }
                check_graph_tokenizer(d)?;
            }
        }
        Ok(())
    }

    /// Every tensor is one the executor defines, with its type and rank, and none it needs is missing.
    fn check_tensor_set(
        self,
        d: &Descriptor<'_>,
        tensors: &[Entry<'_>],
    ) -> Result<(), ModelFileError> {
        let sparse: &[TensorSpec] =
            if self == Executor::Graph && d.kind == Kind::Sparse { SPARSE_TENSORS } else { &[] };
        let specs =
            || self.tensors().iter().chain(self.tokenizer_tensors(d.tokenizer)).chain(sparse);
        for t in tensors {
            match specs().find(|s| s.name == t.name) {
                Some(spec) => {
                    if t.dtype != spec.dtype {
                        return Err(ModelFileError::TensorTypeMismatch(spec.name));
                    }
                    if t.shape.rank() != spec.rank {
                        return Err(ModelFileError::TensorShapeMismatch(spec.name));
                    }
                }
                None if self == Executor::Graph && is_graph_weight(t.name) => {}
                None => return Err(ModelFileError::UnexpectedTensor(t.name.to_owned())),
            }
        }
        for spec in specs() {
            if !tensors.iter().any(|t| t.name == spec.name) {
                return Err(ModelFileError::MissingTensor(spec.name));
            }
        }
        // The vocabulary is a search structure of at least one byte.
        if find(tensors, TENSOR_VOCABULARY).is_some_and(|t| t.len == 0) {
            return Err(ModelFileError::TensorShapeMismatch(TENSOR_VOCABULARY));
        }
        Ok(())
    }
}

/// The operators of a graph section, its subgraphs included, that this binary does not run, each once in the order
/// they first appear, with their domain, name and opset: what a node needs to run a graph of a later operator set. Empty
/// when the section cannot be read or every operator is the binary's.
fn missing_operators(section: &[u8], tensor_count: usize) -> Vec<String> {
    fn walk(graph: &Graph, out: &mut Vec<String>) {
        for node in &graph.nodes {
            if let Err(e @ SchemaError::NotFound { .. }) = resolve(node) {
                let name = e.to_string();
                if !out.contains(&name) {
                    out.push(name);
                }
            }
            for sub in node.subgraphs() {
                walk(sub, out);
            }
        }
    }
    let mut out = Vec::new();
    if let Ok(model) = read_section(section, tensor_count) {
        walk(&model.graph, &mut out);
    }
    out
}

fn is_graph_weight(name: &str) -> bool {
    name.len() > GRAPH_WEIGHT_PREFIX.len() && name.starts_with(GRAPH_WEIGHT_PREFIX)
}

fn find<'t, 'a>(tensors: &'t [Entry<'a>], name: &str) -> Option<&'t Entry<'a>> {
    tensors.iter().find(|t| t.name == name)
}

/// The rows of the table are `[vocabulary, dimensions]` and there is one weight per row.
fn check_static_shapes(d: &Descriptor<'_>, tensors: &[Entry<'_>]) -> Result<(), ModelFileError> {
    let dims = |name: &'static str| {
        find(tensors, name).map(|t| t.shape.dims()).ok_or(ModelFileError::MissingTensor(name))
    };
    let rows_and_cols = dims(TENSOR_EMBEDDINGS)?;
    let (rows, cols) = (rows_and_cols[0], rows_and_cols[1]);
    if cols != u64::from(d.dimensions) || rows == 0 {
        return Err(ModelFileError::TensorShapeMismatch(TENSOR_EMBEDDINGS));
    }
    if rows > STATIC_MAX_VOCABULARY {
        return Err(ModelFileError::VocabularyTooLarge { rows, limit: STATIC_MAX_VOCABULARY });
    }
    if dims(TENSOR_TOKEN_WEIGHTS)? != [rows] {
        return Err(ModelFileError::TensorShapeMismatch(TENSOR_TOKEN_WEIGHTS));
    }
    if d.tokenizer == TokenizerKind::Unigram && dims(TENSOR_UNIGRAM_SCORES)? != [rows] {
        return Err(ModelFileError::TensorShapeMismatch(TENSOR_UNIGRAM_SCORES));
    }
    if required_uint(d, PARAM_TOKENIZER_UNKNOWN_ID)? >= rows {
        return Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_UNKNOWN_ID));
    }
    Ok(())
}

/// The query weight table of a sparse model has one weight per dimension of the descriptor, its vocabulary.
fn check_query_weights(d: &Descriptor<'_>, tensors: &[Entry<'_>]) -> Result<(), ModelFileError> {
    match find(tensors, TENSOR_QUERY_WEIGHTS) {
        Some(t) if t.shape.dims() != [u64::from(d.dimensions)] => {
            Err(ModelFileError::TensorShapeMismatch(TENSOR_QUERY_WEIGHTS))
        }
        _ => Ok(()),
    }
}

/// The scalar settings of a graph model's tokenizer: those of its kind, as a static model's for WordPiece and
/// Unigram, and its special tokens, truncation and padding.
fn check_graph_tokenizer(d: &Descriptor<'_>) -> Result<(), ModelFileError> {
    match d.tokenizer {
        TokenizerKind::WordPiece | TokenizerKind::Unigram => check_static_tokenizer(d)?,
        TokenizerKind::Bpe => {
            for key in [
                PARAM_TOKENIZER_BYTE_LEVEL,
                PARAM_TOKENIZER_ADD_PREFIX_SPACE,
                PARAM_TOKENIZER_IGNORE_MERGES,
            ] {
                required_flag(d, key)?;
            }
            required(d, PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX)?.as_text().ok_or(
                ModelFileError::InvalidParameter(PARAM_TOKENIZER_CONTINUING_SUBWORD_PREFIX),
            )?;
            split_pattern(d)?;
        }
    }
    for key in [PARAM_TOKENIZER_CLS_ID, PARAM_TOKENIZER_SEP_ID] {
        if required_uint(d, key)? > NO_TOKEN {
            return Err(ModelFileError::InvalidParameter(key));
        }
    }
    if required_uint(d, PARAM_TOKENIZER_PAD_ID)? >= NO_TOKEN {
        return Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_PAD_ID));
    }
    let template = required(d, PARAM_TOKENIZER_PAIR_TEMPLATE)?
        .as_text()
        .ok_or(ModelFileError::InvalidParameter(PARAM_TOKENIZER_PAIR_TEMPLATE))?;
    PairTemplate::parse(template)
        .ok_or(ModelFileError::InvalidParameter(PARAM_TOKENIZER_PAIR_TEMPLATE))?;
    if required_uint(d, PARAM_TOKENIZER_MAX_TOKENS)? > u64::from(u32::MAX) {
        return Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_MAX_TOKENS));
    }
    let side = required(d, PARAM_TOKENIZER_PADDING_SIDE)?.as_text();
    if !matches!(side, Some(PADDING_RIGHT | PADDING_LEFT)) {
        return Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_PADDING_SIDE));
    }
    Ok(())
}

/// The text of `tokenizer.splitPattern`, checked: one of [`SPLIT_PATTERNS`].
///
/// # Errors
///
/// [`ModelFileError::MissingParameter`] or [`ModelFileError::InvalidParameter`].
pub fn split_pattern<'a>(d: &Descriptor<'a>) -> Result<&'a str, ModelFileError> {
    let invalid = || ModelFileError::InvalidParameter(PARAM_TOKENIZER_SPLIT_PATTERN);
    let text = required(d, PARAM_TOKENIZER_SPLIT_PATTERN)?.as_text().ok_or_else(invalid)?;
    if !SPLIT_PATTERNS.contains(&text) {
        return Err(invalid());
    }
    Ok(text)
}

/// The scalar settings of a static model's tokenizer (`contracts/model-catalog.md`, «Tensores de cada ejecutor»):
/// each of its kind is there with a value of its type and range. The unknown token's id is checked against the rows
/// with the shapes.
fn check_static_tokenizer(d: &Descriptor<'_>) -> Result<(), ModelFileError> {
    required_uint(d, PARAM_TOKENIZER_UNKNOWN_ID)?;
    required_flag(d, PARAM_TOKENIZER_DROP_UNKNOWN)?;
    let chars_per_token = required_uint(d, PARAM_TOKENIZER_CHARS_PER_TOKEN)?;
    // A Unigram tokenizer needs the cut in characters, which bounds its words.
    let floor = u64::from(d.tokenizer == TokenizerKind::Unigram);
    if !(floor..=MAX_CHARS_PER_TOKEN).contains(&chars_per_token) {
        return Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_CHARS_PER_TOKEN));
    }
    match d.tokenizer {
        TokenizerKind::WordPiece => {
            for key in WORDPIECE_SWITCHES {
                required_flag(d, key)?;
            }
            required_text(d, PARAM_TOKENIZER_CONTINUATION_PREFIX)?;
            if required_uint(d, PARAM_TOKENIZER_MAX_WORD_CHARS)? == 0 {
                return Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_MAX_WORD_CHARS));
            }
        }
        TokenizerKind::Unigram => {
            spaced_ascii(d)?;
            required_flag(d, PARAM_TOKENIZER_COLLAPSE_WHITESPACE)?;
            if d.parameter(PARAM_TOKENIZER_WORDS_APART).is_some() {
                required_flag(d, PARAM_TOKENIZER_WORDS_APART)?;
            }
        }
        TokenizerKind::Bpe => {}
    }
    Ok(())
}

/// The text of `tokenizer.spacedAscii`, checked: ASCII characters, each at most once.
///
/// # Errors
///
/// [`ModelFileError::MissingParameter`] or [`ModelFileError::InvalidParameter`].
pub fn spaced_ascii<'a>(d: &Descriptor<'a>) -> Result<&'a str, ModelFileError> {
    let invalid = || ModelFileError::InvalidParameter(PARAM_TOKENIZER_SPACED_ASCII);
    let text = required(d, PARAM_TOKENIZER_SPACED_ASCII)?.as_text().ok_or_else(invalid)?;
    ascii_mask(text).ok_or_else(invalid)?;
    Ok(text)
}

fn required_flag(d: &Descriptor<'_>, key: &'static str) -> Result<bool, ModelFileError> {
    match required_uint(d, key)? {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(ModelFileError::InvalidParameter(key)),
    }
}

fn required<'a>(d: &Descriptor<'a>, key: &'static str) -> Result<ParamValue<'a>, ModelFileError> {
    d.parameter(key).ok_or(ModelFileError::MissingParameter(key))
}

fn required_text<'a>(d: &Descriptor<'a>, key: &'static str) -> Result<&'a str, ModelFileError> {
    match required(d, key)?.as_text() {
        Some(s) if !s.is_empty() => Ok(s),
        _ => Err(ModelFileError::InvalidParameter(key)),
    }
}

fn required_uint(d: &Descriptor<'_>, key: &'static str) -> Result<u64, ModelFileError> {
    required(d, key)?.as_uint().ok_or(ModelFileError::InvalidParameter(key))
}
