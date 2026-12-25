//! A small static model for the tests of running nodes, written by the model file's writer. A file declares it with
//! `#[path = "common/embed.rs"] mod embed;`.

// Each test binary that includes this module uses only part of it.
#![allow(dead_code)]

use teseladb_embed::executor as ex;

pub const MODEL: &str = "acme/static-small";
/// The memory of models of a node.
pub const MEMORY: u64 = 64 * 1024 * 1024;

/// The rows of the test model: `[UNK]` (zeros), `gato`, `negro`, `perro`, `blanco`.
pub const ROWS: [[i8; 4]; 5] =
    [[0, 0, 0, 0], [3, 4, 0, 0], [0, 0, 0, 5], [0, 0, 6, 0], [1, 0, 0, 0]];

/// The model file: WordPiece over the pieces of [`ROWS`], four dimensions and a Matryoshka dimension of two.
pub fn static_file() -> Vec<u8> {
    static_file_of(MODEL, &ROWS)
}

/// [`static_file`] of model `name` with the rows `rows` for `[UNK]`, `gato`, `negro`, `perro` and `blanco`.
pub fn static_file_of(name: &str, rows: &[[i8; 4]; 5]) -> Vec<u8> {
    use teseladb_embed::tokenizer::added::encode;
    use teseladb_embed::tokenizer::normalize::BertNormalizer;
    use teseladb_embed::tokenizer::settings::{Common, TokenizerSettings};
    use teseladb_embed::tokenizer::vocab::build;
    use teseladb_embed::weights::descriptor::{
        Descriptor, Kind, Level, ParamValue, Parameter, Pooling,
    };
    use teseladb_embed::weights::format::DType;
    use teseladb_embed::weights::model_writer::{TensorData, write_model};
    let settings = TokenizerSettings::WordPiece {
        common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
        normalizer: BertNormalizer::BERT,
        continuation_prefix: "##",
        max_word_chars: 100,
    };
    let d = Descriptor {
        name,
        version: 1,
        level: Level::Static,
        kind: Kind::Embedding,
        executor: ex::STATIC_NAME,
        architecture: [Parameter { key: ex::PARAM_SCALE, value: ParamValue::Float(1.0) }]
            .into_iter()
            .chain(settings.parameters())
            .collect(),
        dimensions: 4,
        matryoshka_dimensions: vec![2],
        tokenizer: settings.kind(),
        tokenizer_version: 1,
        max_tokens: 64,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license: "MIT",
        origin: "test origin at revision 0",
    };
    let keys: [(&[u8], u32); 5] =
        [(b"[UNK]", 0), (b"gato", 1), (b"negro", 2), (b"perro", 3), (b"blanco", 4)];
    let vocab = build(&keys).unwrap();
    let rows: Vec<u8> = rows.iter().flatten().map(|&v| v as u8).collect();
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
