//! A graph model's BPE tokenizer: the added tokens in the raw text, the split, the merges, the special tokens around
//! the ids and the cut to the maximum length.

use super::*;
use crate::encoder::input::TextTokenizer;
use crate::executor::{PADDING_RIGHT, SPLIT_LETTERS_DIGITS_PUNCTUATION};
use crate::tokenizer::added::{AddedTokenEntry, FLAG_SPECIAL, encode};
use crate::tokenizer::graph_settings::{BpeSettings, PostSettings};
use crate::tokenizer::vocab::build;

const PIECES: [(&str, u32); 10] = [
    ("a", 0),
    ("b", 1),
    ("c", 2),
    ("ab", 3),
    ("abc", 4),
    ("bc", 5),
    (" ", 6),
    ("<s>", 7),
    ("</s>", 8),
    ("<x>", 9),
];

fn settings() -> GraphTokenizerSettings<'static> {
    GraphTokenizerSettings {
        model: ModelSettings::Bpe(BpeSettings {
            byte_level: false,
            add_prefix_space: false,
            continuing_subword_prefix: "",
            ignore_merges: false,
            split_pattern: SPLIT_LETTERS_DIGITS_PUNCTUATION,
        }),
        post: PostSettings {
            cls_id: Some(7),
            sep_id: Some(8),
            pad_id: 8,
            pair_template: "CLS A SEP CLS:1 B:1 SEP:1",
            max_tokens: 0,
            padding_side: PADDING_RIGHT,
        },
    }
}

fn encode_with(max_tokens: u32, text: &str) -> (Vec<u32>, Summary) {
    let entries: Vec<(&[u8], u32)> = PIECES.iter().map(|(p, i)| (p.as_bytes(), *i)).collect();
    let vocabulary = build(&entries).unwrap();
    let added = encode(&[
        AddedTokenEntry { content: "<s>", id: 7, flags: FLAG_SPECIAL },
        AddedTokenEntry { content: "</s>", id: 8, flags: FLAG_SPECIAL },
        AddedTokenEntry { content: "<x>", id: 9, flags: FLAG_SPECIAL },
    ]);
    let merges =
        Merges::from_bytes(&Merges::encode(&[[0, 1, 3], [3, 2, 4], [1, 2, 5]]), 10).unwrap();
    let tensors = TokenizerTensors {
        vocabulary: &vocabulary,
        added_tokens: &added,
        merges: Some(&merges),
        ..TokenizerTensors::default()
    };
    let settings = settings();
    let t = GraphTokenizer::new(&settings, max_tokens, tensors).unwrap();
    let mut out = Vec::new();
    let summary = t.encode(text, &mut GraphScratch::new(), &mut out);
    (out, summary)
}

#[test]
fn the_ids_of_a_text_go_between_its_special_tokens() {
    let (ids, summary) = encode_with(16, "abc<x>bcab ab");
    assert_eq!(ids, [7, 4, 9, 5, 3, 6, 3, 8]);
    assert_eq!(summary, Summary { tokens: 6, truncated: false });
}

#[test]
fn the_ids_are_cut_to_the_maximum_length_with_the_special_tokens_in_it() {
    let (ids, summary) = encode_with(4, "abc<x>bcab");
    assert_eq!(ids, [7, 4, 9, 8]);
    assert!(summary.truncated);
    let (ids, summary) = encode_with(4, "abc<x>");
    assert_eq!(ids, [7, 4, 9, 8]);
    assert!(!summary.truncated);
}

/// The tokenizer of the tests with `pair_template`.
fn with_template<R>(
    pair_template: &str,
    f: impl FnOnce(Result<GraphTokenizer<'_>, GraphTokenizerError>) -> R,
) -> R {
    let entries: Vec<(&[u8], u32)> = PIECES.iter().map(|(p, i)| (p.as_bytes(), *i)).collect();
    let vocabulary = build(&entries).unwrap();
    let added = encode(&[]);
    let merges = Merges::from_bytes(&Merges::encode(&[[0, 1, 3]]), 10).unwrap();
    let tensors = TokenizerTensors {
        vocabulary: &vocabulary,
        added_tokens: &added,
        merges: Some(&merges),
        ..TokenizerTensors::default()
    };
    let mut settings = settings();
    settings.post.pair_template = pair_template;
    f(GraphTokenizer::new(&settings, 16, tensors))
}

#[test]
fn the_input_step_gets_the_ids_without_the_special_tokens_and_the_pair_template() {
    with_template("CLS A SEP CLS:1 B:1 SEP:1", |t| {
        let t = t.unwrap();
        let mut out = vec![99];
        let cut = TextTokenizer::encode(&t, "abcab", 8, &mut Scratch::default(), &mut out);
        assert_eq!(out, [99, 3, 2, 3], "appended, without the special tokens");
        assert!(!cut);
        let mut out = Vec::new();
        assert!(TextTokenizer::encode(&t, "abcab", 1, &mut Scratch::default(), &mut out));
        assert_eq!(out, [3]);
        assert_eq!(TextTokenizer::special_tokens(&t), (&[7][..], &[8][..]));
        assert_eq!(t.pair_separator(), [8, 7]);
        assert_eq!(t.second_type_from(), Some(1), "type 1 from the second start token");
    });
    with_template("CLS A SEP SEP B SEP", |t| {
        let t = t.unwrap();
        assert_eq!(t.pair_separator(), [8, 8]);
        assert_eq!(t.second_type_from(), None, "every token of type 0");
    });
    with_template("CLS A SEP B:1 SEP:1", |t| {
        let t = t.unwrap();
        assert_eq!(t.pair_separator(), [8]);
        assert_eq!(t.second_type_from(), Some(1), "type 1 from the second text");
    });
}

#[test]
fn a_pair_template_the_input_step_cannot_write_does_not_build() {
    for template in [
        "CLS A SEP B SEP SEP",
        "A SEP B SEP",
        "CLS:1 A SEP B SEP",
        "CLS A SEP B SEP:1",
        "CLS A SEP SEP SEP SEP SEP B SEP",
    ] {
        with_template(template, |t| {
            let e = t.expect_err(template);
            assert_eq!(
                e,
                GraphTokenizerError::Setting(crate::executor::PARAM_TOKENIZER_PAIR_TEMPLATE)
            );
        });
    }
}

#[test]
fn a_bpe_tokenizer_without_its_merges_does_not_build() {
    let settings = settings();
    let error = GraphTokenizer::new(&settings, 8, TokenizerTensors::default()).unwrap_err();
    assert!(
        matches!(error, GraphTokenizerError::Vocab(_) | GraphTokenizerError::Missing(_)),
        "{error}"
    );
}
