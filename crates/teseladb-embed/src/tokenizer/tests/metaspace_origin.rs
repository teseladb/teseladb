// Origin: 0048101657d3d0ab8d6280be30c4ac72d0ee1f00eb2a4ddad9ae45c6f424735b
//! The tests of the original's Metaspace pre-tokenizer (R6), translated for the prepending scheme `always` with the
//! text cut before each «▁», which is how this code runs Unigram: the pieces come out as the ids of a vocabulary that
//! holds each of them, with no charsmap, no spacing of punctuation and no folding of spaces. The tests of the schemes
//! `first` and `never`, of the serialization and of the decoder check settings no model of the list uses.

use super::super::added::AddedTokens;
use super::super::max_length::Limits;
use super::super::normalize::MetaspaceNormalizer;
use super::super::stream::{Pipeline, Scratch, Tokenizer};
use super::super::unigram::{Scores, Unigram};
use super::super::vocab::{Vocab, build};
use super::scores_bytes;

/// The ids of `text` with a vocabulary of `pieces` (ids from 1, all with score 0) and `[UNK]` as 0.
fn pieces_of(pieces: &[&str], text: &str) -> Vec<u32> {
    let mut keys: Vec<(&[u8], u32)> =
        pieces.iter().enumerate().map(|(i, p)| (p.as_bytes(), i as u32 + 1)).collect();
    keys.push((b"[UNK]", 0));
    let vocab = build(&keys).unwrap();
    let scores = scores_bytes(&keys.iter().map(|k| (k.1, 0.0)).collect::<Vec<_>>());
    let normalizer =
        MetaspaceNormalizer { charsmap: None, spaced_ascii: 0, collapse_whitespace: false };
    let model =
        Unigram::new(Vocab::from_bytes(&vocab).unwrap(), Scores::from_bytes(&scores).unwrap(), 0)
            .unwrap();
    let limits = Limits { max_tokens: Some(512), chars_per_token: 8, drop_unk: false };
    let tokenizer = Tokenizer::new(
        Pipeline::Unigram { normalizer, model },
        AddedTokens::new(&[]).unwrap(),
        limits,
    )
    .unwrap();
    let mut ids = Vec::new();
    tokenizer.encode(text, &mut Scratch::new(), &mut ids);
    ids
}

fn expected(pieces: &[&str], out: &[&str]) -> Vec<u32> {
    out.iter().map(|o| pieces.iter().position(|p| p == o).unwrap() as u32 + 1).collect()
}

#[test]
fn basic() {
    let pieces = ["▁Hey", "▁friend!"];
    assert_eq!(pieces_of(&pieces, "Hey friend!"), expected(&pieces, &["▁Hey", "▁friend!"]));
}

#[test]
fn multiple_spaces() {
    let pieces = ["▁Hey", "▁", "▁friend!"];
    assert_eq!(
        pieces_of(&pieces, "Hey   friend!"),
        expected(&pieces, &["▁Hey", "▁", "▁", "▁friend!"])
    );
}
