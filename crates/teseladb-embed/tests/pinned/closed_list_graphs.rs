//! The import of each level-2 model of the closed list from its pinned graph in the ONNX format (026 T304, FR-080,
//! FR-127): two runs give the same bytes, the SHA-256 is the one of the list the binary carries, the dynamic
//! quantization ran (the graph's weights are 8-bit), and an original with another digest is refused.
//!
//! The list's level-2 rows with a graph published by their author: the two English encoders, whose graph ends in the
//! text's vector (mean pooling, dense layer and, in the first, normalization), the multilingual encoder and the two
//! cross encoders; and the two sparse models, from the graph of their document side exported by the pinned exporter
//! (D-234) with their query weight table.

use teseladb_embed::builtin_list::CLOSED_LIST;
use teseladb_embed::executor::{
    GRAPH_NAME, PARAM_OUTPUT, PARAM_SPARSE_ACTIVATION, TENSOR_QUERY_WEIGHTS,
};
use teseladb_embed::import::{Quantize, SparseActivation, Step, read_query_weights};
use teseladb_embed::listed::{ListedModel, ListedSource, convert, convert_checked, hex};
use teseladb_embed::weights::descriptor::{Kind, Level, Pooling};
use teseladb_embed::weights::format::DType;
use teseladb_embed::weights::model_file::ModelFile;

use super::{reader, with_flipped_byte};

/// The prefix of the graph's weights in a model file.
const GRAPH_TENSORS: &str = "graph/";
/// The query prompt of the English encoders, as their configuration gives it.
const ENGLISH_QUERY_PREFIX: &str = "Represent this sentence for searching relevant passages: ";
/// The output of the English encoders' graph with the text's vector, as their exporter names it.
const SENTENCE_EMBEDDING: &str = "sentence_embedding";

fn level_two() -> Vec<&'static ListedModel> {
    CLOSED_LIST
        .iter()
        .filter(|r| matches!(r.source, ListedSource::Onnx { .. } | ListedSource::Sparse { .. }))
        .collect()
}

#[test]
fn the_list_has_the_level_two_models_with_their_graph() {
    let names: Vec<&str> = level_two().iter().map(|r| r.name).collect();
    assert_eq!(
        names,
        [
            teseladb_names::MODEL_ENCODER_EN_1,
            teseladb_names::MODEL_ENCODER_EN_2,
            teseladb_names::MODEL_ENCODER_MULTILINGUAL_1,
            teseladb_names::MODEL_CROSS_ENCODER_EN_1,
            teseladb_names::MODEL_CROSS_ENCODER_MULTILINGUAL_1,
            teseladb_names::MODEL_SPARSE_EN_1,
            teseladb_names::MODEL_SPARSE_MULTILINGUAL_1,
        ]
    );
    for row in level_two() {
        assert_eq!(row.quantize, Quantize::Dynamic, "{}: FR-127", row.name);
    }
}

#[test]
fn each_level_two_model_imports_to_the_same_bytes_and_the_sha256_of_the_list() {
    assert!(!level_two().is_empty(), "the list has no level-2 model");
    // Every row whose import gives another SHA-256 than the list's, with the one it gives, before any other check.
    let other: Vec<String> = level_two()
        .iter()
        .filter_map(|row| {
            let got = convert(row, &mut reader(row)).expect(row.name).sha256;
            (got != row.sha256).then(|| format!("{} gives {}", row.name, hex(&got)))
        })
        .collect();
    assert_eq!(other, Vec::<String>::new(), "rows whose import is not the list's");
    for row in level_two() {
        let first = convert_checked(row, &mut reader(row)).unwrap_or_else(|e| panic!("{e}"));
        let second = convert(row, &mut reader(row)).expect(row.name);
        assert!(first.file == second.file, "{}: two runs differ", row.name);
        assert_eq!(first.sha256, row.sha256, "{}", row.name);
        assert!(first.steps.contains(&Step::Quantize), "{}", row.name);
        let file = ModelFile::parse(&first.file).expect(row.name);
        let d = file.descriptor();
        assert_eq!((d.level, d.executor, d.kind), (Level::Encoder, GRAPH_NAME, row.kind));
        assert_eq!((d.name, d.version, d.license), (row.name, row.version, row.license));
        assert_eq!(
            (d.pooling, d.normalize, d.max_tokens),
            (row.pooling, row.normalize, row.max_tokens)
        );
        assert_eq!(d.origin, format!("sha256:{}", hex(&row.original_sha256)));
        assert_eq!((d.query_prefix, d.document_prefix), (row.query_prefix, row.document_prefix));
        if let Some(output) = row.output {
            assert_eq!(d.parameter(PARAM_OUTPUT).and_then(|v| v.as_text()), Some(output));
        }
        let eight_bits = file.tensors().iter().any(|t| {
            t.name().starts_with(GRAPH_TENSORS) && matches!(t.dtype(), DType::I8 | DType::U8)
        });
        assert!(eight_bits, "{}: the dynamic quantization left no 8-bit weight", row.name);
    }
}

/// The English encoders: their author's graph pools by the mean, applies the dense layer of `2_Dense` and, in the
/// first, normalizes, so the list reads its output `sentence_embedding` with no pooling of its own; the first is
/// normalized again by the native output, which leaves a unit vector as it is within the tolerance, and the second is
/// not normalized, as its modules have no normalization.
#[test]
fn the_english_encoders_read_the_vector_their_graph_gives() {
    // (name, normalized) as research.md R2 and the modules of each model give them.
    let expected =
        [(teseladb_names::MODEL_ENCODER_EN_1, true), (teseladb_names::MODEL_ENCODER_EN_2, false)];
    for (name, normalize) in expected {
        let row = CLOSED_LIST.iter().find(|r| r.name == name).expect(name);
        assert_eq!(
            (row.pooling, row.normalize, row.max_tokens, row.output),
            (Pooling::None, normalize, 512, Some(SENTENCE_EMBEDDING)),
            "{name}"
        );
        assert_eq!((row.query_prefix, row.document_prefix), (ENGLISH_QUERY_PREFIX, ""), "{name}");
    }
}

/// The sparse models: the graph of the document side exported by the pinned exporter, the query weight table of
/// their module `query_0_SparseStaticEmbedding` in the model file as `query_weights`, and the activation of their
/// module `document_1_SpladePooling` (`contracts/onnx-import.md`, `--query-weights` and `--sparse-activation`).
#[test]
fn the_sparse_models_carry_their_query_weight_table_and_their_activation() {
    // (name, vocabulary, activation) as research.md R2 and the pooling module of each model give them.
    let expected = [
        (teseladb_names::MODEL_SPARSE_EN_1, 30_522u64, SparseActivation::Log1pRelu),
        (teseladb_names::MODEL_SPARSE_MULTILINGUAL_1, 105_879, SparseActivation::Relu),
    ];
    for (name, vocabulary, activation) in expected {
        let row = CLOSED_LIST.iter().find(|r| r.name == name).expect(name);
        let ListedSource::Sparse { query_weights, activation: listed, .. } = row.source else {
            panic!("{name}: not a sparse source");
        };
        assert_eq!((row.kind, listed, row.quantize), (Kind::Sparse, activation, Quantize::Dynamic));
        let imported = convert_checked(row, &mut reader(row)).unwrap_or_else(|e| panic!("{e}"));
        let file = ModelFile::parse(&imported.file).expect(name);
        let d = file.descriptor();
        assert_eq!(u64::from(d.dimensions), vocabulary, "{name}");
        assert_eq!(
            d.parameter(PARAM_SPARSE_ACTIVATION).and_then(|v| v.as_text()),
            Some(activation.name())
        );
        let table = file.tensor(TENSOR_QUERY_WEIGHTS).expect("query_weights");
        assert_eq!((table.dtype(), table.shape().dims()), (DType::F32, &[vocabulary][..]));
        let original = reader(row)(query_weights).unwrap();
        let want = read_query_weights(&original).unwrap();
        assert!(table.bytes() == want.as_slice(), "{name}: the table is the original's");
    }
}

#[test]
fn a_graph_with_another_digest_is_refused() {
    let row = level_two()[1];
    let graph = row.source.main();
    let err = convert(row, &mut with_flipped_byte(reader(row), graph)).expect_err("another graph");
    assert!(err.contains(graph) && err.contains(&hex(&row.original_sha256)), "{err}");
}
