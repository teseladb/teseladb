//! The settings of a graph model's tokenizer through its descriptor, and the pair template's text.

use super::*;
use crate::executor::{GRAPH_NAME, PADDING_LEFT, PADDING_RIGHT, SPLIT_LETTERS_DIGITS_PUNCTUATION};
use crate::tokenizer::normalize::BertNormalizer;
use crate::tokenizer::settings::Common;
use crate::weights::descriptor::{Kind, Level, Pooling};

fn descriptor<'a>(tokenizer: TokenizerKind, architecture: Vec<Parameter<'a>>) -> Descriptor<'a> {
    Descriptor {
        name: "teseladb/graph-settings-test",
        version: 1,
        level: Level::Encoder,
        kind: Kind::Embedding,
        executor: GRAPH_NAME,
        architecture,
        dimensions: 2,
        matryoshka_dimensions: vec![],
        tokenizer,
        tokenizer_version: 1,
        max_tokens: 512,
        pooling: Pooling::Mean,
        normalize: true,
        query_prefix: "",
        document_prefix: "",
        license: "MIT",
        origin: "test",
    }
}

fn post(cls_id: Option<u32>, pair_template: &str) -> PostSettings<'_> {
    PostSettings {
        cls_id,
        sep_id: cls_id.map(|c| c + 1),
        pad_id: 0,
        pair_template,
        max_tokens: 128,
        padding_side: PADDING_RIGHT,
    }
}

fn wordpiece() -> GraphTokenizerSettings<'static> {
    GraphTokenizerSettings {
        model: ModelSettings::Static(TokenizerSettings::WordPiece {
            common: Common { unknown_id: 100, chars_per_token: 0, drop_unknown: false },
            normalizer: BertNormalizer::BERT,
            continuation_prefix: "##",
            max_word_chars: 100,
        }),
        post: post(Some(101), "CLS A SEP B:1 SEP:1"),
    }
}

fn unigram() -> GraphTokenizerSettings<'static> {
    GraphTokenizerSettings {
        model: ModelSettings::Static(TokenizerSettings::Unigram {
            common: Common { unknown_id: 3, chars_per_token: 16, drop_unknown: false },
            spaced_ascii: "",
            collapse_whitespace: true,
            words_apart: true,
        }),
        post: post(Some(0), "CLS A SEP SEP B SEP"),
    }
}

fn bpe() -> GraphTokenizerSettings<'static> {
    GraphTokenizerSettings {
        model: ModelSettings::Bpe(BpeSettings {
            byte_level: true,
            add_prefix_space: false,
            continuing_subword_prefix: "",
            ignore_merges: true,
            split_pattern: SPLIT_LETTERS_DIGITS_PUNCTUATION,
        }),
        post: PostSettings { padding_side: PADDING_LEFT, ..post(None, "A B") },
    }
}

#[test]
fn the_settings_of_each_tokenizer_go_through_the_descriptor_unchanged() {
    for s in [wordpiece(), unigram(), bpe()] {
        let d = descriptor(s.kind(), s.parameters());
        assert_eq!(GraphTokenizerSettings::from_descriptor(&d).unwrap(), s);
    }
}

#[test]
fn a_tokenizer_without_special_tokens_writes_the_no_token_value() {
    let p = bpe().parameters();
    let cls = p.iter().find(|p| p.key == PARAM_TOKENIZER_CLS_ID).unwrap();
    assert_eq!(cls.value.as_uint(), Some(NO_TOKEN));
}

#[test]
fn a_setting_out_of_its_range_is_refused() {
    let mut p = bpe().parameters();
    p.retain(|p| p.key != PARAM_TOKENIZER_SPLIT_PATTERN);
    p.push(Parameter { key: PARAM_TOKENIZER_SPLIT_PATTERN, value: ParamValue::Text("\\s+") });
    let d = descriptor(TokenizerKind::Bpe, p);
    assert_eq!(
        GraphTokenizerSettings::from_descriptor(&d),
        Err(ModelFileError::InvalidParameter(PARAM_TOKENIZER_SPLIT_PATTERN))
    );
}

#[test]
fn the_pair_template_reads_back_its_text() {
    for text in ["CLS A SEP B:1 SEP:1", "CLS A SEP SEP B SEP", "CLS A SEP CLS:1 B:1 SEP:1", "A B"] {
        assert_eq!(PairTemplate::parse(text).map(|t| t.text()).as_deref(), Some(text));
    }
    for bad in ["", "A", "B A", "A A B", "CLS A SEP B:2", "CLS  A B", "MASK A B"] {
        assert_eq!(PairTemplate::parse(bad), None, "{bad:?}");
    }
}
