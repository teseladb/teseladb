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

/// The stream tokenizer as the input step of an encoder: no special tokens, its own caps first and then
/// `max_tokens`, with the cut reported.
#[test]
fn the_stream_tokenizer_feeds_an_encoder_without_special_tokens() {
    use crate::encoder::input::TextTokenizer;
    let keys: [(&[u8], u32); 4] = [(b"[UNK]", 0), (b"hola", 1), (b"mundo", 2), (b"##s", 3)];
    let vocab = build(&keys).unwrap();
    let pipeline = Pipeline::WordPiece {
        normalizer: BertNormalizer::BERT,
        model: WordPiece {
            vocab: Vocab::from_bytes(&vocab).unwrap(),
            unk_id: 0,
            prefix: b"##",
            max_input_chars_per_word: 100,
        },
    };
    let t = Tokenizer::new(pipeline, AddedTokens::new(&[]).unwrap(), Limits::NONE).unwrap();
    let mut out = Vec::new();
    assert!(!TextTokenizer::encode(&t, "Hola mundos", 8, &mut Scratch::new(), &mut out));
    assert_eq!(out, [1, 2, 3]);
    out.clear();
    assert!(TextTokenizer::encode(&t, "Hola mundos", 2, &mut Scratch::new(), &mut out));
    assert_eq!(out, [1, 2]);
    assert_eq!(TextTokenizer::special_tokens(&t), (&[][..], &[][..]));
    assert_eq!(t.pair_separator(), &[] as &[u32]);
    assert_eq!(t.second_type_from(), Some(0));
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

const FOLD_SPACES: &str = r#"{"type": "Replace", "pattern": {"Regex": " {2,}"}, "content": " "}"#;
const FOLD_WHITESPACE: &str =
    r#"{"type": "Replace", "pattern": {"Regex": "\\s+"}, "content": " "}"#;
const STRIP: &str = r#"{"type": "Strip", "strip_left": true, "strip_right": true}"#;
const SPACE_BANG: &str = r#"{"type": "Replace", "pattern": {"String": "!"}, "content": " ! "}"#;

fn precompiled() -> String {
    format!(
        r#"{{"type": "Precompiled", "precompiled_charsmap": "{}"}}"#,
        base64_encode(&charsmap())
    )
}

fn refuse_steps(steps: &[&str]) -> TokenizerJsonError {
    refuse(&unigram_json(&unigram_normalizer(&steps.join(", ")), "", METASPACE_PRE))
}

#[test]
fn refuses_unigram_normalizer_steps_out_of_the_order_the_node_runs() {
    let map = precompiled();
    let fold_to_x = FOLD_SPACES.replace(r#""content": " ""#, r#""content": "x""#);
    let whitespace_to_x = FOLD_WHITESPACE.replace(r#""content": " ""#, r#""content": "x""#);
    let two_chars = SPACE_BANG.replace(r#""String": "!""#, r#""String": "ab""#);
    let blank = SPACE_BANG.replace(r#""String": "!""#, r#""String": " ""#);
    let left_kept = STRIP.replace(r#""strip_left": true"#, r#""strip_left": false"#);
    let (map, fold_to_x, whitespace_to_x) =
        (map.as_str(), fold_to_x.as_str(), whitespace_to_x.as_str());
    let (two_chars, blank, left_kept) = (two_chars.as_str(), blank.as_str(), left_kept.as_str());
    let cases: [(&str, &[&str]); 15] = [
        ("a second character map", &[map, map]),
        ("a character map after the folding of spaces", &[FOLD_SPACES, map]),
        ("a character map after the Strip", &[FOLD_WHITESPACE, STRIP, map]),
        ("runs of spaces replaced by another text", &[fold_to_x]),
        ("runs of spaces folded after the Strip", &[FOLD_WHITESPACE, STRIP, FOLD_SPACES]),
        ("white space replaced by another text", &[whitespace_to_x]),
        ("white space folded twice", &[FOLD_WHITESPACE, STRIP, FOLD_WHITESPACE]),
        ("two characters spaced apart", &[two_chars]),
        ("a blank spaced apart", &[blank]),
        ("the same character spaced twice", &[SPACE_BANG, SPACE_BANG]),
        ("a character spaced after the Strip", &[FOLD_WHITESPACE, STRIP, SPACE_BANG]),
        ("a Strip without the folding", &[STRIP]),
        ("a second Strip", &[FOLD_WHITESPACE, STRIP, STRIP]),
        ("a Strip of the right end only", &[FOLD_WHITESPACE, left_kept]),
        ("runs of spaces folded without white space", &[FOLD_SPACES]),
    ];
    for (what, steps) in cases {
        assert!(matches!(refuse_steps(steps), TokenizerJsonError::Unsupported(_)), "{what}");
    }
    // The same steps in the node's order convert.
    let good = [map, FOLD_SPACES, SPACE_BANG, FOLD_WHITESPACE, STRIP].join(", ");
    let json = unigram_json(&unigram_normalizer(&good), "", METASPACE_PRE);
    assert!(ConvertedTokenizer::from_json(json.as_bytes(), Cap::None).is_ok());
}

fn sequence(pre: &[&str]) -> String {
    format!(r#"{{"type": "Sequence", "pretokenizers": [{}]}}"#, pre.join(", "))
}

const WHITESPACE_SPLIT: &str = r#"{"type": "WhitespaceSplit"}"#;

fn unigram_with_pre(pre: &str) -> Result<ConvertedTokenizer, TokenizerJsonError> {
    let json = unigram_json(&unigram_normalizer(&unigram_steps()), "", pre);
    ConvertedTokenizer::from_json(json.as_bytes(), Cap::None)
}

#[test]
fn reads_the_unigram_pre_tokenizer_only_in_the_forms_the_node_runs() {
    let meta = |fields: &str| format!(r#"{{"type": "Metaspace", "replacement": "▁"{fields}}}"#);
    let refused = [
        ("another pre-tokenizer", r#"{"type": "Whitespace"}"#.to_owned()),
        ("another mark", METASPACE_PRE.replace('▁', "_")),
        ("a Metaspace that splits", METASPACE_PRE.replace(r#""split": false"#, r#""split": true"#)),
        ("a sequence of one", sequence(&[WHITESPACE_SPLIT])),
        (
            "another split first",
            sequence(&[
                r#"{"type": "Whitespace"}"#,
                meta(r#", "prepend_scheme": "always""#).as_str(),
            ]),
        ),
        ("another step second", sequence(&[WHITESPACE_SPLIT, WHITESPACE_SPLIT])),
        (
            "another mark after the split",
            sequence(&[
                WHITESPACE_SPLIT,
                r#"{"type": "Metaspace", "replacement": "_", "prepend_scheme": "always"}"#,
            ]),
        ),
        (
            "a mark on the first word only",
            sequence(&[WHITESPACE_SPLIT, meta(r#", "prepend_scheme": "first""#).as_str()]),
        ),
        (
            "no mark before the words",
            sequence(&[WHITESPACE_SPLIT, meta(r#", "add_prefix_space": false"#).as_str()]),
        ),
        ("no scheme at all", sequence(&[WHITESPACE_SPLIT, meta("").as_str()])),
    ];
    for (what, pre) in refused {
        assert!(
            matches!(unigram_with_pre(&pre), Err(TokenizerJsonError::Unsupported(_))),
            "{what}"
        );
    }
    // A Metaspace of the files before `prepend_scheme`, with its `add_prefix_space`, marks every word: the split on
    // white space before it folds the white space as the node's Strip does.
    let older = sequence(&[WHITESPACE_SPLIT, meta(r#", "add_prefix_space": true"#).as_str()]);
    let converted = unigram_with_pre(&older).unwrap();
    assert!(matches!(
        converted.settings(),
        TokenizerSettings::Unigram { collapse_whitespace: true, .. }
    ));
}

#[test]
fn refuses_a_damaged_unigram_vocabulary_or_setting() {
    let good = unigram_json(&unigram_normalizer(&unigram_steps()), "", METASPACE_PRE);
    let pair = good.replace(r#"["[UNK]", 0.0]"#, r#"["[UNK]"]"#);
    assert_eq!(refuse(&pair), TokenizerJsonError::Field("vocab"));
    let score = good.replace(r#"["[UNK]", 0.0]"#, r#"["[UNK]", "0"]"#);
    assert_eq!(refuse(&score), TokenizerJsonError::Field("vocab"));
    let outside = good.replace(r#""unk_id": 0"#, r#""unk_id": 10"#);
    assert_eq!(refuse(&outside), TokenizerJsonError::UnknownToken);
    let wide = wordpiece_json(BERT, "", ADDED)
        .replace(r#""max_input_chars_per_word": 100"#, r#""max_input_chars_per_word": 4294967296"#);
    assert_eq!(refuse(&wide), TokenizerJsonError::TooLarge("max_input_chars_per_word"));
}
