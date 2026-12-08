//! The conversion of a row of the closed list ([`crate::listed::convert`] and [`crate::listed::convert_checked`]) over
//! small originals built here, a static table and a graph, as the pinned originals of `tests/pinned_originals.rs` go
//! through it: the digest of the original, the import (with the graph's run on the kernels of the binary) and the
//! digest of the model file. These run under Miri, where the pinned originals of hundreds of megabytes do not.

use std::collections::BTreeMap;

use super::sparse_tables::query_table;
use super::tokenizer_config::Parts;
use super::{embedding_graph, model_of, sparse_graph};
use crate::import::{Quantize, ScoreActivation, SparseActivation};
use crate::listed::{ListedModel, ListedSource, ReadFile, convert, convert_checked};
use crate::weights::descriptor::{Kind, Pooling};
use crate::weights::model_file::ModelFile;

const TABLE: &str = "model.safetensors";
const GRAPH: &str = "onnx/model.onnx";
const TOKENIZER: &str = "tokenizer.json";

/// A safetensors file with the float32 table `embeddings` of `rows` × `columns`.
fn table_file(rows: usize, columns: usize) -> Vec<u8> {
    let data: Vec<u8> =
        (0..rows * columns).flat_map(|i| ((i % 5) as f32 / 4.0 - 0.5).to_le_bytes()).collect();
    let header = format!(
        r#"{{"embeddings":{{"dtype":"F32","shape":[{rows},{columns}],"data_offsets":[0,{}]}}}}"#,
        data.len()
    );
    let mut out = (header.len() as u64).to_le_bytes().to_vec();
    out.extend_from_slice(header.as_bytes());
    out.extend_from_slice(&data);
    out
}

/// A row of the list over `source` whose digests are not yet known.
fn row(source: ListedSource) -> ListedModel {
    ListedModel {
        name: "teseladb/test-row",
        version: 1,
        license: "MIT",
        source,
        kind: Kind::Embedding,
        pooling: Pooling::Mean,
        normalize: false,
        max_tokens: 512,
        query_prefix: "",
        document_prefix: "",
        matryoshka_dimensions: &[],
        dimensions: None,
        output: None,
        score_activation: ScoreActivation::Identity,
        quantize: Quantize::None,
        original_sha256: [0; 32],
        sha256: [0; 32],
    }
}

/// Converts `row` over the files of `folder`, as the pinned tests read the model's folder.
fn converted(
    row: &ListedModel,
    folder: &BTreeMap<&str, Vec<u8>>,
    checked: bool,
) -> Result<(Vec<u8>, [u8; 32]), String> {
    let mut read = |path: &str| folder.get(path).cloned().ok_or_else(|| format!("no {path}"));
    let read: &mut ReadFile<'_> = &mut read;
    let imported = if checked { convert_checked(row, read) } else { convert(row, read) }?;
    Ok((imported.file, imported.sha256))
}

/// The rules of the pinned tests on one row: the conversion of its original gives the model file of its digest, the
/// same twice, and another original or another digest of the result is refused with both digests.
fn check_row(base: ListedModel, main: &str, folder: &BTreeMap<&str, Vec<u8>>) {
    let mut listed = ListedModel { original_sha256: teseladb_hash::sha256(&folder[main]), ..base };
    let (file, sha256) = converted(&listed, folder, false).expect("the row converts");
    ModelFile::parse(&file).expect("the model file reads");
    listed.sha256 = sha256;
    assert_eq!(converted(&listed, folder, true).expect("the checked conversion").0, file);

    let mut other = folder.clone();
    other.get_mut(main).expect("the original").push(0);
    let error = converted(&listed, &other, false).unwrap_err();
    assert!(error.contains("not the pinned original"), "{error}");

    let wrong = ListedModel { sha256: [7; 32], ..listed };
    let error = converted(&wrong, folder, true).unwrap_err();
    assert!(error.contains("not the pinned originals"), "{error}");
}

#[test]
fn a_static_row_converts_from_its_originals_to_its_digest() {
    let folder = BTreeMap::from([
        // One row per token of the tokenizer's vocabulary.
        (TABLE, table_file(7, 4)),
        (TOKENIZER, Parts { post_processor: "null", ..Parts::bert() }.json().into_bytes()),
    ]);
    let source = ListedSource::Static { table: TABLE, tokenizer: TOKENIZER, config: None };
    check_row(row(source), TABLE, &folder);
}

#[test]
fn a_sparse_row_converts_from_its_originals_to_its_digest() {
    const QUERY_WEIGHTS: &str = "query/model.safetensors";
    let table = query_table(8);
    let folder = BTreeMap::from([
        (GRAPH, model_of(&sparse_graph(8))),
        (TOKENIZER, Parts::bert().json().into_bytes()),
        (QUERY_WEIGHTS, table.clone()),
    ]);
    let source = ListedSource::Sparse {
        graph: GRAPH,
        tokenizer: TOKENIZER,
        query_weights: QUERY_WEIGHTS,
        query_weights_sha256: teseladb_hash::sha256(&table),
        activation: SparseActivation::Relu,
    };
    let sparse = ListedModel { kind: Kind::Sparse, pooling: Pooling::None, ..row(source) };
    check_row(sparse, GRAPH, &folder);
}

#[test]
fn a_graph_row_converts_from_its_originals_to_its_digest() {
    let folder = BTreeMap::from([
        (GRAPH, model_of(&embedding_graph())),
        (TOKENIZER, Parts::bert().json().into_bytes()),
    ]);
    let source = ListedSource::Onnx { graph: GRAPH, tokenizer: TOKENIZER };
    check_row(row(source), GRAPH, &folder);
}
