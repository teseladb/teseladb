//! What the tests of 026's `graph` models on running nodes share: a small model the importer writes from a graph of
//! the format, a token embedding masked by the attention mask. A file declares it with
//! `#[path = "common/graph_model.rs"] mod graph_model;` beside the writer of the format,
//! `#[path = "../../teseladb-embed/src/import/tests/onnx.rs"] mod onnx;`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use std::sync::OnceLock;

use teseladb_embed::convert::tokenizer::Cap;
use teseladb_embed::executor::{PADDING_RIGHT, TENSOR_ADDED_TOKENS};
use teseladb_embed::import::{ImportOptions, ImportTokenizer, TokenizerConfig, import_onnx};
use teseladb_embed::tokenizer::graph_settings::{
    GraphTokenizerSettings, ModelSettings, PostSettings,
};
use teseladb_embed::tokenizer::normalize::BertNormalizer;
use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
use teseladb_embed::weights::descriptor::{Kind, TokenizerKind};
use teseladb_embed::weights::format::DType;
use teseladb_embed::weights::model_writer::TensorData;

use crate::onnx::{self, D, FLOAT, INT64, attr_int, floats, ints, node, value};

/// Tokens of the table of the test model, more than its tokenizer has.
pub const VOCABULARY: i64 = 100;
/// Width of its table, the dimensions of its vectors.
pub const WIDTH: i64 = 4;
/// The standard opset of the graph.
const OPSET: i64 = 17;
/// The word of the node's tokenizer whose row of [`graph_file`]'s table is not a number: the encoder fails with any
/// text that has it.
pub const BROKEN_WORD: &str = "broken";
/// Its token.
const BROKEN_TOKEN: i64 = VOCABULARY - 1;
/// The unknown token of the node's tokenizer.
const UNKNOWN: u32 = 3;
/// An empty list of added tokens: its count, 0.
const NO_ADDED: [u8; 4] = [0; 4];
const NO_ADDED_SHAPE: [u64; 1] = [NO_ADDED.len() as u64];

/// The vocabulary the node's tokenizer reads: the padding, start, end and unknown tokens, each letter and digit alone
/// and as a continuation, [`BROKEN_WORD`] as the last token, and unused tokens between.
fn vocabulary() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let mut pieces: Vec<String> =
            ["[PAD]", "[CLS]", "[SEP]", "[UNK]"].iter().map(|s| (*s).to_owned()).collect();
        let chars: Vec<char> = ('a'..='z').chain('0'..='9').collect();
        pieces.extend(chars.iter().map(char::to_string));
        pieces.extend(chars.iter().map(|c| format!("##{c}")));
        while pieces.len() < BROKEN_TOKEN as usize {
            pieces.push(format!("[unused{}]", pieces.len()));
        }
        pieces.push(BROKEN_WORD.to_owned());
        let entries: Vec<(&[u8], u32)> =
            pieces.iter().zip(0u32..).map(|(p, id)| (p.as_bytes(), id)).collect();
        teseladb_embed::tokenizer::vocab::build(&entries).expect("the vocabulary")
    })
}

/// The importer's tokenizer for the tests: a start token, one token per byte of the text and an end token. The file
/// carries a WordPiece tokenizer for the node over [`vocabulary`], which the importer does not run.
pub struct ImportBytes;

impl ImportTokenizer for ImportBytes {
    fn kind(&self) -> TokenizerKind {
        TokenizerKind::WordPiece
    }

    fn version(&self) -> u32 {
        1
    }

    fn vocabulary(&self) -> &[u8] {
        vocabulary()
    }

    fn vocabulary_size(&self) -> usize {
        VOCABULARY as usize
    }

    fn padding_token(&self) -> u32 {
        0
    }

    fn encode(&self, text: &str, max_tokens: usize) -> Vec<u32> {
        let mut ids = vec![1];
        ids.extend(text.bytes().map(|b| 4 + u32::from(b) % 90));
        ids.push(2);
        ids.truncate(max_tokens);
        ids
    }

    fn settings(&self) -> GraphTokenizerSettings<'_> {
        GraphTokenizerSettings {
            model: ModelSettings::Static(TokenizerSettings::WordPiece {
                common: Common { unknown_id: UNKNOWN, chars_per_token: 0, drop_unknown: false },
                normalizer: BertNormalizer::BERT,
                continuation_prefix: "##",
                max_word_chars: 100,
            }),
            post: PostSettings {
                cls_id: Some(1),
                sep_id: Some(2),
                pad_id: 0,
                pair_template: "CLS A SEP B:1 SEP:1",
                max_tokens: 0,
                padding_side: PADDING_RIGHT,
            },
        }
    }

    fn tensors(&self) -> Vec<TensorData<'_>> {
        vec![TensorData {
            name: TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &NO_ADDED_SHAPE,
            bytes: &NO_ADDED,
        }]
    }
}

/// The start token of the tokenizer of the test models (`[CLS]`).
pub const CLS: u32 = 2;
/// Its end token, also between the two texts of a pair (`[SEP]`).
pub const SEP: u32 = 3;

/// The `tokenizer.json` of the test models: a lowercase WordPiece tokenizer of thirteen pieces, `[CLS] A [SEP]` around
/// a text and `[CLS] A [SEP] B [SEP]` around a pair, the second text of token type 1. The model file carries it whole.
pub const TOKENIZER_JSON: &str = r###"{"version": "1.0",
    "truncation": {"direction": "Right", "max_length": 128, "strategy": "LongestFirst", "stride": 0},
    "padding": {"strategy": "BatchLongest", "direction": "Right", "pad_to_multiple_of": null, "pad_id": 0,
        "pad_type_id": 0, "pad_token": "[PAD]"},
    "added_tokens": [
        {"id": 0, "content": "[PAD]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
        {"id": 1, "content": "[UNK]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
        {"id": 2, "content": "[CLS]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
        {"id": 3, "content": "[SEP]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}],
    "normalizer": {"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true, "strip_accents": null,
        "lowercase": true},
    "pre_tokenizer": {"type": "BertPreTokenizer"},
    "post_processor": {"type": "TemplateProcessing",
        "single": [{"SpecialToken": {"id": "[CLS]", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}},
            {"SpecialToken": {"id": "[SEP]", "type_id": 0}}],
        "pair": [{"SpecialToken": {"id": "[CLS]", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}},
            {"SpecialToken": {"id": "[SEP]", "type_id": 0}}, {"Sequence": {"id": "B", "type_id": 1}},
            {"SpecialToken": {"id": "[SEP]", "type_id": 1}}],
        "special_tokens": {"[CLS]": {"id": "[CLS]", "ids": [2], "tokens": ["[CLS]"]},
            "[SEP]": {"id": "[SEP]", "ids": [3], "tokens": ["[SEP]"]}}},
    "decoder": null,
    "model": {"type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##",
        "max_input_chars_per_word": 100,
        "vocab": {"[PAD]": 0, "[UNK]": 1, "[CLS]": 2, "[SEP]": 3, "hola": 4, "mundo": 5, "##s": 6, "gato": 7,
            "negro": 8, "perro": 9, "come": 10, "raton": 11, "##es": 12}}}"###;

/// The tokenizer of the test models, read from [`TOKENIZER_JSON`].
pub fn tokenizer() -> TokenizerConfig {
    TokenizerConfig::from_json(TOKENIZER_JSON.as_bytes(), Cap::None).expect("the tokenizer")
}

/// The model file of `name` whose graph is one node: the rows of a table for the tokens (`Gather`). The attention mask
/// is an input the graph does not read.
pub fn gather_file(name: &str) -> Vec<u8> {
    let table: Vec<f32> = (0..VOCABULARY * WIDTH).map(|i| i as f32).collect();
    let token_input = |name: &str| value(name, INT64, &[D::P("batch"), D::P("tokens")]);
    let graph = onnx::Graph {
        nodes: vec![node(
            "Gather",
            "",
            "gather",
            &["table", "input_ids"],
            &["last_hidden_state"],
            &[],
        )],
        initializers: vec![floats("table", &[VOCABULARY, WIDTH], &table)],
        inputs: vec![token_input("input_ids"), token_input("attention_mask")],
        outputs: vec![value(
            "last_hidden_state",
            FLOAT,
            &[D::P("batch"), D::P("tokens"), D::V(WIDTH)],
        )],
    };
    import(name, &graph)
}

/// The model file of the cross encoder `name`: the masked sum over the tokens of the row of each token, times a head
/// of one column ([`CROSS_HEAD`]), plus [`CROSS_BIAS`]; its logit is its score.
pub fn cross_file(name: &str) -> Vec<u8> {
    let token_input = |name: &str| value(name, INT64, &[D::P("batch"), D::P("tokens")]);
    let graph = onnx::Graph {
        nodes: vec![
            node("Gather", "", "gather", &["table", "input_ids"], &["rows"], &[]),
            node("Cast", "", "cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", "", "unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", "", "mul", &["rows", "mask3"], &["masked"], &[]),
            node(
                "ReduceSum",
                "",
                "sum",
                &["masked", "sum_axes"],
                &["pooled"],
                &[attr_int("keepdims", 0)],
            ),
            node("MatMul", "", "head", &["pooled", "head"], &["raw"], &[]),
            node("Add", "", "bias", &["raw", "bias"], &["logits"], &[]),
        ],
        initializers: vec![
            floats("table", &[VOCABULARY, WIDTH], &cross_table()),
            ints("axes", &[1], &[-1]),
            ints("sum_axes", &[1], &[1]),
            floats("head", &[WIDTH, 1], &CROSS_HEAD),
            floats("bias", &[1], &[CROSS_BIAS]),
        ],
        inputs: vec![token_input("input_ids"), token_input("attention_mask")],
        outputs: vec![value("logits", FLOAT, &[D::P("batch"), D::V(1)])],
    };
    import_kind(name, &graph, Kind::CrossEncoder)
}

/// The head of the cross encoder of [`cross_file`].
pub const CROSS_HEAD: [f32; WIDTH as usize] = [0.5, -0.25, 0.125, 1.0];
/// Its bias.
pub const CROSS_BIAS: f32 = 0.75;

/// The table of the cross encoder of [`cross_file`].
pub fn cross_table() -> Vec<f32> {
    (0..VOCABULARY * WIDTH).map(|i| ((i % 13) as f32 - 6.0) / 32.0).collect()
}

/// The score [`cross_file`] gives the token ids `ids` of one pair, in `f64`.
pub fn cross_score(ids: &[u32]) -> f64 {
    let table = cross_table();
    let w = WIDTH as usize;
    let mut logit = f64::from(CROSS_BIAS);
    for &id in ids {
        for (k, &h) in CROSS_HEAD.iter().enumerate() {
            logit += f64::from(table[id as usize * w + k]) * f64::from(h);
        }
    }
    logit
}

fn import(name: &str, graph: &onnx::Graph) -> Vec<u8> {
    import_kind(name, graph, Kind::Embedding)
}

fn import_kind(name: &str, graph: &onnx::Graph, kind: Kind) -> Vec<u8> {
    import_with(name, graph, kind, &tokenizer())
}

fn import_with(
    name: &str,
    graph: &onnx::Graph,
    kind: Kind,
    tokenizer: &dyn ImportTokenizer,
) -> Vec<u8> {
    let registry = teseladb_infer_ops::cpu_kernels().expect("the kernels of the binary");
    let options = ImportOptions::new(name, "Apache-2.0", kind);
    let model = onnx::model(&[("", OPSET)], graph, &[]);
    import_onnx(&model, &teseladb_infer::onnx::NoExternalFiles, tokenizer, &options, &registry)
        .expect("the import")
        .file
}

/// Terms of the sparse test model: one per token of [`TOKENIZER_JSON`].
pub const SPARSE_TERMS: u32 = 13;
/// The first token of [`TOKENIZER_JSON`] that is a word: the ones before are special.
const FIRST_WORD: u32 = 4;

/// The logit the sparse test model gives term `term` for token `token`: a word weighs its own term and, less, the
/// next one; every other pair, and every special token, is below 0.
pub fn sparse_logit(token: u32, term: u32) -> f32 {
    match () {
        () if token < FIRST_WORD => -1.0,
        () if term == token => 1.0 + token as f32 / 4.0,
        () if term == token + 1 => 0.5,
        () => -1.0,
    }
}

/// The weight of token `token` in the query weight table of the sparse test model.
pub fn sparse_query_weight(token: u32) -> f32 {
    (token % 5) as f32 / 2.0 + 0.25
}

/// The model file of the sparse model `name`: the logits of each token's row of a table ([`sparse_logit`]), with
/// the activation `relu` and the query weight table of [`sparse_query_weight`].
pub fn sparse_file(name: &str) -> Vec<u8> {
    let n = SPARSE_TERMS;
    let table: Vec<f32> = (0..n * n).map(|i| sparse_logit(i / n, i % n)).collect();
    let width = i64::from(n);
    let token_input = |name: &str| value(name, INT64, &[D::P("batch"), D::P("tokens")]);
    let graph = onnx::Graph {
        nodes: vec![node("Gather", "", "gather", &["table", "input_ids"], &["logits"], &[])],
        initializers: vec![floats("table", &[width, width], &table)],
        inputs: vec![token_input("input_ids"), token_input("attention_mask")],
        outputs: vec![value("logits", FLOAT, &[D::P("batch"), D::P("tokens"), D::V(width)])],
    };
    let weights: Vec<u8> = (0..n).flat_map(|t| sparse_query_weight(t).to_le_bytes()).collect();
    let mut options = ImportOptions::new(name, "Apache-2.0", Kind::Sparse);
    options.pooling = teseladb_embed::weights::descriptor::Pooling::None;
    options.query_weights = Some(weights);
    let registry = teseladb_infer_ops::cpu_kernels().expect("the kernels of the binary");
    let model = onnx::model(&[("", OPSET)], &graph, &[]);
    import_onnx(&model, &teseladb_infer::onnx::NoExternalFiles, &tokenizer(), &options, &registry)
        .expect("the import")
        .file
}

/// The model file of `name`: the rows of a table masked by the attention mask, then a product by a square weight. The
/// row of [`BROKEN_WORD`] is not a number, and no text of the importer's own run reaches it.
pub fn graph_file(name: &str) -> Vec<u8> {
    let table: Vec<f32> = (0..VOCABULARY * WIDTH)
        .map(|i| match i / WIDTH {
            BROKEN_TOKEN => f32::NAN,
            _ => ((i % 17) as f32 - 8.0) / 16.0,
        })
        .collect();
    let square: Vec<f32> = (0..WIDTH * WIDTH).map(|i| (i % 5) as f32 / 4.0 - 0.5).collect();
    let token_input = |name: &str| value(name, INT64, &[D::P("batch"), D::P("tokens")]);
    let graph = onnx::Graph {
        nodes: vec![
            node("Gather", "", "gather", &["table", "input_ids"], &["rows"], &[]),
            node("Cast", "", "cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", "", "unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", "", "mul", &["rows", "mask3"], &["masked"], &[]),
            node("MatMul", "", "mm", &["masked", "square"], &["last_hidden_state"], &[]),
        ],
        initializers: vec![
            floats("table", &[VOCABULARY, WIDTH], &table),
            ints("axes", &[1], &[-1]),
            floats("square", &[WIDTH, WIDTH], &square),
        ],
        inputs: vec![token_input("input_ids"), token_input("attention_mask")],
        outputs: vec![value(
            "last_hidden_state",
            FLOAT,
            &[D::P("batch"), D::P("tokens"), D::V(WIDTH)],
        )],
    };
    import_with(name, &graph, Kind::Embedding, &ImportBytes)
}
