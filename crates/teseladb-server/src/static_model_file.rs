//! A static model file for the tests, written by the writer of model files.

use teseladb_embed::executor as ex;
use teseladb_embed::tokenizer::added::encode;
use teseladb_embed::tokenizer::normalize::BertNormalizer;
use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
use teseladb_embed::tokenizer::vocab::build;
use teseladb_embed::weights::descriptor::{
    Descriptor, Kind, Level, ParamValue, Parameter, Pooling,
};
use teseladb_embed::weights::format::DType;
use teseladb_embed::weights::model_writer::{TensorData, write_model};

/// The model's name.
pub(crate) const NAME: &str = "acme/static";
const DIMS: u32 = 4;
/// The rows of the test model: `[UNK]` (zeros), `gato`, `negro`, `perro`, `blanco`.
const ROWS: [[i8; 4]; 5] = [[0, 0, 0, 0], [3, 4, 0, 0], [0, 0, 0, 5], [0, 0, 6, 0], [1, 0, 0, 0]];
/// The longest input of the test model, in tokens.
pub(crate) const MAX_TOKENS: u32 = 8;

/// A static model file of the WordPiece pieces of [`ROWS`], four dimensions and a Matryoshka dimension of two, with
/// `prefix` before each document. `origin` makes its SHA-256 its own: the process holds each model once by it.
pub(crate) fn static_file(origin: &str, prefix: &str) -> Vec<u8> {
    let settings = TokenizerSettings::WordPiece {
        common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
        normalizer: BertNormalizer::BERT,
        continuation_prefix: "##",
        max_word_chars: 100,
    };
    let d = Descriptor {
        name: NAME,
        version: 1,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: ex::STATIC_NAME,
        architecture: [Parameter { key: ex::PARAM_SCALE, value: ParamValue::Float(1.0) }]
            .into_iter()
            .chain(settings.parameters())
            .collect(),
        dimensions: DIMS,
        matryoshka_dimensions: vec![2],
        tokenizer: settings.kind(),
        tokenizer_version: 1,
        max_tokens: MAX_TOKENS,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: prefix,
        license: "MIT",
        origin,
    };
    let keys: [(&[u8], u32); 5] =
        [(b"[UNK]", 0), (b"gato", 1), (b"negro", 2), (b"perro", 3), (b"blanco", 4)];
    let vocab = build(&keys).unwrap();
    let rows: Vec<u8> = ROWS.iter().flatten().map(|&v| v as u8).collect();
    let added = encode(&[]);
    let tensors = [
        TensorData { name: ex::TENSOR_EMBEDDINGS, dtype: DType::I8, shape: &[5, 4], bytes: &rows },
        TensorData {
            name: ex::TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &[5],
            bytes: &[1; 5],
        },
        TensorData {
            name: ex::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[vocab.len() as u64],
            bytes: &vocab,
        },
        TensorData {
            name: ex::TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &[added.len() as u64],
            bytes: &added,
        },
    ];
    write_model(&d, &[], &tensors).unwrap()
}
