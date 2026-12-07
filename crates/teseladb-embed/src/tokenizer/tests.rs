//! Cases of the tokenizers of the level-1 models (026 T062, FR-019): normalization and the model's algorithm on
//! spaces and control characters, case and accents, punctuation, ideographs, combining sequences, emoji sequences, a
//! word longer than the cap, the unknown token, continuation prefixes and the empty text.
//!
//! Two kinds of case. The hand-written ones use a vocabulary of a few pieces and say what each rule does. The
//! reference ones come from `testdata/*.tdata`: fixed texts with the token ids, the normalized string and the cut
//! the reference library gives them for each of the four tokenizers of the level-1 list, each file pinned by its
//! SHA-256 below. A file carries only the part of the model's vocabulary (and of its precompiled charsmap) that its
//! texts reach, which gives the same ids as the whole: WordPiece and Unigram look up only pieces that are substrings
//! of the text, and the charsmap only keys that are prefixes of the text at a character.
//!
//! Layout of a `.tdata` file, little-endian, strings as a `u32` length and their UTF-8 bytes: `TTOK`, version 1, the
//! algorithm (0 WordPiece, 1 Unigram), the unknown token's id, the token cap (0 for none), the characters per token
//! of the cut before tokenizing, whether the unknown token is dropped; the added tokens (content, id); the pieces (id,
//! score as `f64`, piece); the charsmap entries (key, replacement); the cases (text, ids, normalized string, cut).
//!
//! The submodules translate the tests of the original's pieces (R6), each with the origin of the file it comes from.

mod bert_pretok_origin;
mod metaspace_origin;
mod precompiled_origin;
mod unigram_origin;

use std::collections::BTreeSet;
use std::sync::OnceLock;

use super::added::{AddedToken, AddedTokens};
use super::max_length::Limits;
use super::normalize::{BertNormalizer, Charsmap, MetaspaceNormalizer};
use super::stream::{Pipeline, Scratch, Summary, Tokenizer};
use super::unigram::{Scores, Unigram};
use super::vocab::{HEADER, Vocab, build};
use super::wordpiece::WordPiece;

/// The test data files with their SHA-256.
const DATA: [(&str, &[u8], &str); 4] = [
    (
        "unigram-capped",
        include_bytes!("testdata/unigram-capped.tdata"),
        "4a6051e86c642e7669d9e70d83135150d32f7edfac319f221f30e8fa453f60c6",
    ),
    (
        "wordpiece-capped",
        include_bytes!("testdata/wordpiece-capped.tdata"),
        "474695f9e58dd46c5595e5ba82f9a30064f55df91526d2b6d3f5c6f3d664b324",
    ),
    (
        "wordpiece-multilingual",
        include_bytes!("testdata/wordpiece-multilingual.tdata"),
        "2e82ba214d1d9ad8990f8d90203186815696dffc90fd3f0aea130581b77e0aa0",
    ),
    (
        "wordpiece-english",
        include_bytes!("testdata/wordpiece-english.tdata"),
        "362b673fa6f9a4b8657aeb404bbd7427c8d757bf4f3dda3addca5b33423970c4",
    ),
];

/// The longest reference text the tokenizing tests run under Miri.
const MIRI_TEXT_BYTES: usize = 64;
/// Under Miri, the tokenizing tests run one in this many of the short texts, about 250 bytes of each file.
const MIRI_CASE_STEP: usize = 4;

/// The WordPiece continuation prefix of the four BERT vocabularies of the list.
const CONTINUATION: &[u8] = b"##";
/// The longest word WordPiece takes, in characters, in the four BERT vocabularies of the list.
const MAX_WORD_CHARS: usize = 100;

/// One fixed text with what the reference gives it.
pub(crate) struct Case {
    pub text: String,
    pub ids: Vec<u32>,
    pub normalized: String,
    pub truncated: bool,
}

/// A test data file, read.
pub(crate) struct Data {
    pub unigram: bool,
    pub unk_id: u32,
    pub limits: Limits,
    pub added: Vec<(String, u32)>,
    /// The pieces of the vocabulary: bytes, id and score (0 in a WordPiece file). Natively every piece the file
    /// carries; under Miri those that [`read`] keeps.
    pub pieces: Vec<(Vec<u8>, u32, f64)>,
    /// The vocabulary, built from `pieces` by the first test that tokenizes: the tests that only read the cases or
    /// the charsmap do not pay for it, which under Miri takes seconds.
    vocab: OnceLock<Vec<u8>>,
    pub scores: Vec<u8>,
    /// The lowest score of the model, which the file's pieces carry (its piece is among them).
    pub min_score: f64,
    pub charsmap: Vec<u8>,
    pub cases: Vec<Case>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let out = &self.bytes[self.at..self.at + n];
        self.at += n;
        out
    }

    fn u32(&mut self) -> u32 {
        u32::from_le_bytes(self.take(4).try_into().unwrap())
    }

    fn f64(&mut self) -> f64 {
        f64::from_le_bytes(self.take(8).try_into().unwrap())
    }

    fn bytes(&mut self) -> &'a [u8] {
        let n = self.u32() as usize;
        self.take(n)
    }

    fn string(&mut self) -> String {
        String::from_utf8(self.bytes().to_vec()).unwrap()
    }
}

/// The charsmap blob of the original's format from (key, replacement) entries: the trie's size in bytes, its units
/// and the NUL-terminated replacements, which the units point into.
pub(crate) fn charsmap_blob(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut normalized = Vec::new();
    let mut keys = Vec::with_capacity(entries.len());
    for (key, replacement) in entries {
        keys.push((key.as_slice(), normalized.len() as u32));
        normalized.extend_from_slice(replacement);
        normalized.push(0);
    }
    let trie = build(&keys).unwrap();
    let units = &trie[HEADER..];
    let mut blob = Vec::with_capacity(4 + units.len() + normalized.len());
    blob.extend_from_slice(&(units.len() as u32).to_le_bytes());
    blob.extend_from_slice(units);
    blob.extend_from_slice(&normalized);
    blob
}

/// The scores of a Unigram vocabulary as the model file holds them, one `f64` per id.
pub(super) fn scores_bytes(scores: &[(u32, f64)]) -> Vec<u8> {
    let len = scores.iter().map(|s| s.0 as usize + 1).max().unwrap_or(0);
    let mut out = vec![0u8; len * 8];
    for &(id, score) in scores {
        out[id as usize * 8..id as usize * 8 + 8].copy_from_slice(&score.to_le_bytes());
    }
    out
}

/// The data file `name`, read once per test process: under Miri the reading takes seconds.
pub(crate) fn load(name: &str) -> &'static Data {
    static LOADED: [OnceLock<Data>; DATA.len()] = [const { OnceLock::new() }; DATA.len()];
    let index = DATA.iter().position(|d| d.0 == name).unwrap();
    LOADED[index].get_or_init(|| read(name, DATA[index].1))
}

fn read(name: &str, bytes: &[u8]) -> Data {
    let mut r = Reader { bytes, at: 0 };
    assert_eq!(r.take(4), b"TTOK");
    assert_eq!(r.u32(), 1);
    let unigram = r.u32() == 1;
    let unk_id = r.u32();
    let max_tokens = r.u32() as usize;
    let chars_per_token = r.u32() as usize;
    let drop_unk = r.u32() == 1;
    let limits =
        Limits { max_tokens: (max_tokens > 0).then_some(max_tokens), chars_per_token, drop_unk };
    let added = (0..r.u32()).map(|_| (r.string(), r.u32())).collect();
    let mut entries = Vec::new();
    let mut scores = Vec::new();
    for _ in 0..r.u32() {
        let id = r.u32();
        let score = r.f64();
        let piece = r.bytes().to_vec();
        scores.push((id, score));
        entries.push((piece, id, score));
    }
    let charsmap: Vec<(Vec<u8>, Vec<u8>)> =
        (0..r.u32()).map(|_| (r.bytes().to_vec(), r.bytes().to_vec())).collect();
    let charsmap = if charsmap.is_empty() { Vec::new() } else { charsmap_blob(&charsmap) };
    let cases: Vec<Case> = (0..r.u32())
        .map(|_| {
            let text = r.string();
            let ids = (0..r.u32()).map(|_| r.u32()).collect();
            let normalized = r.string();
            let truncated = r.u32() == 1;
            Case { text, ids, normalized, truncated }
        })
        .collect();
    assert_eq!(r.at, bytes.len(), "{name}: bytes left over");
    // Under Miri, where building the trie takes seconds per hundred pieces, the vocabulary holds the unknown token and
    // the pieces the reference gives the file's texts, plus a piece of the lowest score, so that a table built from
    // the kept pieces (the model-file tests) has the same lowest score. Their answers do not change: WordPiece takes
    // at each step the longest piece that matches, which is one of those, and Unigram's best cut is made of them.
    let given: BTreeSet<u32> = cases.iter().flat_map(|c| c.ids.iter().copied()).collect();
    let min_score = scores.iter().map(|s| s.1).fold(f64::INFINITY, f64::min);
    let lowest = entries.iter().find(|e| e.2 == min_score).map(|e| e.1);
    let pieces = entries
        .into_iter()
        .filter(|(_, id, _)| {
            !cfg!(miri) || *id == unk_id || given.contains(id) || Some(*id) == lowest
        })
        .collect();
    let scores = scores_bytes(&scores);
    let vocab = OnceLock::new();
    Data { unigram, unk_id, limits, added, pieces, vocab, scores, min_score, charsmap, cases }
}

impl Data {
    pub(crate) fn added_tokens(&self) -> Vec<AddedToken<'_>> {
        self.added.iter().map(|(content, id)| AddedToken { content, id: *id }).collect()
    }

    pub(super) fn charsmap(&self) -> Charsmap<'_> {
        Charsmap::from_bytes(&self.charsmap).unwrap()
    }

    pub(crate) fn tokenizer<'d>(&'d self, added: &'d [AddedToken<'d>]) -> Tokenizer<'d> {
        let bytes = self.vocab.get_or_init(|| {
            let keys: Vec<(&[u8], u32)> =
                self.pieces.iter().map(|(p, id, _)| (p.as_slice(), *id)).collect();
            build(&keys).unwrap()
        });
        let vocab = Vocab::from_bytes(bytes).unwrap();
        let pipeline = if self.unigram {
            Pipeline::Unigram {
                normalizer: MetaspaceNormalizer {
                    charsmap: Some(self.charsmap()),
                    spaced_ascii: MetaspaceNormalizer::ASCII_PUNCTUATION,
                    collapse_whitespace: true,
                },
                // The scores past the file's pieces are zeros, so the lowest is the one the pieces carry; reading
                // it here spares Miri a scan of half a million scores per tokenizer.
                model: Unigram::with_min_score(
                    vocab,
                    Scores::from_bytes(&self.scores).unwrap(),
                    self.unk_id,
                    self.min_score,
                )
                .unwrap(),
            }
        } else {
            Pipeline::WordPiece {
                normalizer: BertNormalizer::BERT,
                model: WordPiece {
                    vocab,
                    unk_id: self.unk_id,
                    prefix: CONTINUATION,
                    max_input_chars_per_word: MAX_WORD_CHARS,
                },
            }
        };
        Tokenizer::new(pipeline, AddedTokens::new(added).unwrap(), self.limits).unwrap()
    }

    /// The cases the tokenizing tests run: all of them, and under Miri, which interprets every byte, one in
    /// [`MIRI_CASE_STEP`] of those of at most [`MIRI_TEXT_BYTES`] bytes. The tokenizer has no unsafe code; Miri is in
    /// the gates for the kernels.
    pub(crate) fn run_cases(&self) -> impl Iterator<Item = &Case> {
        self.cases
            .iter()
            .filter(|c| !cfg!(miri) || c.text.len() <= MIRI_TEXT_BYTES)
            .step_by(if cfg!(miri) { MIRI_CASE_STEP } else { 1 })
    }

    fn case(&self, text: &str) -> &Case {
        self.cases.iter().find(|c| c.text == text).unwrap()
    }
}

fn encode(tokenizer: &Tokenizer<'_>, text: &str) -> (Vec<u32>, Summary) {
    let mut scratch = Scratch::new();
    let mut ids = Vec::new();
    let summary = tokenizer.encode(text, &mut scratch, &mut ids);
    (ids, summary)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn the_data_files_are_the_pinned_ones() {
    // Under Miri, where a SHA-256 takes seconds per ten kilobytes, the first file; natively all four.
    for (name, bytes, digest) in DATA.into_iter().take(if cfg!(miri) { 1 } else { DATA.len() }) {
        assert_eq!(hex(&teseladb_hash::sha256(bytes)), digest, "{name}");
    }
}

/// Every text of a data file gives the reference's ids and the reference's cut, and the normalizer the reference's
/// string.
fn matches_the_reference(name: &str) {
    let data = load(name);
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&added);
    for case in data.run_cases() {
        let (ids, summary) = encode(&tokenizer, &case.text);
        assert_eq!(ids, case.ids, "{name}: ids of {:?}", case.text);
        assert_eq!(summary.tokens, ids.len(), "{name}: count of {:?}", case.text);
        assert_eq!(summary.truncated, case.truncated, "{name}: cut of {:?}", case.text);
        let mut normalized = String::new();
        match tokenizer.pipeline() {
            Pipeline::WordPiece { normalizer, .. } => {
                normalizer.normalize_str(&case.text, &mut normalized)
            }
            Pipeline::Unigram { normalizer, .. } => {
                normalizer.normalize_str(&case.text, &mut normalized)
            }
        }
        assert_eq!(normalized, case.normalized, "{name}: normalized {:?}", case.text);
    }
}

#[test]
fn unigram_with_charsmap_gives_the_reference_ids() {
    matches_the_reference("unigram-capped");
}

#[test]
fn wordpiece_capped_gives_the_reference_ids() {
    matches_the_reference("wordpiece-capped");
}

#[test]
fn wordpiece_multilingual_gives_the_reference_ids() {
    matches_the_reference("wordpiece-multilingual");
}

#[test]
fn wordpiece_english_gives_the_reference_ids() {
    matches_the_reference("wordpiece-english");
}

#[test]
fn the_reference_cases_cover_the_list_of_the_task() {
    // The texts of T062's list are among the fixed texts of every file, with the reference's answer.
    for (name, _, _) in DATA {
        let data = load(name);
        for text in [
            "",
            " \t\n ",
            "control\u{0}chars\u{7}here\u{200b}zero\u{200d}width\u{feff}bom\u{fffd}repl\u{ad}soft",
            "MiXeD CaSe \u{c0}\u{c9}\u{ce}\u{d5}\u{dc} \u{f1} \u{c7} \u{df} \u{130}stanbul \u{3a3}\u{38a}\u{3a3}\u{3a5}\u{3a6}\u{39f}\u{3a3}",
            "e\u{304}\u{304}\u{304}o a\u{301}\u{328} a\u{328}\u{301} q\u{307}\u{323} q\u{323}\u{307} x\u{301}\u{0}\u{300}",
            "\u{1f44d}\u{1f3fd} \u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}\u{200d}\u{1f466} \u{1f1ea}\u{1f1f8}\u{1f1eb}\u{1f1f7} \u{2764}\u{fe0f} \u{1f3f3}\u{fe0f}\u{200d}\u{1f308} #\u{fe0f}\u{20e3} \u{270c}\u{1f3ff}",
            "unaffable tokenization unbelievably playing reconstructed",
        ] {
            data.case(text);
        }
        assert!(data.cases.iter().any(|c| c.text.chars().count() > 100 && !c.text.contains(' ')));
    }
}

#[test]
fn the_capped_models_drop_the_unknown_token_and_the_others_keep_it() {
    let snow = "\u{2603} \u{1f9ea} \u{210c} snow";
    let capped = load("wordpiece-capped");
    assert!(!capped.case(snow).ids.contains(&capped.unk_id));
    let english = load("wordpiece-english");
    assert!(english.case(snow).ids.contains(&english.unk_id));
}

#[test]
fn the_capped_models_cut_long_texts_and_say_so() {
    let data = load("wordpiece-capped");
    let long = "hello ".repeat(600);
    assert_eq!(data.case(&long).ids.len(), 512);
    assert!(data.case(&long).truncated);
    assert!(!data.case("Hello world!").truncated);
}

#[test]
fn the_capped_models_cap_the_ids_before_dropping_the_unknown_token() {
    // Six hundred unknown words fill the cap of 512 before the ten known ones come; 511 known words and one unknown
    // fill it before the last two.
    let data = load("wordpiece-capped");
    let unknown_first = format!("{}{}", "\u{2603} ".repeat(600), "hello ".repeat(10));
    assert_eq!(data.case(&unknown_first).ids, Vec::<u32>::new());
    assert!(data.case(&unknown_first).truncated);
    let unknown_last = format!("{}\u{2603} hi there", "hello ".repeat(511));
    assert_eq!(data.case(&unknown_last).ids.len(), 511);
}

// Hand-written WordPiece cases.

const PIECES: [&str; 16] = [
    "[UNK]", "un", "##aff", "##able", "hello", "!", "world", "中", "文", "a", "##a", "naive",
    "cafe", "##s", "?", "[MASK]",
];

fn id(piece: &str) -> u32 {
    PIECES.iter().position(|p| *p == piece).unwrap() as u32
}

fn ids(pieces: &[&str]) -> Vec<u32> {
    pieces.iter().map(|p| id(p)).collect()
}

fn hand_vocab() -> Vec<u8> {
    let keys: Vec<(&[u8], u32)> =
        PIECES.iter().enumerate().map(|(i, p)| (p.as_bytes(), i as u32)).collect();
    build(&keys).unwrap()
}

fn hand_tokenizer<'a>(
    vocab: &'a [u8],
    added: &'a [AddedToken<'a>],
    limits: Limits,
) -> Tokenizer<'a> {
    capped_hand_tokenizer(vocab, added, limits, MAX_WORD_CHARS)
}

/// The hand-written tokenizer with words of at most `max_word_chars` characters.
fn capped_hand_tokenizer<'a>(
    vocab: &'a [u8],
    added: &'a [AddedToken<'a>],
    limits: Limits,
    max_word_chars: usize,
) -> Tokenizer<'a> {
    let model = WordPiece {
        vocab: Vocab::from_bytes(vocab).unwrap(),
        unk_id: id("[UNK]"),
        prefix: CONTINUATION,
        max_input_chars_per_word: max_word_chars,
    };
    let pipeline = Pipeline::WordPiece { normalizer: BertNormalizer::BERT, model };
    Tokenizer::new(pipeline, AddedTokens::new(added).unwrap(), limits).unwrap()
}

fn hand(text: &str) -> Vec<u32> {
    hand_capped(text, MAX_WORD_CHARS)
}

fn hand_capped(text: &str, max_word_chars: usize) -> Vec<u32> {
    let vocab = hand_vocab();
    let added = [AddedToken { content: "[MASK]", id: id("[MASK]") }];
    encode(&capped_hand_tokenizer(&vocab, &added, Limits::NONE, max_word_chars), text).0
}

#[test]
fn empty_and_blank_texts_give_no_tokens() {
    for text in ["", " ", "\t\n\r ", "\u{0}\u{200b}\u{feff}", "\u{3000}\u{a0}"] {
        assert_eq!(hand(text), Vec::<u32>::new(), "{text:?}");
    }
}

#[test]
fn control_characters_are_dropped_and_spaces_split() {
    assert_eq!(hand("un\u{0}aff\u{200b}able"), ids(&["un", "##aff", "##able"]));
    assert_eq!(hand("hello\tworld\nhello\u{a0}world"), ids(&["hello", "world", "hello", "world"]));
    assert_eq!(hand("hello\u{fffd}world"), ids(&["[UNK]"]));
}

#[test]
fn case_and_accents_follow_the_model() {
    assert_eq!(hand("HELLO Hello"), ids(&["hello", "hello"]));
    assert_eq!(hand("Na\u{ef}ve CAF\u{c9}"), ids(&["naive", "cafe"]));
    // The accent as a combining character goes too, after the decomposition.
    assert_eq!(hand("cafe\u{301}"), ids(&["cafe"]));
    let mut out = String::new();
    BertNormalizer::BERT.normalize_str("\u{c9}t\u{c9} \u{130}", &mut out);
    assert_eq!(out, "ete i");
    let keep = BertNormalizer { strip_accents: false, ..BertNormalizer::BERT };
    out.clear();
    keep.normalize_str("\u{c9}t\u{c9}", &mut out);
    assert_eq!(out, "\u{e9}t\u{e9}");
}

#[test]
fn punctuation_is_a_word_of_its_own() {
    assert_eq!(hand("hello!world?"), ids(&["hello", "!", "world", "?"]));
    assert_eq!(hand("!!"), ids(&["!", "!"]));
}

#[test]
fn ideographs_are_words_of_their_own() {
    assert_eq!(hand("中文"), ids(&["中", "文"]));
    assert_eq!(hand("hello中world"), ids(&["hello", "中", "world"]));
    let mut out = String::new();
    BertNormalizer::BERT.normalize_str("a中b", &mut out);
    assert_eq!(out, "a 中 b");
}

#[test]
fn combining_marks_are_ordered_before_the_accents_go() {
    // Two spacing marks of classes 226 and 216 take canonical order; a mark of class 0 between them stops it.
    let mut out = String::new();
    BertNormalizer::BERT.normalize_str("a\u{1d16d}\u{1d165}", &mut out);
    assert_eq!(out, "a\u{1d165}\u{1d16d}");
    out.clear();
    BertNormalizer::BERT.normalize_str("a\u{1d16d}\u{34f}\u{1d165}", &mut out);
    assert_eq!(out, "a\u{1d16d}\u{1d165}");
    out.clear();
    BertNormalizer::BERT.normalize_str("e\u{304}\u{304}\u{304}o", &mut out);
    assert_eq!(out, "eo");
}

#[test]
fn an_emoji_sequence_is_one_word() {
    // Neither the modifier nor the joiner is punctuation or space: the sequence is one word, unknown here.
    assert_eq!(hand("\u{1f44d}\u{1f3fd}"), ids(&["[UNK]"]));
    assert_eq!(hand("hello\u{1f468}\u{200d}\u{1f469}"), ids(&["[UNK]"]));
}

#[test]
fn a_word_longer_than_the_cap_is_one_unknown_token() {
    // The cap of the four models of the list natively; under Miri, where a word at the cap costs a lookup per
    // prefix of each of its positions, a cap of a dozen characters.
    let cap = if cfg!(miri) { 12 } else { MAX_WORD_CHARS };
    let at_cap = "a".repeat(cap);
    let mut expected = ids(&["a"]);
    expected.extend(std::iter::repeat_n(id("##a"), cap - 1));
    assert_eq!(hand_capped(&at_cap, cap), expected);
    assert_eq!(hand_capped(&"a".repeat(cap + 1), cap), ids(&["[UNK]"]));
    assert_eq!(
        hand_capped(&format!("{} hello", "a".repeat(if cfg!(miri) { 3 * cap } else { 5000 })), cap),
        ids(&["[UNK]", "hello"])
    );
}

#[test]
fn an_unknown_piece_makes_the_whole_word_unknown() {
    assert_eq!(hand("unaffablex"), ids(&["[UNK]"]));
    assert_eq!(hand("xyz hello"), ids(&["[UNK]", "hello"]));
    let vocab = hand_vocab();
    let dropping = Limits { drop_unk: true, ..Limits::NONE };
    let tokenizer = hand_tokenizer(&vocab, &[], dropping);
    assert_eq!(encode(&tokenizer, "xyz hello").0, ids(&["hello"]));
}

#[test]
fn continuation_pieces_carry_the_prefix() {
    assert_eq!(hand("unaffable"), ids(&["un", "##aff", "##able"]));
    assert_eq!(hand("cafes"), ids(&["cafe", "##s"]));
    // A continuation piece never starts a word.
    assert_eq!(hand("s"), ids(&["[UNK]"]));
}

#[test]
fn an_added_token_is_found_in_the_raw_text_and_cuts_the_word() {
    assert_eq!(hand("hello[MASK]world"), ids(&["hello", "[MASK]", "world"]));
    assert_eq!(hand("un[MASK]affable"), ids(&["un", "[MASK]", "[UNK]"]));
    // Lowercase or split, it is text.
    assert_eq!(hand("[mask]"), ids(&["[UNK]", "[UNK]", "[UNK]"]));
}

/// 026 FR-017, FR-019: a node announces every tokenizer it runs, BPE of the graph models with the two of the static
/// models, so an index that pins a graph model with BPE finds it on every node of the binary.
#[test]
fn the_tokenizers_announced_are_wordpiece_unigram_and_bpe() {
    use crate::weights::descriptor::TokenizerKind;
    assert_eq!(
        super::IMPLEMENTED,
        [
            (TokenizerKind::WordPiece, super::WORDPIECE_VERSION),
            (TokenizerKind::Unigram, super::UNIGRAM_VERSION),
            (TokenizerKind::Bpe, super::BPE_VERSION),
        ]
    );
}

#[test]
fn the_scores_hold_one_per_piece_up_to_the_highest_id() {
    let bytes = scores_bytes(&[(0, 0.0), (3, -1.5)]);
    assert_eq!(Scores::from_bytes(&bytes).unwrap().len(), 4);
}

#[test]
fn a_unigram_model_needs_whole_scores_and_one_for_its_unknown_token() {
    use super::unigram::UnigramError;
    let vocab_bytes = build(&[(b"a", 0), (b"b", 1)]).unwrap();
    let vocab = Vocab::from_bytes(&vocab_bytes).unwrap();
    assert!(matches!(Scores::from_bytes(&[0u8; 7]), Err(UnigramError::BadScores)));
    let none = Scores::from_bytes(&[]).unwrap();
    assert!(matches!(Unigram::new(vocab, none, 0), Err(UnigramError::Empty)));
    let bytes = scores_bytes(&[(0, -1.0), (1, -2.0)]);
    let two = Scores::from_bytes(&bytes).unwrap();
    assert!(matches!(Unigram::new(vocab, two, 2), Err(UnigramError::UnkOutOfRange)));
    assert!(Unigram::new(vocab, two, 1).is_ok());
}

#[test]
fn a_vocabulary_whose_units_are_not_whole_blocks_is_refused() {
    use super::vocab::VocabError;
    let bytes = build(&[(b"a", 0), (b"b", 1)]).unwrap();
    assert!(Vocab::from_bytes(&bytes).is_ok());
    let with_units = |units: u32| {
        let mut b = bytes.clone();
        b[12..16].copy_from_slice(&units.to_le_bytes());
        b
    };
    for units in [0, 3] {
        assert!(
            matches!(Vocab::from_bytes(&with_units(units)), Err(VocabError::BadLength)),
            "{units}"
        );
    }
    // More units than the bytes hold.
    let held = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
    let more = with_units(held * 2);
    assert!(matches!(Vocab::from_bytes(&more), Err(VocabError::BadLength)));
    assert!(bytes.len() > HEADER);
}

#[test]
fn an_added_token_without_text_is_refused_with_its_index() {
    use super::added::AddedTokenError;
    let tokens = [AddedToken { content: "[CLS]", id: 1 }, AddedToken { content: "", id: 2 }];
    assert!(matches!(AddedTokens::new(&tokens), Err(AddedTokenError::Empty { index: 1 })));
}
