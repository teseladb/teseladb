//! The merges by priority, the byte-level alphabet and the whole word taken as a piece.

use super::*;
use crate::tokenizer::vocab::build;

const PIECES: [(&str, u32); 7] =
    [("a", 0), ("b", 1), ("c", 2), ("ab", 3), ("abc", 4), ("bc", 5), ("ca", 6)];

fn vocabulary() -> Vec<u8> {
    let entries: Vec<(&[u8], u32)> = PIECES.iter().map(|(p, i)| (p.as_bytes(), *i)).collect();
    build(&entries).unwrap()
}

fn merges() -> Merges {
    Merges::from_bytes(&Merges::encode(&[[0, 1, 3], [3, 2, 4], [1, 2, 5]]), PIECES.len()).unwrap()
}

fn ids(word: &str, ignore_merges: bool) -> Vec<u32> {
    let bytes = vocabulary();
    let merges = merges();
    let bpe = Bpe {
        vocab: Vocab::from_bytes(&bytes).unwrap(),
        merges: &merges,
        byte_level: false,
        ignore_merges,
    };
    let mut out = Vec::new();
    bpe.tokenize_word(word, &mut BpeScratch::default(), &mut |id| out.push(id));
    out
}

#[test]
fn merges_the_pair_of_highest_priority_first() {
    assert_eq!(ids("abc", false), [4]);
    assert_eq!(ids("bcab", false), [5, 3]);
    assert_eq!(ids("cab", false), [2, 3]);
}

#[test]
fn drops_a_character_the_vocabulary_does_not_have() {
    assert_eq!(ids("axb", false), [3]);
}

#[test]
fn a_word_that_is_a_piece_skips_the_merges_when_asked() {
    assert_eq!(ids("ca", false), [2, 0]);
    assert_eq!(ids("ca", true), [6]);
}

#[test]
fn the_byte_level_alphabet() {
    assert_eq!(byte_char(b'a'), 'a');
    assert_eq!(byte_char(b' '), '\u{120}');
    assert_eq!(byte_char(0), '\u{100}');
    assert_eq!(byte_char(0x7F), '\u{121}');
    assert_eq!(byte_char(0xA0), '\u{142}');
    assert_eq!(byte_char(0xAD), '\u{143}');
    assert_eq!(byte_char(0xFF), '\u{FF}');
    let all: std::collections::HashSet<char> = (0..=255u8).map(byte_char).collect();
    assert_eq!(all.len(), 256);
}

#[test]
fn refuses_merges_that_are_not_a_list_of_the_vocabulary() {
    let bytes = Merges::encode(&[[0, 1, 3]]);
    assert_eq!(Merges::from_bytes(&bytes[..bytes.len() - 1], 7), Err(MergesError::Length));
    assert_eq!(Merges::from_bytes(&bytes, 3), Err(MergesError::PieceOutOfRange(3)));
    let twice = Merges::encode(&[[0, 1, 3], [0, 1, 4]]);
    assert_eq!(Merges::from_bytes(&twice, 7), Err(MergesError::Repeated(0, 1)));
}

#[test]
fn the_merges_count_what_they_hold() {
    let none = Merges::from_bytes(&Merges::encode(&[]), 7).unwrap();
    assert!(none.is_empty());
    assert_eq!(none.len(), 0);
    let three = merges();
    assert!(!three.is_empty());
    assert_eq!(three.len(), 3);
}

#[test]
fn the_scratch_counts_the_memory_it_keeps() {
    let mut scratch = BpeScratch::default();
    assert_eq!(scratch.bytes(), 0);
    scratch.text.reserve(64);
    scratch.symbols.reserve(2);
    let held = scratch.bytes();
    assert!(held >= 64 + 2 * std::mem::size_of::<Symbol>(), "{held}");
}
