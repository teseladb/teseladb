//! Tests of the conversion of `tokenizer.json` (026 FR-013, FR-019): a WordPiece and a Unigram tokenizer convert into
//! what a static model file carries, the file's tokenizer cuts as one built by hand from the same parts, the cap comes
//! from the reference runtime, and every part the node would not run the same way is refused.

use super::*;
use crate::executor::{self, PARAM_SCALE, TENSOR_EMBEDDINGS, TENSOR_TOKEN_WEIGHTS};
use crate::static_model::file::StaticModelFile;
use crate::tokenizer::added::{AddedToken, AddedTokens};
use crate::tokenizer::max_length::Limits;
use crate::tokenizer::normalize::{Charsmap, MetaspaceNormalizer};
use crate::tokenizer::stream::{Pipeline, Scratch, Tokenizer};
use crate::tokenizer::tests::charsmap_blob;
use crate::tokenizer::unigram::{Scores, Unigram};
use crate::tokenizer::vocab::Vocab;
use crate::tokenizer::wordpiece::WordPiece;
use crate::weights::descriptor::{
    Descriptor, Kind as ModelKind, Level, ParamValue, Parameter, Pooling,
};
use crate::weights::model_writer::write_model;

fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n =
            chunk.iter().enumerate().fold(0u32, |n, (i, &b)| n | (u32::from(b) << (16 - 8 * i)));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

const ADDED: &str = r#"[
    {"id": 0, "content": "[UNK]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 4, "content": "[CLS]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}
]"#;

fn wordpiece_json(normalizer: &str, model_extra: &str, added: &str) -> String {
    format!(
        r###"{{"version": "1.0", "truncation": null, "padding": null, "added_tokens": {added},
        "normalizer": {normalizer},
        "pre_tokenizer": {{"type": "BertPreTokenizer"}},
        "post_processor": null, "decoder": null,
        "model": {{"type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##",
            "max_input_chars_per_word": 100{model_extra},
            "vocab": {{"[UNK]": 0, "hola": 1, "mundo": 2, "##s": 3, "[CLS]": 4, "año": 5}}}}}}"###
    )
}

const BERT: &str = r#"{"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true, "strip_accents": null, "lowercase": true}"#;

/// The character map of the Unigram tests: the fullwidth `Ａ` becomes `a`.
fn charsmap() -> Vec<u8> {
    charsmap_blob(&[("Ａ".as_bytes().to_vec(), b"a".to_vec())])
}

fn unigram_normalizer(steps: &str) -> String {
    format!(r#"{{"type": "Sequence", "normalizers": [{steps}]}}"#)
}

fn unigram_steps() -> String {
    format!(
        r#"{{"type": "Sequence", "normalizers": [
            {{"type": "Precompiled", "precompiled_charsmap": "{}"}},
            {{"type": "Replace", "pattern": {{"Regex": " {{2,}}"}}, "content": " "}}]}},
        {{"type": "Replace", "pattern": {{"String": "!"}}, "content": " ! "}},
        {{"type": "Replace", "pattern": {{"String": "."}}, "content": " . "}},
        {{"type": "Replace", "pattern": {{"Regex": "\\s+"}}, "content": " "}},
        {{"type": "Strip", "strip_left": true, "strip_right": true}}"#,
        base64_encode(&charsmap())
    )
}

const UNIGRAM_VOCAB: &str = r#"[["[UNK]", 0.0], ["▁hola", -1.0], ["▁", -2.0], ["h", -3.0], ["o", -3.0],
    ["l", -3.0], ["a", -3.0], ["!", -2.5], ["▁a", -1.5], [".", -2.5]]"#;

fn unigram_json(normalizer: &str, model_extra: &str, pre: &str) -> String {
    format!(
        r#"{{"version": "1.0", "truncation": null, "padding": null,
        "added_tokens": [{{"id": 0, "content": "[UNK]", "single_word": false, "lstrip": false, "rstrip": false,
            "normalized": false, "special": true}}],
        "normalizer": {normalizer},
        "pre_tokenizer": {pre},
        "post_processor": null, "decoder": null,
        "model": {{"type": "Unigram", "unk_id": 0, "byte_fallback": false{model_extra},
            "vocab": {UNIGRAM_VOCAB}}}}}"#
    )
}

const METASPACE_PRE: &str =
    r#"{"type": "Metaspace", "replacement": "▁", "prepend_scheme": "always", "split": false}"#;

/// A model file of `converted` with a table of zeros and ones, two dimensions.
fn model_file(converted: &ConvertedTokenizer) -> Vec<u8> {
    let settings = converted.settings();
    let mut architecture = vec![Parameter { key: PARAM_SCALE, value: ParamValue::Float(1.0) }];
    architecture.extend(settings.parameters());
    let d = Descriptor {
        name: "teseladb/converted-test",
        version: 1,
        level: Level::Static,
        kind: ModelKind::Embedding,
        executor: executor::STATIC_NAME,
        architecture,
        dimensions: 2,
        matryoshka_dimensions: vec![],
        tokenizer: settings.kind(),
        tokenizer_version: 1,
        max_tokens: 16,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license: "MIT",
        origin: "test",
    };
    let rows = converted.pieces();
    let embeddings = vec![1u8; rows * 2];
    let weights = vec![1u8; rows];
    let shape = [rows as u64, 2];
    let one = [rows as u64];
    let mut tensors = vec![
        TensorData { name: TENSOR_EMBEDDINGS, dtype: DType::I8, shape: &shape, bytes: &embeddings },
        TensorData { name: TENSOR_TOKEN_WEIGHTS, dtype: DType::U8, shape: &one, bytes: &weights },
    ];
    tensors.extend(converted.tensors());
    write_model(&d, &[], &tensors).unwrap()
}

fn ids(tokenizer: &Tokenizer<'_>, text: &str) -> Vec<u32> {
    let mut out = Vec::new();
    tokenizer.encode(text, &mut Scratch::new(), &mut out);
    out
}

const TEXTS: [&str; 7] =
    ["[CLS]Hola mundos", "AÑO", "hola  ¡mundo!", "Ａhola. a!", "", "[UNK]x[CLS]", "  hola   a  "];

#[test]
fn a_wordpiece_tokenizer_converts_into_what_its_file_carries() {
    let json = wordpiece_json(BERT, "", ADDED);
    let converted = ConvertedTokenizer::from_json(json.as_bytes(), Cap::None).unwrap();
    assert_eq!(converted.pieces(), 6);
    assert_eq!(
        converted.settings(),
        TokenizerSettings::WordPiece {
            common: Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false },
            normalizer: BertNormalizer::BERT,
            continuation_prefix: "##",
            max_word_chars: 100,
        }
    );
    let names: Vec<&str> = converted.tensors().iter().map(|t| t.name).collect();
    assert_eq!(names, [TENSOR_VOCABULARY, TENSOR_ADDED_TOKENS]);
    let file = model_file(&converted);
    let model = StaticModelFile::read(&file).unwrap();
    let read = model.tokenizer(&file).unwrap();
    // The same pieces built by hand.
    let keys: [(&[u8], u32); 6] = [
        (b"[UNK]", 0),
        (b"hola", 1),
        (b"mundo", 2),
        (b"##s", 3),
        (b"[CLS]", 4),
        ("año".as_bytes(), 5),
    ];
    let vocab = build(&keys).unwrap();
    let added = [AddedToken { content: "[UNK]", id: 0 }, AddedToken { content: "[CLS]", id: 4 }];
    let pipeline = Pipeline::WordPiece {
        normalizer: BertNormalizer::BERT,
        model: WordPiece {
            vocab: Vocab::from_bytes(&vocab).unwrap(),
            unk_id: 0,
            prefix: b"##",
            max_input_chars_per_word: 100,
        },
    };
    let by_hand =
        Tokenizer::new(pipeline, AddedTokens::new(&added).unwrap(), Limits::NONE).unwrap();
    for text in TEXTS {
        assert_eq!(ids(&read, text), ids(&by_hand, text), "{text:?}");
    }
    assert_eq!(ids(&read, "[CLS]Hola mundos"), [4, 1, 2, 3]);
}

#[test]
fn a_unigram_tokenizer_converts_into_what_its_file_carries() {
    let json = unigram_json(&unigram_normalizer(&unigram_steps()), "", METASPACE_PRE);
    let converted = ConvertedTokenizer::from_json(json.as_bytes(), Cap::Capped).unwrap();
    // The median of the pieces' bytes, `[UNK]` left out as an added token.
    assert_eq!(
        converted.settings(),
        TokenizerSettings::Unigram {
            common: Common { unknown_id: 0, chars_per_token: 1, drop_unknown: true },
            spaced_ascii: "!.",
            collapse_whitespace: true,
            words_apart: false,
        }
    );
    let names: Vec<&str> = converted.tensors().iter().map(|t| t.name).collect();
    assert_eq!(
        names,
        [TENSOR_VOCABULARY, TENSOR_ADDED_TOKENS, TENSOR_UNIGRAM_SCORES, TENSOR_CHARSMAP]
    );
    let charsmap_tensor = converted.tensors()[3].bytes.to_vec();
    assert_eq!(charsmap_tensor, charsmap());
    let file = model_file(&converted);
    let model = StaticModelFile::read(&file).unwrap();
    let read = model.tokenizer(&file).unwrap();
    let pieces = ["[UNK]", "▁hola", "▁", "h", "o", "l", "a", "!", "▁a", "."];
    let keys: Vec<(&[u8], u32)> =
        pieces.iter().enumerate().map(|(i, p)| (p.as_bytes(), i as u32)).collect();
    let vocab = build(&keys).unwrap();
    let scores: Vec<u8> = [0.0f64, -1.0, -2.0, -3.0, -3.0, -3.0, -3.0, -2.5, -1.5, -2.5]
        .iter()
        .flat_map(|s| s.to_le_bytes())
        .collect();
    let map = charsmap();
    let added = [AddedToken { content: "[UNK]", id: 0 }];
    let pipeline = Pipeline::Unigram {
        normalizer: MetaspaceNormalizer {
            charsmap: Some(Charsmap::from_bytes(&map).unwrap()),
            spaced_ascii: (1 << b'!') | (1 << b'.'),
            collapse_whitespace: true,
        },
        model: Unigram::new(
            Vocab::from_bytes(&vocab).unwrap(),
            Scores::from_bytes(&scores).unwrap(),
            0,
        )
        .unwrap(),
    };
    let limits = Limits { max_tokens: Some(16), chars_per_token: 1, drop_unk: true };
    let by_hand = Tokenizer::new(pipeline, AddedTokens::new(&added).unwrap(), limits).unwrap();
    for text in TEXTS {
        assert_eq!(ids(&read, text), ids(&by_hand, text), "{text:?}");
    }
    // The fullwidth letter goes through the character map: «▁a» and then «▁hola».
    assert_eq!(ids(&read, "Ａ hola"), [8, 1]);
}

#[test]
fn the_cap_comes_from_the_reference_runtime() {
    let json = wordpiece_json(BERT, "", ADDED);
    let capped = ConvertedTokenizer::from_json(json.as_bytes(), Cap::Capped).unwrap();
    // Pieces without the added tokens: hola, mundo, ##s, año (4 bytes); the one at half the count.
    assert_eq!(
        capped.settings().common(),
        Common { unknown_id: 0, chars_per_token: 4, drop_unknown: true }
    );
    let plain = ConvertedTokenizer::from_json(json.as_bytes(), Cap::None).unwrap();
    assert_eq!(
        plain.settings().common(),
        Common { unknown_id: 0, chars_per_token: 0, drop_unknown: false }
    );
}

#[test]
fn an_unset_strip_accents_follows_lowercase() {
    let cased = r#"{"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": false, "strip_accents": null, "lowercase": false}"#;
    let json = wordpiece_json(cased, "", ADDED);
    let converted = ConvertedTokenizer::from_json(json.as_bytes(), Cap::None).unwrap();
    let TokenizerSettings::WordPiece { normalizer, .. } = converted.settings() else {
        panic!("not WordPiece");
    };
    assert_eq!(
        normalizer,
        BertNormalizer {
            clean_text: true,
            handle_chinese_chars: false,
            strip_accents: false,
            lowercase: false
        }
    );
}

fn refuse(json: &str) -> TokenizerJsonError {
    ConvertedTokenizer::from_json(json.as_bytes(), Cap::None).unwrap_err()
}

#[test]
fn refuses_a_tokenizer_the_node_does_not_run_the_same_way() {
    let unsupported = |e: TokenizerJsonError| matches!(e, TokenizerJsonError::Unsupported(_));
    // WordPiece.
    assert!(unsupported(refuse(&wordpiece_json(r#"{"type": "Lowercase"}"#, "", ADDED))));
    assert!(unsupported(refuse(&wordpiece_json(BERT, r#", "dropout": 0.1"#, ADDED))));
    assert!(unsupported(refuse(
        &wordpiece_json(BERT, "", ADDED).replace("BertPreTokenizer", "Whitespace")
    )));
    assert!(unsupported(refuse(
        &wordpiece_json(BERT, "", ADDED)
            .replace(r#""truncation": null"#, r#""truncation": {"max_length": 8}"#)
    )));
    assert!(unsupported(refuse(&wordpiece_json(BERT, "", ADDED).replace("WordPiece", "BPE"))));
    // Unigram.
    let steps = unigram_steps();
    let good = unigram_normalizer(&steps);
    assert!(unsupported(refuse(
        &unigram_json(&good, "", METASPACE_PRE)
            .replace(r#""byte_fallback": false"#, r#""byte_fallback": true"#)
    )));
    assert!(unsupported(refuse(&unigram_json(
        &good,
        "",
        &METASPACE_PRE.replace("always", "first")
    ))));
    let one_side = steps.replace(r#""strip_right": true"#, r#""strip_right": false"#);
    assert!(unsupported(refuse(&unigram_json(&unigram_normalizer(&one_side), "", METASPACE_PRE))));
    let strip = ",\n        {\"type\": \"Strip\", \"strip_left\": true, \"strip_right\": true}";
    assert!(steps.contains(strip));
    let no_strip = steps.replace(strip, "");
    assert!(unsupported(refuse(&unigram_json(&unigram_normalizer(&no_strip), "", METASPACE_PRE))));
    let other_replace = steps.replace(r#""content": " ! ""#, r#""content": "!""#);
    assert!(unsupported(refuse(&unigram_json(
        &unigram_normalizer(&other_replace),
        "",
        METASPACE_PRE
    ))));
    let nfkc = format!(r#"{{"type": "NFKC"}}, {steps}"#);
    assert!(unsupported(refuse(&unigram_json(&unigram_normalizer(&nfkc), "", METASPACE_PRE))));
    // The character map after a replacement would map what the original maps before it.
    let late = format!(
        r#"{{"type": "Replace", "pattern": {{"String": "?"}}, "content": " ? "}}, {steps}"#
    );
    assert!(unsupported(refuse(&unigram_json(&unigram_normalizer(&late), "", METASPACE_PRE))));
}

#[test]
fn refuses_a_damaged_vocabulary_or_list_of_added_tokens() {
    let gap = wordpiece_json(BERT, "", ADDED).replace(r#""año": 5"#, r#""año": 7"#);
    assert_eq!(refuse(&gap), TokenizerJsonError::VocabularyIds);
    let no_unk = wordpiece_json(BERT, "", ADDED)
        .replace(r#""unk_token": "[UNK]""#, r#""unk_token": "<unk>""#);
    assert_eq!(refuse(&no_unk), TokenizerJsonError::UnknownToken);
    let normalized = ADDED.replacen(r#""normalized": false"#, r#""normalized": true"#, 1);
    assert!(matches!(
        refuse(&wordpiece_json(BERT, "", &normalized)),
        TokenizerJsonError::AddedTokens(AddedTokenError::UnsupportedFlags { index: 0, .. })
    ));
    let outside = ADDED.replace(r#""id": 4"#, r#""id": 6"#);
    assert_eq!(refuse(&wordpiece_json(BERT, "", &outside)), TokenizerJsonError::VocabularyIds);
    assert!(matches!(refuse("{"), TokenizerJsonError::Json(_)));
    assert_eq!(refuse("{}"), TokenizerJsonError::Field("truncation"));
    let bad_map =
        unigram_steps().replace("\"precompiled_charsmap\": \"", "\"precompiled_charsmap\": \"*");
    assert_eq!(
        refuse(&unigram_json(&unigram_normalizer(&bad_map), "", METASPACE_PRE)),
        TokenizerJsonError::Base64
    );
}

#[test]
fn base64_reads_the_vectors_of_rfc_4648() {
    for (encoded, plain) in [
        ("", ""),
        ("Zg==", "f"),
        ("Zm8=", "fo"),
        ("Zm9v", "foo"),
        ("Zm9vYg==", "foob"),
        ("Zm9vYmE=", "fooba"),
        ("Zm9vYmFy", "foobar"),
    ] {
        assert_eq!(base64(encoded).unwrap(), plain.as_bytes(), "{encoded}");
        assert_eq!(base64_encode(plain.as_bytes()), encoded);
    }
    for bad in ["Zg=", "Z===", "Zg==Zg==", "Zm9*", "Zm 9"] {
        assert_eq!(base64(bad).unwrap_err(), TokenizerJsonError::Base64, "{bad}");
    }
}
