//! Tests of the vocabulary (026 T066): every key with its id, WordPiece's longest prefix with its continuation
//! prefix, Unigram's prefixes, the vocabulary's checks and its bytes, against a naive map on generated vocabularies.

use std::collections::BTreeMap;

use super::*;

fn built(keys: &[&str]) -> Vec<u8> {
    let entries: Vec<(&[u8], u32)> =
        keys.iter().enumerate().map(|(i, k)| (k.as_bytes(), i as u32)).collect();
    build(&entries).unwrap()
}

fn id_of(keys: &[&str], key: &str) -> u32 {
    keys.iter().position(|k| *k == key).unwrap() as u32
}

#[test]
fn every_key_is_found_with_its_id_and_nothing_else() {
    let keys = ["[UNK]", "a", "ab", "abc", "b", "##b", "##bc", "é", "éa", "中文", "▁the"];
    let bytes = built(&keys);
    let vocab = Vocab::from_bytes(&bytes).unwrap();
    assert_eq!(vocab.len(), keys.len());
    assert!(!vocab.is_empty());
    for (i, k) in keys.iter().enumerate() {
        assert_eq!(vocab.get(k.as_bytes()), Some(i as u32), "{k}");
    }
    for absent in ["", "abcd", "##", "#", "c", "中", "▁", "▁th", "\u{0}a", "a\u{0}"] {
        assert_eq!(vocab.get(absent.as_bytes()), None, "{absent:?}");
    }
}

#[test]
fn wordpiece_takes_the_longest_prefix_with_its_continuation_prefix() {
    // The example of the WordPiece paper: «unaffable» is «un ##aff ##able».
    let keys = ["[UNK]", "un", "una", "##a", "##aff", "##affa", "##able", "##", "affable"];
    let bytes = built(&keys);
    let vocab = Vocab::from_bytes(&bytes).unwrap();
    let longest =
        |prefix: &str, text: &str| vocab.longest_prefix(prefix.as_bytes(), text.as_bytes());
    assert_eq!(longest("", "unaffable"), Some(Match { len: 3, id: id_of(&keys, "una") }));
    assert_eq!(longest("##", "affable"), Some(Match { len: 4, id: id_of(&keys, "##affa") }));
    assert_eq!(longest("##", "able"), Some(Match { len: 4, id: id_of(&keys, "##able") }));
    assert_eq!(longest("##", "ab"), Some(Match { len: 1, id: id_of(&keys, "##a") }));
    // The prefix alone is no match, though it is a key, and a prefix that leads nowhere finds nothing.
    assert_eq!(longest("##", "xyz"), None);
    assert_eq!(longest("@@", "able"), None);
    assert_eq!(longest("", ""), None);
    assert_eq!(longest("", "affable"), Some(Match { len: 7, id: id_of(&keys, "affable") }));
    // A match ends where a key ends, so on a character boundary of the text.
    let keys = ["é", "éé", "e"];
    let bytes = built(&keys);
    let vocab = Vocab::from_bytes(&bytes).unwrap();
    assert_eq!(vocab.longest_prefix(b"", "ééx".as_bytes()), Some(Match { len: 4, id: 1 }));
    assert_eq!(vocab.longest_prefix(b"", "éè".as_bytes()), Some(Match { len: 2, id: 0 }));
}

#[test]
fn unigram_enumerates_every_prefix_from_the_shortest() {
    let keys = ["▁", "▁a", "▁ab", "▁abc", "b", "▁b"];
    let bytes = built(&keys);
    let vocab = Vocab::from_bytes(&bytes).unwrap();
    let found: Vec<Match> = vocab.prefixes("▁abcd".as_bytes()).collect();
    let want = [("▁", 3), ("▁a", 4), ("▁ab", 5), ("▁abc", 6)]
        .map(|(k, len)| Match { len, id: id_of(&keys, k) });
    assert_eq!(found, want);
    assert_eq!(vocab.prefixes(b"").count(), 0);
    assert_eq!(vocab.prefixes(b"zzz").count(), 0);
    assert_eq!(vocab.prefixes(b"b").collect::<Vec<_>>(), [Match { len: 1, id: id_of(&keys, "b") }]);
}

#[test]
fn a_nul_byte_in_a_text_matches_nothing() {
    let keys = ["a", "ab"];
    let bytes = built(&keys);
    let vocab = Vocab::from_bytes(&bytes).unwrap();
    assert_eq!(vocab.get(b"a\0b"), None);
    assert_eq!(vocab.prefixes(b"a\0b").collect::<Vec<_>>(), [Match { len: 1, id: 0 }]);
    assert_eq!(vocab.longest_prefix(b"", b"\0ab"), None);
    assert_eq!(vocab.prefixes(b"\0ab").count(), 0);
}

#[test]
fn what_cannot_be_a_vocabulary_is_refused() {
    assert_eq!(build(&[(b"a", 0), (b"", 1)]), Err(VocabError::EmptyKey { index: 1 }));
    assert_eq!(build(&[(b"a\0", 0)]), Err(VocabError::NulInKey { index: 0 }));
    assert_eq!(
        build(&[(b"b", 0), (b"a", 1), (b"b", 2)]),
        Err(VocabError::DuplicateKey { index: 2 })
    );
    assert_eq!(build(&[(b"a", 1 << 31)]), Err(VocabError::IdTooLarge { index: 0 }));
    // The count is checked before any key, so one key repeated is enough. Natively only: Miri takes a minute to write
    // the million entries, and the check is a comparison of the length.
    if !cfg!(miri) {
        let entries: Vec<(&[u8], u32)> = vec![(b"k", 0); MAX_ENTRIES + 1];
        assert_eq!(build(&entries), Err(VocabError::TooManyEntries));
    }
    // The empty vocabulary is a vocabulary: it finds nothing.
    let bytes = build(&[]).unwrap();
    let vocab = Vocab::from_bytes(&bytes).unwrap();
    assert!(vocab.is_empty());
    assert_eq!(vocab.get(b"a"), None);
    assert_eq!(vocab.prefixes(b"a").count(), 0);
}

#[test]
fn bytes_that_are_not_a_vocabulary_are_refused() {
    let bytes = built(&["a", "b"]);
    let header = |magic: &[u8], format: u32, entries: u32, units: u32| {
        let mut out = magic.to_vec();
        for v in [format, entries, units] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    };
    assert_eq!(Vocab::from_bytes(&bytes[..10]).unwrap_err(), VocabError::Truncated);
    let mut wrong = bytes.clone();
    wrong[0] = b'X';
    assert_eq!(Vocab::from_bytes(&wrong).unwrap_err(), VocabError::BadMagic);
    let units = (bytes.len() - HEADER) / 4;
    let mut wrong = header(&MAGIC, FORMAT + 1, 2, units as u32);
    wrong.extend_from_slice(&bytes[HEADER..]);
    assert_eq!(Vocab::from_bytes(&wrong).unwrap_err(), VocabError::UnknownFormat(FORMAT + 1));
    let mut wrong = header(&MAGIC, FORMAT, 2, units as u32 + 1);
    wrong.extend_from_slice(&bytes[HEADER..]);
    assert_eq!(Vocab::from_bytes(&wrong).unwrap_err(), VocabError::BadLength);
    let mut wrong = header(&MAGIC, FORMAT, 2, 255);
    wrong.extend_from_slice(&[0; 255 * 4]);
    assert_eq!(Vocab::from_bytes(&wrong).unwrap_err(), VocabError::BadLength);
    // Trailing bytes are not part of the vocabulary: a model file holds other sections after it, so the length is
    // the header's.
    let mut longer = bytes.clone();
    longer.extend_from_slice(b"rest");
    let vocab = Vocab::from_bytes(&longer).unwrap();
    assert_eq!(vocab.get(b"b"), Some(1));
    assert_eq!(vocab.byte_len(), bytes.len());
}

#[test]
fn damaged_units_answer_without_panicking() {
    let keys: Vec<String> = (0..DAMAGED_KEYS).map(|i| format!("w{i}x")).collect();
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    let bytes = built(&refs);
    let mut rng = Lcg(7);
    for _ in 0..DAMAGED_ROUNDS {
        let mut damaged = bytes.clone();
        for _ in 0..16 {
            let at = HEADER + rng.below(damaged.len() - HEADER);
            damaged[at] = rng.next() as u8;
        }
        let vocab = Vocab::from_bytes(&damaged).unwrap();
        for k in refs.iter().take(50) {
            let _ = vocab.get(k.as_bytes());
            let _ = vocab.longest_prefix(b"w", k.as_bytes());
            let _ = vocab.prefixes(k.as_bytes()).count();
        }
    }
}

/// A linear congruential generator: the same texts on every run.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 =
            self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// A key of one to `max` characters from a small alphabet of one-, two-, three- and four-byte characters, so that
/// keys share prefixes the way the pieces of a real vocabulary do.
fn key(rng: &mut Lcg, max: usize) -> String {
    const ALPHABET: [char; 12] = ['a', 'b', 'e', 'n', 's', '#', '▁', 'é', 'ñ', '中', '文', '😀'];
    let len = 1 + rng.below(max);
    (0..len).map(|_| ALPHABET[rng.below(ALPHABET.len())]).collect()
}

// Sizes of the generated cases; smaller under Miri, which interprets every byte (the vocabulary has no unsafe code:
// Miri is in the gates for the static model's kernels).
/// Generated vocabularies, their largest size and the texts queried in each.
const ROUNDS: u32 = if cfg!(miri) { 1 } else { 20 };
const MAX_SIZE: usize = if cfg!(miri) { 100 } else { 3_000 };
const QUERIES: usize = if cfg!(miri) { 20 } else { 500 };
/// Pieces of the largest vocabulary of the list, and under Miri a vocabulary of six blocks: 136 keys of this seed fill
/// their last block within the 10 % the test allows, which fewer keys, spread over fewer blocks, do not.
const LARGE: usize = if cfg!(miri) { 136 } else { 500_000 };
/// Keys of the vocabulary that is damaged, and the damaged copies queried.
const DAMAGED_KEYS: usize = if cfg!(miri) { 200 } else { 2_000 };
const DAMAGED_ROUNDS: usize = if cfg!(miri) { 4 } else { 200 };

#[test]
fn queries_agree_with_a_naive_map_on_generated_vocabularies() {
    let mut rng = Lcg(42);
    for round in 0..ROUNDS {
        let mut map = BTreeMap::new();
        let size = 1 + rng.below(MAX_SIZE);
        while map.len() < size {
            let k = key(&mut rng, 8);
            let id = map.len() as u32 * 3 + round;
            map.entry(k).or_insert(id);
        }
        let entries: Vec<(&[u8], u32)> = map.iter().map(|(k, v)| (k.as_bytes(), *v)).collect();
        let bytes = build(&entries).unwrap();
        let vocab = Vocab::from_bytes(&bytes).unwrap();
        for (k, v) in &map {
            assert_eq!(vocab.get(k.as_bytes()), Some(*v));
        }
        for _ in 0..QUERIES {
            let text = key(&mut rng, 12);
            let t = text.as_bytes();
            let naive: Vec<Match> = (1..=t.len())
                .filter_map(|len| {
                    map.get(&String::from_utf8(t[..len].to_vec()).ok()?)
                        .map(|&id| Match { len, id })
                })
                .collect();
            assert_eq!(vocab.prefixes(t).collect::<Vec<_>>(), naive, "{text}");
            assert_eq!(vocab.get(t), map.get(&text).copied(), "{text}");
            let continued: Option<Match> = (1..=t.len()).rev().find_map(|len| {
                let piece = format!("##{}", std::str::from_utf8(&t[..len]).ok()?);
                map.get(&piece).map(|&id| Match { len, id })
            });
            assert_eq!(vocab.longest_prefix(b"##", t), continued, "{text}");
        }
    }
}

#[test]
fn a_vocabulary_of_half_a_million_pieces_stays_compact() {
    // The size of the largest vocabulary of the list (500,353 pieces, R2): every piece found, and the units close to
    // the trie's nodes, one unit of four bytes per node and per piece.
    let mut rng = Lcg(2026);
    let mut map = BTreeMap::new();
    while map.len() < LARGE {
        let k = key(&mut rng, 12);
        let id = map.len() as u32;
        map.entry(k).or_insert(id);
    }
    let entries: Vec<(&[u8], u32)> = map.iter().map(|(k, v)| (k.as_bytes(), *v)).collect();
    let bytes = build(&entries).unwrap();
    let vocab = Vocab::from_bytes(&bytes).unwrap();
    let mut nodes = std::collections::BTreeSet::new();
    for (k, v) in &map {
        assert_eq!(vocab.get(k.as_bytes()), Some(*v));
        for end in 1..=k.len() {
            nodes.insert(&k.as_bytes()[..end]);
        }
    }
    let needed = nodes.len() + map.len() + 1;
    let units = (bytes.len() - HEADER) / 4;
    assert!(units * 100 <= needed * 110, "{units} units for {needed} nodes and pieces");
}
