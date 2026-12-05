// Origin: 32dd35c1f815072c6ba32df390389d10e5f4073b480d1c4ade06143ba23b571d
//! The tests of the original's BERT pre-tokenizer (R6), translated: the words come out as the ids of a vocabulary
//! that holds each of them whole, through a normalizer that keeps case and accents, so that only the split shows.
//! The offsets of the original are not compared: this code gives ids.

use super::super::added::AddedTokens;
use super::super::max_length::Limits;
use super::super::normalize::BertNormalizer;
use super::super::stream::{Pipeline, Scratch, Tokenizer};
use super::super::vocab::{Vocab, build};
use super::super::wordpiece::WordPiece;

fn split(words: &[&str], text: &str, handle_chinese_chars: bool) -> Vec<u32> {
    let mut keys: Vec<(&[u8], u32)> =
        words.iter().enumerate().map(|(i, w)| (w.as_bytes(), i as u32 + 1)).collect();
    keys.push((b"[UNK]", 0));
    let vocab = build(&keys).unwrap();
    let normalizer = BertNormalizer {
        clean_text: true,
        handle_chinese_chars,
        strip_accents: false,
        lowercase: false,
    };
    let model = WordPiece {
        vocab: Vocab::from_bytes(&vocab).unwrap(),
        unk_id: 0,
        prefix: b"##",
        max_input_chars_per_word: 100,
    };
    let tokenizer = Tokenizer::new(
        Pipeline::WordPiece { normalizer, model },
        AddedTokens::new(&[]).unwrap(),
        Limits::NONE,
    )
    .unwrap();
    let mut ids = Vec::new();
    tokenizer.encode(text, &mut Scratch::new(), &mut ids);
    ids
}

/// The ids `split` gives the words, in order.
fn expected(words: &[&str], pieces: &[&str]) -> Vec<u32> {
    pieces.iter().map(|p| words.iter().position(|w| w == p).unwrap() as u32 + 1).collect()
}

#[test]
fn basic() {
    let words = ["Hey", "friend", "!", "How", "are", "you", "?"];
    assert_eq!(
        split(&words, "Hey friend!     How are you?!?", false),
        expected(&words, &["Hey", "friend", "!", "How", "are", "you", "?", "!", "?"])
    );
}

#[test]
fn chinese_chars() {
    let words = ["野", "口", "里", "佳", "Noguchi", "Rika"];
    assert_eq!(
        split(&words, "野口里佳 Noguchi Rika", true),
        expected(&words, &["野", "口", "里", "佳", "Noguchi", "Rika"])
    );
}
