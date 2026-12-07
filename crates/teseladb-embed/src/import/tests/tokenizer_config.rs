//! The tokenizer of an imported model read from its `tokenizer.json` (026 T301, FR-089, FR-090): the configurations of
//! `contracts/onnx-import.md` accepted, the special tokens of the post-processor, the padding token, the vocabulary
//! indexed, each other component refused with its name, and the importer taking it as any other tokenizer.

use teseladb_infer::onnx::NoExternalFiles;

use super::{embedding_graph, model_of, options, registry};
use crate::convert::tokenizer::{Cap, TokenizerJsonError};
use crate::executor::{PARAM_PADDING_TOKEN, TENSOR_VOCABULARY};
use crate::import::{ImportTokenizer, TokenizerConfig, import_onnx};
use crate::tokenizer::settings::TokenizerSettings;
use crate::tokenizer::{UNIGRAM_VERSION, WORDPIECE_VERSION};
use crate::weights::descriptor::{Kind, ParamValue, TokenizerKind};
use crate::weights::model_file::ModelFile;

pub(super) const ADDED: &str = r#"[
    {"id": 0, "content": "[PAD]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 1, "content": "[UNK]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 2, "content": "[CLS]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true},
    {"id": 3, "content": "[SEP]", "single_word": false, "lstrip": false, "rstrip": false, "normalized": false, "special": true}
]"#;

pub(super) const BERT: &str = r#"{"type": "BertNormalizer", "clean_text": true, "handle_chinese_chars": true, "strip_accents": null, "lowercase": true}"#;

pub(super) const TEMPLATE: &str = r#"{"type": "TemplateProcessing",
    "single": [{"SpecialToken": {"id": "[CLS]", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}},
        {"SpecialToken": {"id": "[SEP]", "type_id": 0}}],
    "pair": [{"SpecialToken": {"id": "[CLS]", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}},
        {"SpecialToken": {"id": "[SEP]", "type_id": 0}}, {"Sequence": {"id": "B", "type_id": 1}},
        {"SpecialToken": {"id": "[SEP]", "type_id": 1}}],
    "special_tokens": {"[CLS]": {"id": "[CLS]", "ids": [2], "tokens": ["[CLS]"]},
        "[SEP]": {"id": "[SEP]", "ids": [3], "tokens": ["[SEP]"]}}}"#;

pub(super) const TRUNCATION: &str =
    r#"{"direction": "Right", "max_length": 128, "strategy": "LongestFirst", "stride": 0}"#;

pub(super) const PADDING: &str = r#"{"strategy": "BatchLongest", "direction": "Right", "pad_to_multiple_of": null,
    "pad_id": 0, "pad_type_id": 0, "pad_token": "[PAD]"}"#;

/// The parts of a WordPiece `tokenizer.json` a test changes.
pub(super) struct Parts<'a> {
    pub(super) truncation: &'a str,
    pub(super) padding: &'a str,
    pub(super) normalizer: &'a str,
    pub(super) pre_tokenizer: &'a str,
    pub(super) post_processor: &'a str,
    pub(super) model: &'a str,
    pub(super) added: &'a str,
}

/// The model of the tests: seven pieces, the four special tokens first.
pub(super) const WORDPIECE: &str = r###"{"type": "WordPiece", "unk_token": "[UNK]", "continuing_subword_prefix": "##",
    "max_input_chars_per_word": 100,
    "vocab": {"[PAD]": 0, "[UNK]": 1, "[CLS]": 2, "[SEP]": 3, "hola": 4, "mundo": 5, "##s": 6}}"###;

impl Parts<'static> {
    pub(super) fn bert() -> Parts<'static> {
        Parts {
            truncation: TRUNCATION,
            padding: PADDING,
            normalizer: BERT,
            pre_tokenizer: r#"{"type": "BertPreTokenizer"}"#,
            post_processor: TEMPLATE,
            model: WORDPIECE,
            added: ADDED,
        }
    }
}

impl Parts<'_> {
    pub(super) fn json(&self) -> String {
        format!(
            r#"{{"version": "1.0", "truncation": {}, "padding": {}, "added_tokens": {},
            "normalizer": {}, "pre_tokenizer": {}, "post_processor": {}, "decoder": null, "model": {}}}"#,
            self.truncation,
            self.padding,
            self.added,
            self.normalizer,
            self.pre_tokenizer,
            self.post_processor,
            self.model
        )
    }
}

fn read(parts: &Parts<'_>) -> TokenizerConfig {
    TokenizerConfig::from_json(parts.json().as_bytes(), Cap::None).expect("the tokenizer is read")
}

fn refused(parts: &Parts<'_>) -> TokenizerJsonError {
    TokenizerConfig::from_json(parts.json().as_bytes(), Cap::None)
        .expect_err("the tokenizer is refused")
}

/// The message of a refusal, which has to name each of `names`.
fn refused_naming(parts: &Parts<'_>, names: &[&str]) {
    let message = refused(parts).to_string();
    for name in names {
        assert!(message.contains(name), "{message:?} does not name {name:?}");
    }
}

#[test]
fn reads_a_wordpiece_tokenizer_with_its_special_tokens() {
    let t = read(&Parts::bert());
    assert_eq!(t.kind(), TokenizerKind::WordPiece);
    assert_eq!(t.version(), WORDPIECE_VERSION);
    assert_eq!(t.vocabulary_size(), 7);
    assert_eq!(t.padding_token(), 0);
    assert_eq!(t.special_tokens(), (&[2u32][..], &[3u32][..]));
    assert!(!t.vocabulary().is_empty());
    assert_eq!(t.vocabulary(), t.converted().unwrap().vocabulary());
    assert_eq!(t.encode("Hola mundos", 512), [2, 4, 5, 6, 3]);
    // An added token in the text is found as it is.
    assert_eq!(t.encode("[CLS]hola", 512), [2, 2, 4, 3]);
}

#[test]
fn cuts_to_the_maximum_length_with_the_special_tokens_in_it() {
    let t = read(&Parts::bert());
    assert_eq!(t.encode("hola mundo hola mundo", 4), [2, 4, 5, 3]);
    assert_eq!(t.encode("hola mundo", 2), [2, 3]);
    assert_eq!(t.encode("hola", 1), [2]);
}

#[test]
fn reads_the_special_tokens_of_each_post_processor() {
    let bert = r#"{"type": "BertProcessing", "sep": ["[SEP]", 3], "cls": ["[CLS]", 2]}"#;
    let roberta = r#"{"type": "RobertaProcessing", "sep": ["[SEP]", 3], "cls": ["[CLS]", 2],
        "trim_offsets": true, "add_prefix_space": false}"#;
    for post_processor in [bert, roberta] {
        let t = read(&Parts { post_processor, ..Parts::bert() });
        assert_eq!(t.encode("hola", 512), [2, 4, 3], "{post_processor}");
    }
    let t = read(&Parts { post_processor: "null", ..Parts::bert() });
    assert_eq!(t.special_tokens(), (&[][..], &[][..]));
    assert_eq!(t.encode("hola mundos", 512), [4, 5, 6]);
    // A template without special tokens.
    let bare = r#"{"type": "TemplateProcessing", "single": [{"Sequence": {"id": "A", "type_id": 0}}],
        "pair": [{"Sequence": {"id": "A", "type_id": 0}}, {"Sequence": {"id": "B", "type_id": 0}}],
        "special_tokens": {}}"#;
    assert_eq!(read(&Parts { post_processor: bare, ..Parts::bert() }).encode("hola", 512), [4]);
}

#[test]
fn takes_the_padding_token_from_the_padding_or_the_added_tokens() {
    let other = r#"{"strategy": "BatchLongest", "direction": "Right", "pad_to_multiple_of": null,
        "pad_id": 1, "pad_type_id": 0, "pad_token": "[UNK]"}"#;
    assert_eq!(read(&Parts { padding: other, ..Parts::bert() }).padding_token(), 1);
    // Without padding, the added token [PAD].
    let t = read(&Parts { padding: "null", truncation: "null", ..Parts::bert() });
    assert_eq!(t.padding_token(), 0);
    // Without either, the tokenizer has no token to pad a batch with.
    let added = r#"[{"id": 1, "content": "[UNK]", "single_word": false, "lstrip": false, "rstrip": false,
        "normalized": false, "special": true}]"#;
    refused_naming(
        &Parts { padding: "null", added, post_processor: "null", ..Parts::bert() },
        &["padding"],
    );
}

/// The truncation and the padding written by the original's runtime before it had a direction (the file of the
/// importer's test list's embedding model, 026 T306): the original reads them as on the right, its default.
#[test]
fn reads_a_truncation_and_a_padding_without_a_direction_as_on_the_right() {
    let truncation = r#"{"max_length": 128, "strategy": "LongestFirst", "stride": 0}"#;
    let padding = r#"{"strategy": {"Fixed": 128}, "pad_to_multiple_of": null, "pad_id": 0,
        "pad_type_id": 0, "pad_token": "[PAD]"}"#;
    let t = read(&Parts { truncation, padding, ..Parts::bert() });
    assert_eq!((t.padding_token(), t.encode("hola mundos", 512)), (0, vec![2, 4, 5, 6, 3]));
    let left =
        r#"{"direction": "Left", "max_length": 128, "strategy": "LongestFirst", "stride": 0}"#;
    refused_naming(&Parts { truncation: left, ..Parts::bert() }, &["truncation direction Left"]);
}

/// A WordPiece tokenizer whose normalizer or pre-tokenizer is of another type is refused with that type's name
/// (FR-090; the importer's test list, 026 T306, whose message named only the component).
#[test]
fn refuses_a_wordpiece_normalizer_or_pre_tokenizer_of_another_type_with_its_type() {
    let digits = r#"{"type": "Digits", "individual_digits": true}"#;
    refused_naming(&Parts { pre_tokenizer: digits, ..Parts::bert() }, &["pre-tokenizer", "Digits"]);
    let nfkc = r#"{"type": "NFKC"}"#;
    refused_naming(&Parts { normalizer: nfkc, ..Parts::bert() }, &["normalizer", "NFKC"]);
}

#[test]
fn refuses_each_component_it_does_not_run_with_its_name() {
    let base = Parts::bert();
    refused_naming(
        &Parts { post_processor: r#"{"type": "ByteLevel", "trim_offsets": true}"#, ..base },
        &["ByteLevel"],
    );
    let base = Parts::bert();
    let typed =
        TEMPLATE.replacen(r#""type_id": 0}}, {"Sequence""#, r#""type_id": 1}}, {"Sequence""#, 1);
    refused_naming(&Parts { post_processor: &typed, ..base }, &["type_id"]);
    let base = Parts::bert();
    let second = TEMPLATE.replacen(r#"{"Sequence": {"id": "A""#, r#"{"Sequence": {"id": "B""#, 1);
    refused_naming(&Parts { post_processor: &second, ..base }, &["Sequence B"]);
    let base = Parts::bert();
    let unknown = TEMPLATE.replacen("\"[CLS]\", \"type_id\"", "\"[BOS]\", \"type_id\"", 1);
    refused_naming(&Parts { post_processor: &unknown, ..base }, &["[BOS]"]);
    let base = Parts::bert();
    let far = r#"{"type": "BertProcessing", "sep": ["[SEP]", 70], "cls": ["[CLS]", 2]}"#;
    refused_naming(&Parts { post_processor: far, ..base }, &["70"]);
    let base = Parts::bert();
    let left = TRUNCATION.replace("Right", "Left");
    refused_naming(&Parts { truncation: &left, ..base }, &["truncation", "Left"]);
    let base = Parts::bert();
    let stride = TRUNCATION.replace("\"stride\": 0", "\"stride\": 2");
    refused_naming(&Parts { truncation: &stride, ..base }, &["stride"]);
    let base = Parts::bert();
    let left = PADDING.replace("Right", "Left");
    refused_naming(&Parts { padding: &left, ..base }, &["padding", "Left"]);
    let base = Parts::bert();
    refused_naming(&Parts { normalizer: r#"{"type": "Lowercase"}"#, ..base }, &["normalizer"]);
    let base = Parts::bert();
    refused_naming(
        &Parts { pre_tokenizer: r#"{"type": "Whitespace"}"#, ..base },
        &["pre-tokenizer"],
    );
    let base = Parts::bert();
    let bpe = r#"{"type": "BPE", "dropout": null, "unk_token": null, "continuing_subword_prefix": null,
        "end_of_word_suffix": null, "fuse_unk": false, "byte_fallback": false, "vocab": {"a": 0}, "merges": []}"#;
    refused_naming(&Parts { model: bpe, ..base }, &["BPE"]);
}

#[test]
fn refuses_a_single_text_template_the_input_step_does_not_build() {
    let sequence_a = r#"{"Sequence": {"id": "A", "type_id": 0}}"#;
    let twice = TEMPLATE.replacen(sequence_a, &format!("{sequence_a}, {sequence_a}"), 1);
    refused_naming(&Parts { post_processor: &twice, ..Parts::bert() }, &["Sequence A"]);
    let without = TEMPLATE.replacen(&format!("{sequence_a},"), "", 1);
    refused_naming(&Parts { post_processor: &without, ..Parts::bert() }, &["sequence A"]);
    // Two tokens before the text: the node puts one on each side.
    let two = TEMPLATE.replacen(r#""ids": [2]"#, r#""ids": [2, 3]"#, 1);
    refused_naming(&Parts { post_processor: &two, ..Parts::bert() }, &["[2, 3]"]);
    // A special token of a BertProcessing is a name and an id.
    let unnamed = r#"{"type": "BertProcessing", "sep": ["[SEP]", 3], "cls": [2, 2]}"#;
    assert_eq!(
        refused(&Parts { post_processor: unnamed, ..Parts::bert() }),
        TokenizerJsonError::Field("cls")
    );
    let wide = PADDING.replace(r#""pad_id": 0"#, r#""pad_id": 4294967296"#);
    assert_eq!(
        refused(&Parts { padding: &wide, ..Parts::bert() }),
        TokenizerJsonError::TooLarge("pad_id")
    );
}

/// A Unigram `tokenizer.json` with the Metaspace pre-tokenizer and no normalizer step but the folding of white space.
fn unigram_json() -> String {
    r#"{"version": "1.0", "truncation": null, "padding": null,
        "added_tokens": [{"id": 0, "content": "<pad>", "single_word": false, "lstrip": false, "rstrip": false,
            "normalized": false, "special": true}, {"id": 1, "content": "<unk>", "single_word": false,
            "lstrip": false, "rstrip": false, "normalized": false, "special": true}],
        "normalizer": {"type": "Sequence", "normalizers": [{"type": "Replace", "pattern": {"Regex": "\\s+"},
            "content": " "}, {"type": "Strip", "strip_left": true, "strip_right": true}]},
        "pre_tokenizer": {"type": "Metaspace", "replacement": "▁", "prepend_scheme": "always", "split": false},
        "post_processor": null, "decoder": null,
        "model": {"type": "Unigram", "unk_id": 1, "byte_fallback": false,
            "vocab": [["<pad>", 0.0], ["<unk>", 0.0], ["▁hola", -1.0], ["▁", -2.0], ["h", -3.0], ["o", -3.0],
                ["l", -3.0], ["a", -3.0]]}}"#
        .to_string()
}

#[test]
fn a_unigram_tokenizer_needs_the_cut_of_its_reference() {
    let json = unigram_json();
    let t = TokenizerConfig::from_json(json.as_bytes(), Cap::Capped).unwrap();
    assert_eq!(t.kind(), TokenizerKind::Unigram);
    assert_eq!(t.version(), UNIGRAM_VERSION);
    assert_eq!(t.padding_token(), 0);
    assert_eq!(t.encode("  hola ", 512), [2]);
    // Without a cut in characters its words would have no bound.
    let error = TokenizerConfig::from_json(json.as_bytes(), Cap::None).unwrap_err();
    assert!(error.to_string().contains("Unigram"), "{error}");
}

#[test]
fn a_graph_model_takes_a_unigram_tokenizer_that_splits_words_before_metaspace() {
    let json = unigram_json().replace(
        r#"{"type": "Metaspace", "replacement": "▁", "prepend_scheme": "always", "split": false}"#,
        r#"{"type": "Sequence", "pretokenizers": [{"type": "WhitespaceSplit"},
            {"type": "Metaspace", "replacement": "▁", "add_prefix_space": true}]}"#,
    );
    let t = TokenizerConfig::from_json(json.as_bytes(), Cap::Graph).unwrap();
    assert_eq!(t.kind(), TokenizerKind::Unigram);
    assert_eq!(t.encode("  hola\thola ", 512), [2, 2]);
    // Each word is cut on its own, as the reference cuts each string the split gives it.
    let settings = t.converted().expect("a Unigram tokenizer is converted").settings();
    assert!(
        matches!(settings, TokenizerSettings::Unigram { words_apart: true, .. }),
        "{settings:?}"
    );
    // A Metaspace alone keeps the sums of the whole text.
    let alone = TokenizerConfig::from_json(unigram_json().as_bytes(), Cap::Capped).unwrap();
    let settings = alone.converted().unwrap().settings();
    assert!(
        matches!(settings, TokenizerSettings::Unigram { words_apart: false, .. }),
        "{settings:?}"
    );
}

/// A byte-level BPE `tokenizer.json`: four pieces, one merge and the padding token.
const BPE_JSON: &str = r#"{"version": "1.0", "truncation": null,
    "padding": {"strategy": "BatchLongest", "direction": "Right", "pad_to_multiple_of": null, "pad_id": 3,
        "pad_type_id": 0, "pad_token": "Ġ"},
    "added_tokens": [{"id": 4, "content": "<s>", "single_word": false, "lstrip": false, "rstrip": false,
        "normalized": false, "special": true}],
    "normalizer": null,
    "pre_tokenizer": {"type": "ByteLevel", "add_prefix_space": false, "trim_offsets": true, "use_regex": false},
    "post_processor": {"type": "TemplateProcessing",
        "single": [{"SpecialToken": {"id": "<s>", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}}],
        "pair": [{"SpecialToken": {"id": "<s>", "type_id": 0}}, {"Sequence": {"id": "A", "type_id": 0}},
            {"Sequence": {"id": "B", "type_id": 1}}],
        "special_tokens": {"<s>": {"id": "<s>", "ids": [4], "tokens": ["<s>"]}}},
    "decoder": null,
    "model": {"type": "BPE", "dropout": null, "unk_token": null, "continuing_subword_prefix": null,
        "end_of_word_suffix": null, "fuse_unk": false, "byte_fallback": false, "ignore_merges": true,
        "vocab": {"a": 0, "b": 1, "ab": 2, "Ġ": 3}, "merges": [["a", "b"]]}}"#;

#[test]
fn a_graph_model_takes_a_byte_level_bpe_tokenizer() {
    let t = TokenizerConfig::from_json(BPE_JSON.as_bytes(), Cap::Graph).unwrap();
    assert_eq!(t.kind(), TokenizerKind::Bpe);
    assert_eq!(t.vocabulary_size(), 5);
    assert_eq!(t.padding_token(), 3);
    assert_eq!(t.special_tokens(), (&[4u32][..], &[][..]));
    // The space is the byte-level «Ġ»; the pair merges into «ab».
    assert_eq!(t.encode("ab ab", 512), [4, 2, 3, 2]);
    // With a space put before a word: the first word gets one, the second has its own.
    let spaced = BPE_JSON.replace(r#""add_prefix_space": false"#, r#""add_prefix_space": true"#);
    let t = TokenizerConfig::from_json(spaced.as_bytes(), Cap::Graph).unwrap();
    assert_eq!(t.encode("ab ab", 512), [4, 3, 2, 3, 2]);
    // A static model does not run BPE.
    let static_bpe =
        crate::import::StaticSources { weights: &[], config: None, tokenizer: BPE_JSON.as_bytes() };
    let error = crate::import::import_static(&static_bpe, &options(Kind::Embedding)).unwrap_err();
    assert!(error.to_string().contains("BPE"), "{error}");
}

/// The node reads the merges of a BPE tokenizer back from the model file, and its tokenizer cuts as the import's.
#[test]
fn the_merges_of_a_bpe_tokenizer_come_back_from_the_model_file() {
    use crate::encoder::input::TextTokenizer;
    use crate::tokenizer::graph::{GraphTokenizer, file_merges};
    use crate::tokenizer::stream::Scratch;
    let t = TokenizerConfig::from_json(BPE_JSON.as_bytes(), Cap::Graph).unwrap();
    let imported = import_onnx(
        &model_of(&embedding_graph()),
        &NoExternalFiles,
        &t,
        &options(Kind::Embedding),
        &registry(),
    )
    .unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    let merges = file_merges(&file).unwrap().expect("the merges of a BPE tokenizer");
    assert_eq!(merges.len(), 1);
    let read = GraphTokenizer::of_file(&file, Some(&merges)).unwrap();
    let mut out = Vec::new();
    assert!(!TextTokenizer::encode(&read, "ab ab", 8, &mut Scratch::default(), &mut out));
    assert_eq!(out, [2, 3, 2]);
    assert_eq!(TextTokenizer::special_tokens(&read), (&[4u32][..], &[][..]));
    // Cut at two tokens, it says so.
    out.clear();
    assert!(TextTokenizer::encode(&read, "ab ab", 2, &mut Scratch::default(), &mut out));
    assert_eq!(out, [2, 3]);
}

fn bpe_refusal(from: &str, to: &str) -> TokenizerJsonError {
    assert!(BPE_JSON.contains(from), "{from}");
    TokenizerConfig::from_json(BPE_JSON.replace(from, to).as_bytes(), Cap::Graph)
        .expect_err("the tokenizer is refused")
}

#[test]
fn refuses_a_bpe_tokenizer_it_does_not_run_the_same_way() {
    let byte_level = r#"{"type": "ByteLevel", "add_prefix_space": false, "trim_offsets": true, "use_regex": false}"#;
    let split = |fields: &str| {
        format!(
            r#"{{"type": "Sequence", "pretokenizers": [{{"type": "Split"{fields}}}, {byte_level}]}}"#
        )
    };
    let isolated = r#", "pattern": {"Regex": "x"}, "behavior": "Isolated", "invert": false"#;
    let cases = [
        ("a dropout", r#""dropout": null"#.to_owned(), r#""dropout": 0.1"#.to_owned()),
        (
            "a fused unknown token",
            r#""fuse_unk": false"#.to_owned(),
            r#""fuse_unk": true"#.to_owned(),
        ),
        (
            "a normalizer",
            r#""normalizer": null"#.to_owned(),
            r#""normalizer": {"type": "NFC"}"#.to_owned(),
        ),
        ("another pre-tokenizer", byte_level.to_owned(), r#"{"type": "Whitespace"}"#.to_owned()),
        (
            "a byte level with its own expression",
            r#""use_regex": false"#.to_owned(),
            r#""use_regex": true"#.to_owned(),
        ),
        (
            "a sequence of one",
            byte_level.to_owned(),
            format!(r#"{{"type": "Sequence", "pretokenizers": [{byte_level}]}}"#),
        ),
        (
            "a sequence that does not start with a Split",
            byte_level.to_owned(),
            format!(
                r#"{{"type": "Sequence", "pretokenizers": [{{"type": "Digits"}}, {byte_level}]}}"#
            ),
        ),
        (
            "a Split that removes",
            byte_level.to_owned(),
            split(&isolated.replace("Isolated", "Removed")),
        ),
        (
            "a Split inverted",
            byte_level.to_owned(),
            split(&isolated.replace(r#""invert": false"#, r#""invert": true"#)),
        ),
        ("a Split of another expression", byte_level.to_owned(), split(isolated)),
        (
            "a merge repeated",
            r#""merges": [["a", "b"]]"#.to_owned(),
            r#""merges": [["a", "b"], ["a", "b"]]"#.to_owned(),
        ),
    ];
    for (what, from, to) in &cases {
        assert!(matches!(bpe_refusal(from, to), TokenizerJsonError::Unsupported(_)), "{what}");
    }
    // A merge that is not two pieces is a damaged list, in either of its two forms.
    for merges in [r#"[["a"]]"#, r#"["ab"]"#, "[1]"] {
        assert_eq!(
            bpe_refusal(r#"[["a", "b"]]"#, merges),
            TokenizerJsonError::Field("merges"),
            "{merges}"
        );
    }
    // The merge written as one text with a space reads as the pair.
    let as_text = BPE_JSON.replace(r#"[["a", "b"]]"#, r#"["a b"]"#);
    let t = TokenizerConfig::from_json(as_text.as_bytes(), Cap::Graph).unwrap();
    assert_eq!(t.encode("ab ab", 512), [4, 2, 3, 2]);
}

#[test]
fn the_importer_takes_the_tokenizer_read_from_its_configuration() {
    let t = read(&Parts::bert());
    let imported = import_onnx(
        &model_of(&embedding_graph()),
        &NoExternalFiles,
        &t,
        &options(Kind::Embedding),
        &registry(),
    )
    .unwrap();
    let file = ModelFile::parse(&imported.file).unwrap();
    let d = file.descriptor();
    assert_eq!(d.tokenizer, TokenizerKind::WordPiece);
    assert_eq!(d.tokenizer_version, WORDPIECE_VERSION);
    assert_eq!(d.parameter(PARAM_PADDING_TOKEN).and_then(ParamValue::as_uint), Some(0));
    let vocabulary = file.tensor(TENSOR_VOCABULARY).expect("the vocabulary");
    assert_eq!(vocabulary.bytes(), t.vocabulary());
}
