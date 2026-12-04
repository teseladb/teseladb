// Origin: 87cd0a4767278aa6c1bdc2572ecf1e9869c015cff9b9ccce6a32dc2900b4a485
//! The Unigram tests of the original's model (R6), translated: its documented example, `test_encode` and
//! `test_encode2` with unknown characters fused, the setting the list's models use. The lattice tests check the
//! original's node numbering, which this code does not have, and the byte fallback is off in every model of the list.

use super::super::unigram::{Lattice, Scores, Unigram};
use super::super::vocab::{Vocab, build};
use super::scores_bytes;

struct Model {
    pieces: Vec<(&'static str, f64)>,
    vocab: Vec<u8>,
    scores: Vec<u8>,
}

fn model(pieces: &[(&'static str, f64)]) -> Model {
    let keys: Vec<(&[u8], u32)> =
        pieces.iter().enumerate().map(|(i, p)| (p.0.as_bytes(), i as u32)).collect();
    let scores: Vec<(u32, f64)> = pieces.iter().enumerate().map(|(i, p)| (i as u32, p.1)).collect();
    Model { pieces: pieces.to_vec(), vocab: build(&keys).unwrap(), scores: scores_bytes(&scores) }
}

impl Model {
    /// The ids of `text`, with `<unk>`, id 0, as the unknown token.
    fn encode(&self, text: &str) -> Vec<u32> {
        let vocab = Vocab::from_bytes(&self.vocab).unwrap();
        let unigram = Unigram::new(vocab, Scores::from_bytes(&self.scores).unwrap(), 0).unwrap();
        let mut lattice = Lattice::new();
        let mut ids = Vec::new();
        unigram.tokenize_word(text, 0.0, &mut lattice, &mut |id| ids.push(id));
        ids
    }

    /// The ids of the expected pieces; a piece that is not in the vocabulary is the fused unknown token.
    fn ids(&self, pieces: &[&str]) -> Vec<u32> {
        pieces
            .iter()
            .map(|p| self.pieces.iter().position(|q| q.0 == *p).unwrap_or(0) as u32)
            .collect()
    }
}

#[test]
fn documented_example() {
    let m = model(&[
        ("<unk>", 0.0),
        ("a", 0.0),
        ("b", 0.0),
        ("c", 0.0),
        ("d", 0.0),
        ("cd", 1.0),
        ("ab", 2.0),
        ("abc", 5.0),
        ("abcd", 10.0),
    ]);
    assert_eq!(m.encode("abcdacdxx"), m.ids(&["abcd", "a", "cd", "xx"]));
}

#[test]
fn test_encode() {
    let m = model(&[
        ("<unk>", 0.0),
        ("a", 0.0),
        ("b", 0.0),
        ("c", 0.0),
        ("d", 0.0),
        ("cd", 1.0),
        ("ab", 2.0),
        ("abc", 5.0),
        ("abcd", 10.0),
    ]);
    assert_eq!(m.encode("abcd"), m.ids(&["abcd"]));
}

#[test]
fn test_encode2() {
    let m = model(&[
        ("<unk>", 0.0),
        ("ab", 0.0),
        ("cd", -0.1),
        ("abc", -0.2),
        ("a", -0.3),
        ("b", -0.4),
        ("c", -0.5),
        ("ABC", -0.5),
        ("abcdabcd", 20.0),
        ("q", 20.5),
        ("r", 20.5),
        ("qr", -0.5),
    ]);
    assert_eq!(m.encode("abc"), m.ids(&["abc"]));
    assert_eq!(m.encode("AB"), m.ids(&["AB"]));
    assert_eq!(m.encode("AB").len(), 1, "unknown characters next to each other fuse");
    assert_eq!(m.encode("abcd"), m.ids(&["ab", "cd"]));
    assert_eq!(m.encode("abcc"), m.ids(&["abc", "c"]));
    assert_eq!(m.encode("xabcabaabcdd"), m.ids(&["x", "abc", "ab", "a", "ab", "cd", "d"]));
    assert_eq!(m.encode("xyz東京"), m.ids(&["xyz東京"]));
    assert_eq!(m.encode("ABC"), m.ids(&["ABC"]));
    assert_eq!(m.encode("abABCcd"), m.ids(&["ab", "ABC", "cd"]));
    assert_eq!(m.encode("ababcdabcdcd"), m.ids(&["ab", "abcdabcd", "cd"]));
    assert_eq!(m.encode("abqrcd"), m.ids(&["ab", "q", "r", "cd"]));
}
