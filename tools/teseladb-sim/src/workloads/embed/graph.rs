//! The graph models of level 2 of `embed` as a node runs them (026 T330, FR-080, FR-086): the
//! simulator writes their graphs in the format the importer reads, imports them with the code's
//! importer and the tokenizer of a `tokenizer.json`, prepares them for this CPU and runs them with
//! the code's encoder and the tokenizer each file carries, as the server's tests build theirs. Their
//! weights are the oracle's ([`crate::checkers::embed::graph`]).
//!
//! The models are built once per thread and live as long as it: a prepared model borrows its
//! file.

use teseladb_embed::convert::tokenizer::Cap;
use teseladb_embed::encoder::file_tokenizer::{FileTokenizer, merges_of};
use teseladb_embed::encoder::graph_model::{GraphModel, graph_weights};
use teseladb_embed::encoder::input::Role;
use teseladb_embed::encoder::job::{
    EmbedRequest, Embedding, Encoder, ScoreRequest, TextOutput, ThreadMemory,
};
use teseladb_embed::import::{ImportOptions, SparseActivation, TokenizerConfig, import_onnx};
use teseladb_embed::tokenizer::graph::GraphTokenizer;
use teseladb_embed::weights::descriptor::{Kind, Pooling};
use teseladb_embed::weights::model_file::ModelFile;
use teseladb_infer::exec::{Budget, NoDeadline, NotCancelled, Sequential};

use crate::checkers::embed::graph::{
    CLS, CROSS_BIAS, CROSS_HEAD, PAD, SEP, VOCABULARY, WIDTH, cross_table, embedding_table, pieces,
    square,
};
use crate::checkers::embed::sparse::{logits_table, query_table};

/// The name of the embedding model in the catalog.
pub(crate) const EMBEDDING_MODEL: &str = "sim/graph-encoder";
/// The name of the sparse model in the catalog (026 T351).
pub(crate) const SPARSE_MODEL: &str = "sim/sparse";
/// The most tokens of a query the coordinator weighs: the catalog's `maxTokens` of the model.
pub(crate) const MAX_QUERY_TOKENS: usize = 512;
/// The name of the cross encoder in the catalog, as `$rerank` names it.
pub(crate) const CROSS_MODEL: &str = "sim/graph-cross";
/// The standard opset of the graphs.
const OPSET: i64 = 17;
/// Memory of a simulated inference thread: enough for every batch of the workload.
const THREAD_BYTES: usize = 16 << 20;
/// Element types of the format.
const FLOAT: i64 = 1;
const INT64: i64 = 7;

/// A writer of the messages of the graph format, the field numbers of its pinned version.
mod proto {
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push((v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn key(out: &mut Vec<u8>, field: u32, wire: u8) {
        varint(out, (u64::from(field) << 3) | u64::from(wire));
    }

    /// An integer field.
    pub(super) fn int(out: &mut Vec<u8>, field: u32, v: i64) {
        key(out, field, 0);
        varint(out, v as u64);
    }

    /// A field of bytes or of a message.
    pub(super) fn bytes(out: &mut Vec<u8>, field: u32, b: &[u8]) {
        key(out, field, 2);
        varint(out, b.len() as u64);
        out.extend_from_slice(b);
    }
}

/// A dimension of a declared shape: fixed or named.
#[derive(Clone, Copy)]
enum Dim {
    Fixed(i64),
    Named(&'static str),
}

/// A value of the graph's interface: `name`, of element type `elem` and shape `dims`.
fn value(name: &str, elem: i64, dims: &[Dim]) -> Vec<u8> {
    let mut shape = Vec::new();
    for d in dims {
        let mut dim = Vec::new();
        match d {
            Dim::Fixed(v) => proto::int(&mut dim, 1, *v),
            Dim::Named(p) => proto::bytes(&mut dim, 2, p.as_bytes()),
        }
        proto::bytes(&mut shape, 1, &dim);
    }
    let mut tensor = Vec::new();
    proto::int(&mut tensor, 1, elem);
    proto::bytes(&mut tensor, 2, &shape);
    let mut ty = Vec::new();
    proto::bytes(&mut ty, 1, &tensor);
    let mut out = Vec::new();
    proto::bytes(&mut out, 1, name.as_bytes());
    proto::bytes(&mut out, 2, &ty);
    out
}

/// A constant of the graph with its elements little-endian.
fn tensor(name: &str, elem: i64, dims: &[i64], raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for d in dims {
        proto::int(&mut out, 1, *d);
    }
    proto::int(&mut out, 2, elem);
    proto::bytes(&mut out, 8, name.as_bytes());
    proto::bytes(&mut out, 9, raw);
    out
}

fn floats(name: &str, dims: &[i64], values: &[f32]) -> Vec<u8> {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    tensor(name, FLOAT, dims, &raw)
}

fn ints(name: &str, dims: &[i64], values: &[i64]) -> Vec<u8> {
    let raw: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    tensor(name, INT64, dims, &raw)
}

/// An attribute of one integer.
fn attr_int(name: &str, v: i64) -> Vec<u8> {
    let mut out = Vec::new();
    proto::bytes(&mut out, 1, name.as_bytes());
    proto::int(&mut out, 20, 2);
    proto::int(&mut out, 3, v);
    out
}

/// A node of operator `op` of the standard domain.
fn node(op: &str, inputs: &[&str], outputs: &[&str], attributes: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for i in inputs {
        proto::bytes(&mut out, 1, i.as_bytes());
    }
    for o in outputs {
        proto::bytes(&mut out, 2, o.as_bytes());
    }
    proto::bytes(&mut out, 3, outputs[0].as_bytes());
    proto::bytes(&mut out, 4, op.as_bytes());
    for a in attributes {
        proto::bytes(&mut out, 5, a);
    }
    out
}

/// A model of IR version 8 of the standard opset whose graph has `nodes`, `initializers`, the two
/// token inputs and `output`.
fn model(nodes: &[Vec<u8>], initializers: &[Vec<u8>], output: &[u8]) -> Vec<u8> {
    let tokens = [Dim::Named("batch"), Dim::Named("tokens")];
    let mut graph = Vec::new();
    for n in nodes {
        proto::bytes(&mut graph, 1, n);
    }
    proto::bytes(&mut graph, 2, b"sim_graph");
    for t in initializers {
        proto::bytes(&mut graph, 5, t);
    }
    for input in ["input_ids", "attention_mask"] {
        proto::bytes(&mut graph, 11, &value(input, INT64, &tokens));
    }
    proto::bytes(&mut graph, 12, output);
    let mut out = Vec::new();
    proto::int(&mut out, 1, 8);
    let mut opset = Vec::new();
    proto::bytes(&mut opset, 1, b"");
    proto::int(&mut opset, 2, OPSET);
    proto::bytes(&mut out, 8, &opset);
    proto::bytes(&mut out, 7, &graph);
    out
}

/// The `tokenizer.json` of both models: a WordPiece tokenizer over [`pieces`], lowercase,
/// `[CLS] A [SEP]` around a text and `[CLS] A [SEP] B [SEP]` around a pair.
fn tokenizer_json() -> String {
    let added: Vec<String> = ["[PAD]", "[UNK]", "[CLS]", "[SEP]"]
        .iter()
        .enumerate()
        .map(|(id, p)| {
            format!(
                r#"{{"id": {id}, "content": "{p}", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}}"#
            )
        })
        .collect();
    let vocab: Vec<String> =
        pieces().iter().enumerate().map(|(id, p)| format!(r#""{p}": {id}"#)).collect();
    let special = |name: &str, id: u32| {
        format!(r#""{name}": {{"id": "{name}", "ids": [{id}], "tokens": ["{name}"]}}"#)
    };
    format!(
        r###"{{"version": "1.0", "truncation": null,
    "padding": {{"strategy": "BatchLongest", "direction": "Right", "pad_to_multiple_of": null, "pad_id": {PAD},
        "pad_type_id": 0, "pad_token": "[PAD]"}},
    "added_tokens": [{added}],
    "normalizer": {{"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true, "strip_accents": null,
        "lowercase": true}},
    "pre_tokenizer": {{"type": "BertPreTokenizer"}},
    "post_processor": {{"type": "TemplateProcessing",
        "single": [{{"SpecialToken": {{"id": "[CLS]", "type_id": 0}}}}, {{"Sequence": {{"id": "A", "type_id": 0}}}},
            {{"SpecialToken": {{"id": "[SEP]", "type_id": 0}}}}],
        "pair": [{{"SpecialToken": {{"id": "[CLS]", "type_id": 0}}}}, {{"Sequence": {{"id": "A", "type_id": 0}}}},
            {{"SpecialToken": {{"id": "[SEP]", "type_id": 0}}}}, {{"Sequence": {{"id": "B", "type_id": 1}}}},
            {{"SpecialToken": {{"id": "[SEP]", "type_id": 1}}}}],
        "special_tokens": {{{cls}, {sep}}}}},
    "decoder": null,
    "model": {{"type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##",
        "max_input_chars_per_word": 100, "vocab": {{{vocab}}}}}}}"###,
        added = added.join(", "),
        cls = special("[CLS]", CLS),
        sep = special("[SEP]", SEP),
        vocab = vocab.join(", "),
    )
}

/// The file of the model `name` of `kind` whose graph is `graph`, as the importer writes it with
/// `options` changed by `set`.
fn import(name: &str, kind: Kind, graph: &[u8], set: impl FnOnce(&mut ImportOptions)) -> Vec<u8> {
    let tokenizer = TokenizerConfig::from_json(tokenizer_json().as_bytes(), Cap::None)
        .expect("the tokenizer of the simulator's models");
    let registry = teseladb_infer_ops::cpu_kernels().expect("the kernels of the binary");
    let mut options = ImportOptions::new(name, "Apache-2.0", kind);
    set(&mut options);
    import_onnx(graph, &teseladb_infer::onnx::NoExternalFiles, &tokenizer, &options, &registry)
        .expect("the simulator's model imports")
        .file
}

/// The embedding model's file: the rows of its table for the tokens, masked by the attention
/// mask, times its square weight; mean pooling and normalized vectors.
fn embedding_file() -> Vec<u8> {
    let graph = model(
        &[
            node("Gather", &["table", "input_ids"], &["rows"], &[]),
            node("Cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", &["rows", "mask3"], &["masked"], &[]),
            node("MatMul", &["masked", "square"], &["last_hidden_state"], &[]),
        ],
        &[
            floats("table", &[VOCABULARY as i64, WIDTH as i64], &embedding_table()),
            ints("axes", &[1], &[-1]),
            floats("square", &[WIDTH as i64, WIDTH as i64], &square()),
        ],
        &value(
            "last_hidden_state",
            FLOAT,
            &[Dim::Named("batch"), Dim::Named("tokens"), Dim::Fixed(WIDTH as i64)],
        ),
    );
    import(EMBEDDING_MODEL, Kind::Embedding, &graph, |o| o.normalize = true)
}

/// The cross encoder's file: the masked sum of the rows of its table over the tokens of the pair,
/// times its head, plus its bias; the logit is the score.
fn cross_file() -> Vec<u8> {
    let graph = model(
        &[
            node("Gather", &["table", "input_ids"], &["rows"], &[]),
            node("Cast", &["attention_mask"], &["maskf"], &[attr_int("to", FLOAT)]),
            node("Unsqueeze", &["maskf", "axes"], &["mask3"], &[]),
            node("Mul", &["rows", "mask3"], &["masked"], &[]),
            node("ReduceSum", &["masked", "sum_axes"], &["pooled"], &[attr_int("keepdims", 0)]),
            node("MatMul", &["pooled", "head"], &["raw"], &[]),
            node("Add", &["raw", "bias"], &["logits"], &[]),
        ],
        &[
            floats("table", &[VOCABULARY as i64, WIDTH as i64], &cross_table()),
            ints("axes", &[1], &[-1]),
            ints("sum_axes", &[1], &[1]),
            floats("head", &[WIDTH as i64, 1], &CROSS_HEAD),
            floats("bias", &[1], &[CROSS_BIAS]),
        ],
        &value("logits", FLOAT, &[Dim::Named("batch"), Dim::Fixed(1)]),
    );
    import(CROSS_MODEL, Kind::CrossEncoder, &graph, |_| {})
}

/// The sparse model's file (026 T351): the logits of each token's row of its table, `relu` as
/// activation and its table of query weights.
fn sparse_file() -> Vec<u8> {
    let n = VOCABULARY as i64;
    let graph = model(
        &[node("Gather", &["table", "input_ids"], &["logits"], &[])],
        &[floats("table", &[n, n], &logits_table())],
        &value("logits", FLOAT, &[Dim::Named("batch"), Dim::Named("tokens"), Dim::Fixed(n)]),
    );
    import(SPARSE_MODEL, Kind::Sparse, &graph, |o| {
        o.pooling = Pooling::None;
        o.query_weights = Some(query_table().iter().flat_map(|w| w.to_le_bytes()).collect());
        o.sparse_activation = Some(SparseActivation::Relu);
    })
}

/// A model prepared for this CPU with the tokenizer its file carries.
struct Loaded {
    file: &'static ModelFile<'static>,
    model: GraphModel<'static>,
    tokenizer: GraphTokenizer<'static>,
}

/// The file `bytes` checked and prepared, for as long as the thread lives.
fn load(bytes: Vec<u8>) -> &'static Loaded {
    let bytes: &'static [u8] = Box::leak(bytes.into_boxed_slice());
    let file: &'static ModelFile<'static> =
        Box::leak(Box::new(ModelFile::parse(bytes).expect("the file the importer wrote")));
    let weights = Box::leak(graph_weights(file).expect("the weights").into_boxed_slice());
    let registry = Box::leak(Box::new(teseladb_infer_ops::cpu_kernels().expect("the kernels")));
    let cpu = teseladb_infer_ops::cpu::detected_cpu();
    let model = GraphModel::load(file, weights, registry, cpu).expect("the model prepares");
    let tokenizer = GraphTokenizer::of_file(file, None).expect("the tokenizer of the file");
    Box::leak(Box::new(Loaded { file, model, tokenizer }))
}

/// The three models, prepared.
pub(crate) struct Models {
    embedding: &'static Loaded,
    cross: &'static Loaded,
    sparse: &'static Loaded,
}

thread_local! {
    static MODELS: [&'static Loaded; 3] =
        [load(embedding_file()), load(cross_file()), load(sparse_file())];
}

/// The result of one text: its vector or score, or why it has none.
pub(crate) type TextResult = Result<Embedding, String>;

impl Models {
    /// The models of this thread.
    pub(crate) fn get() -> Models {
        let [embedding, cross, sparse] = MODELS.with(|m| *m);
        Models { embedding, cross, sparse }
    }

    /// The vectors of `texts` with the role `role`, as one job of an inference thread with no
    /// deadline runs them.
    pub(crate) fn embed(&self, texts: &[&str], role: Role) -> Vec<TextResult> {
        Self::run(self.embedding, texts, role)
    }

    /// The terms of each of `texts` with the sparse model, as one job of an inference thread with
    /// no deadline runs them (026 T351).
    pub(crate) fn expand(&self, texts: &[&str]) -> Vec<TextResult> {
        Self::run(self.sparse, texts, Role::Document)
    }

    /// The weights of `query`'s tokens with the sparse model's tokenizer and table, as the
    /// coordinator resolves a `sparse` operator: no model runs (026 FR-095).
    pub(crate) fn query_weights(&self, query: &str) -> Vec<(String, f32)> {
        let file = self.sparse.file;
        let table = teseladb_embed::sparse::query_weights(file).expect("the table of the file");
        let merges = merges_of(file).expect("the merges of the file");
        let tokenizer = FileTokenizer::new(file, merges.as_ref()).expect("the file's tokenizer");
        teseladb_embed::sparse::query_terms(&tokenizer, MAX_QUERY_TOKENS, &table, query)
    }

    fn run(loaded: &Loaded, texts: &[&str], role: Role) -> Vec<TextResult> {
        let Loaded { model, tokenizer, .. } = loaded;
        let encoder = Encoder::new(model, tokenizer, &Sequential, 0);
        let request = EmbedRequest { texts, role, dimensions: None };
        let mut thread = ThreadMemory::new(THREAD_BYTES);
        let mut budget = Budget::new(&NoDeadline, &NotCancelled);
        let out = encoder.run(&mut thread, &request, &mut budget).expect("a job without deadline");
        out.into_iter().map(|o: TextOutput| o.result).collect()
    }

    /// The scores of the pairs `query` with each of `texts` with the cross encoder.
    pub(crate) fn score(&self, query: &str, texts: &[&str]) -> Vec<TextResult> {
        let Loaded { model, tokenizer, .. } = self.cross;
        let encoder = Encoder::new(model, tokenizer, &Sequential, 0);
        let mut thread = ThreadMemory::new(THREAD_BYTES);
        let mut budget = Budget::new(&NoDeadline, &NotCancelled);
        let request = ScoreRequest { query, texts };
        let out =
            encoder.score(&mut thread, &request, &mut budget).expect("a job without deadline");
        out.into_iter().map(|o| o.result).collect()
    }
}

/// The dense vector of a result, if it has one.
pub(crate) fn dense(r: &TextResult) -> Option<&Vec<f32>> {
    match r {
        Ok(Embedding::Dense(v)) => Some(v),
        _ => None,
    }
}

/// The terms of a result of the sparse model, named as the leader replicates them
/// (`teseladb_embed::sparse::expanded`), if it has them.
pub(crate) fn terms(r: &TextResult) -> Option<Vec<(String, f32)>> {
    match r {
        Ok(Embedding::Sparse(ids)) => Some(teseladb_embed::sparse::expanded(ids)),
        _ => None,
    }
}

#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests {
    use super::*;
    use crate::checkers::embed::sparse::{oracle_query, oracle_terms};

    #[test]
    fn the_sparse_model_gives_the_oracles_terms_and_the_query_its_weights() {
        let m = Models::get();
        let texts = ["w1 rio lago", "w2 monte valle costa isla lago selva", "w3", "w4 rio roto"];
        for (t, r) in texts.iter().zip(m.expand(&texts)) {
            let got = terms(&r).unwrap_or_else(|| panic!("{t}: {r:?}"));
            let bits = |v: &[(String, f32)]| {
                v.iter().map(|(t, w)| (t.clone(), w.to_bits())).collect::<Vec<_>>()
            };
            assert_eq!(bits(&got), bits(&oracle_terms(t)), "{t}");
        }
        for q in ["rio", "lago rio lago", "monte desierto"] {
            assert_eq!(m.query_weights(q), oracle_query(q), "{q}");
        }
    }
    use crate::checkers::embed::graph::{BROKEN_WORD, oracle_score, oracle_vector};

    /// Equal values, a zero of either sign the same: the sign of a zero is the order of the adds.
    fn same(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x == y)
    }

    #[test]
    fn the_encoder_gives_the_oracles_vectors_bit_for_bit_and_fails_the_broken_word() {
        let m = Models::get();
        let texts =
            ["w1 rio lago", "w2 monte valle costa isla lago selva", "w3", "w4 rio roto lago"];
        let out = m.embed(&texts, Role::Document);
        for (t, r) in texts.iter().zip(&out) {
            match oracle_vector(t) {
                Some(want) => {
                    let got = dense(r).unwrap_or_else(|| panic!("{t}: {r:?}"));
                    assert!(same(got, &want), "{t}: {got:?} against {want:?}");
                }
                None => assert!(r.is_err(), "{t} has {BROKEN_WORD}: {r:?}"),
            }
        }
    }

    #[test]
    fn the_cross_encoder_gives_the_oracles_scores_bit_for_bit() {
        let m = Models::get();
        let texts = ["w1 rio lago", "w2 monte", "w3 desierto cueva playa rio"];
        for (t, r) in texts.iter().zip(m.score("rio lago", &texts)) {
            let Ok(Embedding::Score(s)) = r else { panic!("{t}: {r:?}") };
            assert_eq!(s, oracle_score("rio lago", t), "{t}");
        }
    }
}
