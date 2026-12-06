//! What the tests of 026's `graph` models on running nodes share: a small model the importer writes from a graph of
//! the format, a token embedding masked by the attention mask. A file declares it with
//! `#[path = "common/graph_model.rs"] mod graph_model;` beside the writer of the format,
//! `#[path = "../../teseladb-embed/src/import/tests/onnx.rs"] mod onnx;`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use teseladb_embed::import::{ImportOptions, ImportTokenizer, import_onnx};
use teseladb_embed::weights::descriptor::{Kind, TokenizerKind};

use crate::onnx::{self, D, FLOAT, INT64, attr_int, floats, ints, node, value};

/// Tokens of the vocabulary of the test model.
pub const VOCABULARY: i64 = 100;
/// Width of its table, the dimensions of its vectors.
pub const WIDTH: i64 = 4;
/// The standard opset of the graph.
const OPSET: i64 = 17;

/// The importer's tokenizer for the tests: a start token, one token per byte of the text and an end token.
pub struct ImportBytes;

impl ImportTokenizer for ImportBytes {
    fn kind(&self) -> TokenizerKind {
        TokenizerKind::WordPiece
    }

    fn version(&self) -> u32 {
        1
    }

    fn vocabulary(&self) -> &[u8] {
        b"test vocabulary"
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
    let registry = teseladb_infer_ops::cpu_kernels().expect("the kernels of the binary");
    let options = ImportOptions::new(name, "Apache-2.0", kind);
    let model = onnx::model(&[("", OPSET)], graph, &[]);
    import_onnx(&model, &teseladb_infer::onnx::NoExternalFiles, &ImportBytes, &options, &registry)
        .expect("the import")
        .file
}

/// The model file of `name`: the rows of a table masked by the attention mask, then a product by a square weight.
pub fn graph_file(name: &str) -> Vec<u8> {
    let table: Vec<f32> = (0..VOCABULARY * WIDTH).map(|i| ((i % 17) as f32 - 8.0) / 16.0).collect();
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
    import(name, &graph)
}
