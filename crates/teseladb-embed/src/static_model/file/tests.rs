//! Tests of the static model built from its model file (026 FR-013, FR-019): the tokenizer of a file the writer
//! wrote gives the reference ids of `tokenizer/testdata` for a WordPiece and a Unigram model, the views are the
//! file's bytes, and a file whose tokenizer the node cannot build is refused.

use super::*;
use crate::executor::{
    self, PARAM_ATTENTION_MASK, PARAM_INPUT_IDS, PARAM_MEMORY_BYTES, PARAM_OPERATOR_SET,
    PARAM_OUTPUT, PARAM_PADDING_TOKEN,
};
use crate::static_model;
use crate::tokenizer::added::{AddedTokenEntry, FLAG_NORMALIZED, FLAG_SPECIAL, encode};
use crate::tokenizer::graph_settings::{GraphTokenizerSettings, ModelSettings, PostSettings};
use crate::tokenizer::settings::Common;
use crate::tokenizer::stream::Scratch;
use crate::tokenizer::tests::{Data, charsmap_blob, load};
use crate::tokenizer::vocab::build;
use crate::weights::descriptor::{
    Descriptor, Kind as ModelKind, Level, ParamValue, Parameter, Pooling, TokenizerKind,
};
use crate::weights::format::DType;
use crate::weights::model_writer::{TensorData, write_model};

/// The reference files: one Unigram and one WordPiece model under Miri, which interprets every byte of the SHA-256.
const FILES: &[&str] = if cfg!(miri) {
    &["unigram-capped", "wordpiece-capped"]
} else {
    &["unigram-capped", "wordpiece-capped", "wordpiece-multilingual", "wordpiece-english"]
};
/// Dimensions of the tables of the tests.
const DIMENSIONS: usize = 2;
/// The longest input of a model without a cap: the static executor's.
const UNCAPPED_MAX_TOKENS: u32 = executor::STATIC_MAX_TOKENS;

/// The tensors and settings of a static model file, which the tests change one at a time.
struct Parts {
    settings: TokenizerSettings<'static>,
    max_tokens: u32,
    rows: usize,
    vocab: Vec<u8>,
    scores: Vec<u8>,
    charsmap: Vec<u8>,
    added: Vec<u8>,
}

fn descriptor(parts: &Parts) -> Descriptor<'_> {
    let mut architecture = vec![Parameter { key: PARAM_SCALE, value: ParamValue::Float(0.5) }];
    architecture.extend(parts.settings.parameters());
    Descriptor {
        name: "teseladb/static-file-test",
        version: 1,
        level: Level::Static,
        kind: ModelKind::Embedding,
        executor: executor::STATIC_NAME,
        architecture,
        dimensions: DIMENSIONS as u32,
        matryoshka_dimensions: vec![1],
        tokenizer: parts.settings.kind(),
        tokenizer_version: 1,
        max_tokens: parts.max_tokens,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "q: ",
        document_prefix: "d: ",
        license: "MIT",
        origin: "test",
    }
}

/// The table of the tests: row `i` is `[i mod 100 + 1, -1]`, every weight 1.
fn rows(n: usize) -> Vec<u8> {
    (0..n).flat_map(|i| [(i % 100 + 1) as u8, 0xFF]).collect()
}

fn write(parts: &Parts) -> Vec<u8> {
    let embeddings = rows(parts.rows);
    let weights = vec![1u8; parts.rows];
    let shape_rows = [parts.rows as u64, DIMENSIONS as u64];
    let shape_one = [parts.rows as u64];
    let vocab_len = [parts.vocab.len() as u64];
    let added_len = [parts.added.len() as u64];
    let charsmap_len = [parts.charsmap.len() as u64];
    let mut tensors = vec![
        TensorData {
            name: executor::TENSOR_EMBEDDINGS,
            dtype: DType::I8,
            shape: &shape_rows,
            bytes: &embeddings,
        },
        TensorData {
            name: executor::TENSOR_TOKEN_WEIGHTS,
            dtype: DType::U8,
            shape: &shape_one,
            bytes: &weights,
        },
        TensorData {
            name: executor::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &vocab_len,
            bytes: &parts.vocab,
        },
        TensorData {
            name: executor::TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &added_len,
            bytes: &parts.added,
        },
    ];
    if parts.settings.kind() == TokenizerKind::Unigram {
        tensors.push(TensorData {
            name: executor::TENSOR_UNIGRAM_SCORES,
            dtype: DType::F64,
            shape: &shape_one,
            bytes: &parts.scores,
        });
        tensors.push(TensorData {
            name: executor::TENSOR_CHARSMAP,
            dtype: DType::U8,
            shape: &charsmap_len,
            bytes: &parts.charsmap,
        });
    }
    write_model(&descriptor(parts), &[], &tensors).unwrap()
}

/// The ASCII punctuation, which the Unigram model of the list spaces apart.
fn ascii_punctuation() -> &'static str {
    "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~"
}

/// The parts of a reference file's tokenizer with its ids renumbered densely in their order, so that the table has
/// one row per id the file reaches, and the reference id of each new one.
fn reference_parts(data: &Data) -> (Parts, Vec<u32>) {
    let mut ids: Vec<u32> = data.pieces.iter().map(|p| p.1).collect();
    ids.extend(data.added.iter().map(|a| a.1));
    ids.push(data.unk_id);
    ids.sort_unstable();
    ids.dedup();
    let dense = |id: u32| ids.binary_search(&id).unwrap() as u32;
    let keys: Vec<(&[u8], u32)> =
        data.pieces.iter().map(|p| (p.0.as_slice(), dense(p.1))).collect();
    let mut scores = vec![0u8; ids.len() * 8];
    for (_, id, score) in &data.pieces {
        let at = dense(*id) as usize * 8;
        scores[at..at + 8].copy_from_slice(&score.to_le_bytes());
    }
    let added: Vec<AddedTokenEntry<'_>> = data
        .added
        .iter()
        .map(|(content, id)| AddedTokenEntry { content, id: dense(*id), flags: FLAG_SPECIAL })
        .collect();
    let capped = data.limits.max_tokens.is_some();
    let common = Common {
        unknown_id: dense(data.unk_id),
        chars_per_token: if capped { data.limits.chars_per_token as u32 } else { 0 },
        drop_unknown: data.limits.drop_unk,
    };
    let settings = if data.unigram {
        TokenizerSettings::Unigram {
            common,
            spaced_ascii: ascii_punctuation(),
            collapse_whitespace: true,
            words_apart: false,
        }
    } else {
        TokenizerSettings::WordPiece {
            common,
            normalizer: BertNormalizer::BERT,
            continuation_prefix: "##",
            max_word_chars: 100,
        }
    };
    let max_tokens = data.limits.max_tokens.map_or(UNCAPPED_MAX_TOKENS, |m| m as u32);
    let parts = Parts {
        settings,
        max_tokens,
        rows: ids.len(),
        vocab: build(&keys).unwrap(),
        scores,
        charsmap: data.charsmap.clone(),
        added: encode(&added),
    };
    (parts, ids)
}

#[test]
fn the_tokenizer_of_the_file_gives_the_reference_ids() {
    let mut scratch = Scratch::new();
    for name in FILES {
        let data = load(name);
        let (parts, original) = reference_parts(data);
        let file = write(&parts);
        let model = StaticModelFile::read(&file).unwrap();
        let tokenizer = model.tokenizer(&file).unwrap();
        let mut ids = Vec::new();
        for case in data.run_cases() {
            ids.clear();
            let summary = tokenizer.encode(&case.text, &mut scratch, &mut ids);
            let back: Vec<u32> = ids.iter().map(|&id| original[id as usize]).collect();
            assert_eq!(back, case.ids, "{name}: {:?}", case.text);
            assert_eq!(summary.truncated, case.truncated, "{name}: {:?}", case.text);
        }
    }
}

/// A WordPiece model of a few pieces: `[UNK]` 0, `hola` 1, `mundo` 2, `##s` 3, `[CLS]` 4.
fn small_parts() -> Parts {
    let keys: [(&[u8], u32); 5] =
        [(b"[UNK]", 0), (b"hola", 1), (b"mundo", 2), (b"##s", 3), (b"[CLS]", 4)];
    Parts {
        settings: TokenizerSettings::WordPiece {
            common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
            normalizer: BertNormalizer::BERT,
            continuation_prefix: "##",
            max_word_chars: 100,
        },
        max_tokens: 512,
        rows: 5,
        vocab: build(&keys).unwrap(),
        scores: vec![],
        charsmap: vec![],
        added: encode(&[AddedTokenEntry { content: "[CLS]", id: 4, flags: FLAG_SPECIAL }]),
    }
}

#[test]
fn the_views_are_the_file_s_bytes() {
    let file = write(&small_parts());
    let model = StaticModelFile::read(&file).unwrap();
    let range = file.as_ptr_range();
    let table = model.table(&file).unwrap();
    let (row, weight) = table.row(2).unwrap();
    assert!(range.contains(&row.as_ptr().cast::<u8>()));
    assert_eq!((row, weight), (&[3i8, -1][..], 1));
    assert_eq!(model.dimensions(), DIMENSIONS);
    assert_eq!(model.matryoshka_dimensions(), [1]);
    assert_eq!(model.document_prefix(), "d: ");
    assert_eq!(model.digest(), &file[file.len() - 32..]);
    let mut ids = Vec::new();
    model.tokenizer(&file).unwrap().encode("[CLS]Hola mundos", &mut Scratch::new(), &mut ids);
    assert_eq!(ids, [4, 1, 2, 3]);
}

#[test]
fn a_query_embeds_with_the_file_alone() {
    let file = write(&small_parts());
    let model = StaticModelFile::read(&file).unwrap();
    let kernel = RowSums::scalar();
    let query = model.query_model(&file, kernel).unwrap();
    assert_eq!(query.query_prefix, "q: ");
    let mut scratch = crate::query::QueryScratch::default();
    let vector = query.embed("hola mundos", DIMENSIONS, &mut scratch).unwrap();
    // "q: hola mundos": `q`, `:` are unknown (row 0), then hola, mundo, ##s.
    let by_hand = static_model::embed(&model.table(&file).unwrap(), &[0, 0, 1, 2, 3], kernel)
        .unwrap()
        .unwrap();
    assert_eq!(vector, by_hand);
}

/// A model without a cut in characters still refuses a query of more tokens than its longest input.
#[test]
fn a_query_longer_than_the_model_is_refused_without_a_cut_in_characters() {
    let mut parts = small_parts();
    parts.max_tokens = 3;
    let file = write(&parts);
    let model = StaticModelFile::read(&file).unwrap();
    let query = model.query_model(&file, RowSums::scalar()).unwrap();
    let mut scratch = crate::query::QueryScratch::default();
    // "q: hola mundo" is four tokens (`q`, `:`, hola, mundo) and "q: hola" three.
    assert_eq!(
        query.embed("hola mundo", DIMENSIONS, &mut scratch),
        Err(crate::query::QueryEmbedError::TooLong { max_tokens: 3 })
    );
    assert!(query.embed("hola", DIMENSIONS, &mut scratch).is_ok());
}

#[test]
fn the_views_refuse_other_bytes() {
    let file = write(&small_parts());
    let model = StaticModelFile::read(&file).unwrap();
    let mut other = file.clone();
    other.push(0);
    assert_eq!(model.table(&other).unwrap_err(), StaticFileError::OtherBytes);
    assert_eq!(model.tokenizer(&file[1..]).unwrap_err(), StaticFileError::OtherBytes);
    let parsed = ModelFile::parse(&file).unwrap();
    let copy = file.clone();
    assert_eq!(
        StaticModelFile::from_model(&parsed, &copy).unwrap_err(),
        StaticFileError::OtherBytes
    );
}

#[test]
fn refuses_a_tokenizer_the_node_cannot_build() {
    let refuse = |parts: Parts| StaticModelFile::read(&write(&parts)).unwrap_err();
    let mut parts = small_parts();
    parts.vocab = b"not a vocabulary".to_vec();
    assert!(matches!(refuse(parts), StaticFileError::Vocab(_)));
    let mut parts = small_parts();
    parts.added = encode(&[AddedTokenEntry {
        content: "[CLS]",
        id: 4,
        flags: FLAG_SPECIAL | FLAG_NORMALIZED,
    }]);
    assert!(matches!(refuse(parts), StaticFileError::AddedTokens(_)));
    let mut parts = small_parts();
    parts.added = encode(&[AddedTokenEntry { content: "[CLS]", id: 5, flags: FLAG_SPECIAL }]);
    assert_eq!(refuse(parts), StaticFileError::AddedTokenOutOfRange { id: 5, rows: 5 });
    let mut parts = small_parts();
    parts.rows = 4;
    parts.added = encode(&[]);
    assert_eq!(refuse(parts), StaticFileError::VocabularyOverRows { pieces: 5, rows: 4 });
}

#[test]
fn refuses_a_unigram_tokenizer_with_a_damaged_character_map() {
    let data = load("unigram-capped");
    let (mut parts, _) = reference_parts(data);
    // Under Miri, which interprets every byte of the file's SHA-256, a map of one entry in the original's format
    // stands for the model's.
    if cfg!(miri) {
        parts.charsmap = charsmap_blob(&[("\u{ff21}".as_bytes().to_vec(), b"A".to_vec())]);
    }
    assert!(StaticModelFile::read(&write(&parts)).is_ok(), "the map before it is damaged");
    // A replacement that is not UTF-8: the trie of the map is whole, its strings are not.
    parts.charsmap.push(0xFF);
    assert!(matches!(
        StaticModelFile::read(&write(&parts)).unwrap_err(),
        StaticFileError::Charsmap(CharsmapError::NotUtf8)
    ));
    let (mut parts, _) = reference_parts(data);
    parts.charsmap = vec![1, 0, 0, 0];
    assert!(matches!(
        StaticModelFile::read(&write(&parts)).unwrap_err(),
        StaticFileError::Charsmap(_)
    ));
}

#[test]
fn a_graph_model_is_not_a_static_one() {
    let params = [
        (PARAM_INPUT_IDS, ParamValue::Text("input_ids")),
        (PARAM_ATTENTION_MASK, ParamValue::Text("attention_mask")),
        (PARAM_OUTPUT, ParamValue::Text("last_hidden_state")),
        (PARAM_PADDING_TOKEN, ParamValue::UInt(0)),
        (PARAM_OPERATOR_SET, ParamValue::UInt(u64::from(executor::GRAPH_OPERATOR_SET))),
        (PARAM_MEMORY_BYTES, ParamValue::UInt(4096)),
    ];
    let parts = small_parts();
    let tokenizer = GraphTokenizerSettings {
        model: ModelSettings::Static(TokenizerSettings::WordPiece {
            common: Common { unknown_id: 1, chars_per_token: 0, drop_unknown: false },
            normalizer: BertNormalizer::BERT,
            continuation_prefix: "##",
            max_word_chars: 100,
        }),
        post: PostSettings {
            cls_id: None,
            sep_id: None,
            pad_id: 0,
            pair_template: "A B",
            max_tokens: 0,
            padding_side: executor::PADDING_RIGHT,
        },
    };
    let mut architecture: Vec<Parameter<'_>> =
        params.iter().map(|&(key, value)| Parameter { key, value }).collect();
    architecture.extend(tokenizer.parameters());
    let d = Descriptor {
        level: Level::Encoder,
        executor: executor::GRAPH_NAME,
        architecture,
        matryoshka_dimensions: vec![],
        tokenizer: TokenizerKind::WordPiece,
        ..descriptor(&parts)
    };
    let vocab = [
        TensorData {
            name: executor::TENSOR_VOCABULARY,
            dtype: DType::U8,
            shape: &[4],
            bytes: b"wxyz",
        },
        TensorData {
            name: executor::TENSOR_ADDED_TOKENS,
            dtype: DType::U8,
            shape: &[4],
            bytes: &[0; 4],
        },
    ];
    let file = write_model(&d, b"graph", &vocab).unwrap();
    assert_eq!(
        StaticModelFile::read(&file).unwrap_err(),
        StaticFileError::NotStatic(executor::GRAPH_NAME.to_owned())
    );
}
