//! What a sparse model carries beside its graph (026 T304, T305; `contracts/onnx-import.md`, `--query-weights` and
//! `--sparse-activation`): the query weight table read from the original's query module and written as
//! `query_weights`, the activation written as `sparseActivation`, each refused with what fails, and the reader of the
//! model file refusing a sparse model without them or another model with them.

use super::{
    TestTokenizer, cross_encoder_graph, model_of, options, options_with_pooling, registry,
    sparse_graph,
};
use crate::executor::{PARAM_SPARSE_ACTIVATION, TENSOR_QUERY_WEIGHTS};
use crate::import::sparse::{
    QUERY_WEIGHTS_OPTION, SPARSE_ACTIVATION_OPTION, SparseActivation, read_query_weights,
};
use crate::import::{ImportError, ImportOptions, Imported, import_onnx};
use crate::weights::descriptor::{Kind, ParamValue, Parameter, Pooling};
use crate::weights::format::DType;
use crate::weights::model_file::{ModelFile, ModelFileError};
use crate::weights::model_writer::{TensorData, WriteError, write_model};
use teseladb_infer::onnx::NoExternalFiles;

/// Terms of the sparse test model.
pub(crate) const TERMS: usize = 20;

/// The weight of token `id` in the test table.
pub(crate) fn query_weight(id: usize) -> f32 {
    (id % 9) as f32 / 4.0 + 0.5
}

/// A safetensors file with the one tensor `name` of `dtype` and `shape`.
fn safetensors(name: &str, dtype: &str, shape: &[usize], data: &[u8]) -> Vec<u8> {
    let dims: Vec<String> = shape.iter().map(usize::to_string).collect();
    let mut header = format!(
        "{{\"{name}\":{{\"dtype\":\"{dtype}\",\"shape\":[{}],\"data_offsets\":[0,{}]}}}}",
        dims.join(","),
        data.len()
    )
    .into_bytes();
    while header.len() % 8 != 0 {
        header.push(b' ');
    }
    let mut file = (header.len() as u64).to_le_bytes().to_vec();
    file.extend_from_slice(&header);
    file.extend_from_slice(data);
    file
}

/// The query module's `model.safetensors` of the test table of `terms` tokens, in float32.
pub(crate) fn query_table(terms: usize) -> Vec<u8> {
    let data: Vec<u8> = (0..terms).flat_map(|i| query_weight(i).to_le_bytes()).collect();
    safetensors("weight", "F32", &[terms], &data)
}

/// The options of the sparse test model with its table and `activation`.
pub(crate) fn sparse_options(activation: Option<SparseActivation>) -> ImportOptions {
    ImportOptions {
        query_weights: Some(read_query_weights(&query_table(TERMS)).unwrap()),
        sparse_activation: activation,
        ..options_with_pooling(Kind::Sparse, Pooling::None)
    }
}

fn import(graph_terms: usize, options: &ImportOptions) -> Result<Imported, ImportError> {
    import_onnx(
        &model_of(&sparse_graph(graph_terms as i64)),
        &NoExternalFiles,
        &TestTokenizer { size: graph_terms },
        options,
        &registry(),
    )
}

fn floats(bytes: &[u8]) -> Vec<f32> {
    bytes.as_chunks::<4>().0.iter().map(|b| f32::from_le_bytes(*b)).collect()
}

#[test]
fn reads_the_query_weight_table_of_the_original() {
    let table = read_query_weights(&query_table(TERMS)).unwrap();
    assert_eq!(floats(&table), (0..TERMS).map(query_weight).collect::<Vec<f32>>());
    // A table in float16 widens exactly: 1.5 is 0x3E00.
    let half = safetensors("weight", "F16", &[2], &[0x00, 0x3E, 0x00, 0x3E]);
    assert_eq!(floats(&read_query_weights(&half).unwrap()), [1.5, 1.5]);
}

#[test]
fn refuses_a_query_weight_table_that_is_not_one_finite_weight_per_token() {
    let refused = |bytes: &[u8]| match read_query_weights(bytes) {
        Err(ImportError::QueryWeights { reason }) => reason,
        other => panic!("{other:?}"),
    };
    let matrix = safetensors("weight", "F32", &[1, 1], &1f32.to_le_bytes());
    assert!(refused(&matrix).contains("[1, 1]"));
    let other_name = safetensors("idf", "F32", &[1], &1f32.to_le_bytes());
    assert!(refused(&other_name).contains("weight"));
    let integers = safetensors("weight", "I32", &[1], &1i32.to_le_bytes());
    assert!(refused(&integers).contains("I32"));
    let infinite = safetensors("weight", "F32", &[1], &f32::INFINITY.to_le_bytes());
    assert!(refused(&infinite).contains("finite"));
}

#[test]
fn the_model_file_of_a_sparse_model_carries_its_table_and_its_activation() {
    for (asked, written) in [
        (None, SparseActivation::Relu),
        (Some(SparseActivation::Log1pRelu), SparseActivation::Log1pRelu),
    ] {
        let imported = import(TERMS, &sparse_options(asked)).expect("the sparse import");
        let file = ModelFile::parse(&imported.file).unwrap();
        let d = file.descriptor();
        assert_eq!(
            d.parameter(PARAM_SPARSE_ACTIVATION).and_then(|v| v.as_text()),
            Some(written.name())
        );
        let table = file.tensor(TENSOR_QUERY_WEIGHTS).expect("query_weights");
        assert_eq!((table.dtype(), table.shape().dims()), (DType::F32, &[TERMS as u64][..]));
        assert_eq!(floats(table.bytes()), (0..TERMS).map(query_weight).collect::<Vec<f32>>());
    }
}

#[test]
fn refuses_a_sparse_model_without_its_table_and_the_sparse_options_elsewhere() {
    let option_of = |r: Result<Imported, ImportError>| match r {
        Err(ImportError::SparseOption { option, .. }) => option,
        other => panic!("{other:?}"),
    };
    let without = ImportOptions { query_weights: None, ..sparse_options(None) };
    assert_eq!(option_of(import(TERMS, &without)), QUERY_WEIGHTS_OPTION);
    // A table of another length than the graph's vocabulary.
    let err = import(TERMS + 1, &sparse_options(None)).unwrap_err();
    assert!(matches!(&err, ImportError::QueryWeights { .. }), "{err}");
    // The options of a sparse model on an embedding model and on a cross encoder.
    let table =
        ImportOptions { kind: Kind::Embedding, pooling: Pooling::Mean, ..sparse_options(None) };
    let embedding = import_onnx(
        &model_of(&super::embedding_graph()),
        &NoExternalFiles,
        &TestTokenizer { size: 100 },
        &table,
        &registry(),
    );
    assert_eq!(option_of(embedding), QUERY_WEIGHTS_OPTION);
    let activation = ImportOptions {
        sparse_activation: Some(SparseActivation::Relu),
        ..options(Kind::CrossEncoder)
    };
    let cross = import_onnx(
        &model_of(&cross_encoder_graph(1)),
        &NoExternalFiles,
        &TestTokenizer { size: 100 },
        &activation,
        &registry(),
    );
    assert_eq!(option_of(cross), SPARSE_ACTIVATION_OPTION);
}

/// The file `bytes` written again without the tensor `drop` and with `edit` applied to its parameters.
fn rewritten(
    bytes: &[u8],
    drop: &str,
    edit: impl Fn(&mut Vec<Parameter<'_>>),
) -> Result<Vec<u8>, WriteError> {
    let file = ModelFile::parse(bytes).unwrap();
    let mut d = file.descriptor().clone();
    edit(&mut d.architecture);
    let shapes: Vec<Vec<u64>> = file.tensors().iter().map(|t| t.shape().dims().to_vec()).collect();
    let tensors: Vec<TensorData<'_>> = file
        .tensors()
        .iter()
        .zip(&shapes)
        .filter(|(t, _)| t.name() != drop)
        .map(|(t, shape)| TensorData { name: t.name(), dtype: t.dtype(), shape, bytes: t.bytes() })
        .collect();
    write_model(&d, file.graph(), &tensors)
}

#[test]
fn the_reader_refuses_a_sparse_model_without_its_table_or_its_activation() {
    let bytes = import(TERMS, &sparse_options(None)).unwrap().file;
    let invalid = |r: Result<Vec<u8>, WriteError>| match r {
        Err(WriteError::Invalid(e)) => e,
        other => panic!("{other:?}"),
    };
    assert!(rewritten(&bytes, "", |_| {}).is_ok(), "the file as written is valid");
    assert_eq!(
        invalid(rewritten(&bytes, TENSOR_QUERY_WEIGHTS, |_| {})),
        ModelFileError::MissingTensor(TENSOR_QUERY_WEIGHTS)
    );
    assert_eq!(
        invalid(rewritten(&bytes, "", |a| a.retain(|p| p.key != PARAM_SPARSE_ACTIVATION))),
        ModelFileError::MissingParameter(PARAM_SPARSE_ACTIVATION)
    );
    let other = |a: &mut Vec<Parameter<'_>>| {
        for p in a.iter_mut().filter(|p| p.key == PARAM_SPARSE_ACTIVATION) {
            p.value = ParamValue::Text("gelu");
        }
    };
    assert_eq!(
        invalid(rewritten(&bytes, "", other)),
        ModelFileError::InvalidParameter(PARAM_SPARSE_ACTIVATION)
    );
}
