//! The import of each level-2 model of the closed list from its pinned graph in the ONNX format (026 T304, FR-080,
//! FR-127): two runs give the same bytes, the SHA-256 is the one of the list the binary carries, the dynamic
//! quantization ran (the graph's weights are 8-bit), and an original with another digest is refused.
//!
//! The list's level-2 rows are the models whose author publishes the whole graph of what they compute: the
//! multilingual encoder and the two cross encoders.

use teseladb_embed::builtin_list::CLOSED_LIST;
use teseladb_embed::executor::GRAPH_NAME;
use teseladb_embed::import::{Quantize, Step};
use teseladb_embed::listed::{ListedModel, ListedSource, convert, convert_checked, hex};
use teseladb_embed::weights::descriptor::Level;
use teseladb_embed::weights::format::DType;
use teseladb_embed::weights::model_file::ModelFile;

use super::{reader, with_flipped_byte};

/// The prefix of the graph's weights in a model file.
const GRAPH_TENSORS: &str = "graph/";

fn level_two() -> Vec<&'static ListedModel> {
    CLOSED_LIST.iter().filter(|r| matches!(r.source, ListedSource::Onnx { .. })).collect()
}

#[test]
fn the_list_has_the_level_two_models_with_their_graph() {
    let names: Vec<&str> = level_two().iter().map(|r| r.name).collect();
    assert_eq!(
        names,
        [
            teseladb_names::MODEL_ENCODER_MULTILINGUAL_1,
            teseladb_names::MODEL_CROSS_ENCODER_EN_1,
            teseladb_names::MODEL_CROSS_ENCODER_MULTILINGUAL_1,
        ]
    );
    for row in level_two() {
        assert_eq!(row.quantize, Quantize::Dynamic, "{}: FR-127", row.name);
    }
}

#[test]
fn each_level_two_model_imports_to_the_same_bytes_and_the_sha256_of_the_list() {
    assert!(!level_two().is_empty(), "the list has no level-2 model");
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
        let eight_bits = file.tensors().iter().any(|t| {
            t.name().starts_with(GRAPH_TENSORS) && matches!(t.dtype(), DType::I8 | DType::U8)
        });
        assert!(eight_bits, "{}: the dynamic quantization left no 8-bit weight", row.name);
    }
}

#[test]
fn a_graph_with_another_digest_is_refused() {
    let row = level_two()[1];
    let graph = row.source.main();
    let err = convert(row, &mut with_flipped_byte(reader(row), graph)).expect_err("another graph");
    assert!(err.contains(graph) && err.contains(&hex(&row.original_sha256)), "{err}");
}
