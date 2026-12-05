//! Tests of the cut to the model's maximum length (026 T069): the cut in characters before tokenizing, the cap on
//! kept ids with the unknown token dropped first, the median the cut uses, and the counter of cut texts, alone and
//! through the tokenizer.

use super::*;
use crate::tokenizer::added::AddedTokens;
use crate::tokenizer::normalize::BertNormalizer;
use crate::tokenizer::stream::{Pipeline, Scratch, Tokenizer};
use crate::tokenizer::vocab::{Vocab, build};
use crate::tokenizer::wordpiece::WordPiece;

const UNK: u32 = 0;

fn capped(max: usize, chars_per_token: usize) -> Limits {
    Limits { max_tokens: Some(max), chars_per_token, drop_unk: true }
}

#[test]
fn no_cap_keeps_the_whole_text() {
    let text = "x".repeat(10_000);
    assert_eq!(Limits::NONE.char_cut(&text), (text.as_str(), false));
    assert_eq!(Limits::NONE.max_chars(), None);
}

#[test]
fn the_text_is_cut_to_tokens_times_characters_per_token() {
    let limits = capped(2, 3);
    assert_eq!(limits.max_chars(), Some(6));
    assert_eq!(limits.char_cut("abcdefgh"), ("abcdef", true));
    assert_eq!(limits.char_cut("abcdef"), ("abcdef", false));
    assert_eq!(limits.char_cut("abc"), ("abc", false));
    // Characters, not bytes.
    assert_eq!(limits.char_cut("ééééééé"), ("éééééé", true));
    assert_eq!(limits.char_cut("👍🏽👍🏽👍🏽👍🏽"), ("👍🏽👍🏽👍🏽", true));
    assert_eq!(limits.char_cut(""), ("", false));
}

#[test]
fn a_cap_without_characters_per_token_caps_the_ids_and_cuts_no_character() {
    // A tokenizer the reference runs without a cut in characters still has the model's longest input, which a query
    // longer than it does not pass.
    let limits = Limits { max_tokens: Some(2), chars_per_token: 0, drop_unk: false };
    assert_eq!(limits.max_chars(), None);
    let text = "x".repeat(100);
    assert_eq!(limits.char_cut(&text), (text.as_str(), false));
    let mut counter = Counter::new(limits, UNK);
    assert_eq!(counter.offer(5), Offer::Keep);
    assert_eq!(counter.offer(UNK), Offer::Keep);
    assert_eq!(counter.offer(6), Offer::Full);
    assert!(counter.is_full());
}

#[test]
fn the_cap_counts_the_unknown_token_before_it_is_dropped() {
    let mut counter = Counter::new(capped(3, 1), UNK);
    assert_eq!(counter.offer(UNK), Offer::Drop);
    assert_eq!(counter.offer(5), Offer::Keep);
    assert_eq!(counter.offer(6), Offer::Keep);
    assert!(!counter.is_full());
    // Three ids are within the cap, the unknown one among them: the fourth is past it, whatever it is.
    assert_eq!(counter.offer(UNK), Offer::Full);
    assert!(counter.is_full());
    assert_eq!(counter.offer(7), Offer::Full);
    assert_eq!(counter.kept(), 2);
}

#[test]
fn without_a_cap_every_id_is_kept_and_the_unknown_token_too() {
    let mut counter = Counter::new(Limits::NONE, UNK);
    for id in [UNK, 1, UNK, 2] {
        assert_eq!(counter.offer(id), Offer::Keep);
    }
    assert_eq!(counter.kept(), 4);
}

#[test]
fn the_median_is_the_length_in_characters_at_half_the_count() {
    let pieces = ["a", "bbb", "cc", "dddd"];
    assert_eq!(median_piece_chars(pieces.into_iter()), 3);
    // «é» and «▁» are one character each, of two and three bytes: the reference counts characters, which gives 7 and
    // not the 11 bytes of the multilingual Unigram vocabulary of the list.
    let pieces = ["a", "é", "▁c", "▁dd", "eee"];
    assert_eq!(median_piece_chars(pieces.into_iter()), 2);
    assert_eq!(median_piece_chars(std::iter::empty()), 1);
}

#[test]
fn the_counter_counts_cut_texts() {
    let mut counter = TruncatedTexts::default();
    counter.record(false);
    counter.record(true);
    counter.record(true);
    assert_eq!(counter.get(), 2);
}

fn tokenize(limits: Limits, text: &str) -> (Vec<u32>, bool) {
    let keys: [(&[u8], u32); 3] = [(b"[UNK]", UNK), (b"a", 1), (b"bb", 2)];
    let vocab = build(&keys).unwrap();
    let model = WordPiece {
        vocab: Vocab::from_bytes(&vocab).unwrap(),
        unk_id: UNK,
        prefix: b"##",
        max_input_chars_per_word: 100,
    };
    let tokenizer = Tokenizer::new(
        Pipeline::WordPiece { normalizer: BertNormalizer::BERT, model },
        AddedTokens::new(&[]).unwrap(),
        limits,
    )
    .unwrap();
    let mut ids = Vec::new();
    let summary = tokenizer.encode(text, &mut Scratch::new(), &mut ids);
    assert_eq!(summary.tokens, ids.len());
    (ids, summary.truncated)
}

#[test]
fn a_text_with_exactly_the_cap_is_not_cut() {
    assert_eq!(tokenize(capped(3, 10), "a a a"), (vec![1, 1, 1], false));
    assert_eq!(tokenize(capped(3, 10), "a a a a"), (vec![1, 1, 1], true));
    // An unknown word within the cap takes a place and is dropped after; one past the cap cuts the text.
    assert_eq!(tokenize(capped(3, 10), "x a a a"), (vec![1, 1], true));
    assert_eq!(tokenize(capped(3, 10), "x a a"), (vec![1, 1], false));
    assert_eq!(tokenize(capped(3, 10), "a a a x"), (vec![1, 1, 1], true));
}

#[test]
fn the_cut_in_characters_comes_before_the_tokens() {
    // Four characters per two tokens: «bb bb» keeps «bb b», whose last word is unknown and dropped.
    assert_eq!(tokenize(capped(2, 2), "bb bb"), (vec![2], true));
    // Without the cap the same text gives both words.
    assert_eq!(tokenize(Limits::NONE, "bb bb"), (vec![2, 2], false));
}
