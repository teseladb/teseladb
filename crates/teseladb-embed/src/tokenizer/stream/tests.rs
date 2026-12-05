//! Tests of the stream (026 T068): the ids and the cut do not depend on where the steps cut the text (random budgets
//! from a fixed seed over every reference text, and one byte per step), between steps only the word in progress is
//! kept, and a steady stream reuses its memory.

use super::*;
use crate::tokenizer::added::AddedToken;
use crate::tokenizer::tests::load;
use crate::tokenizer::unigram::Scores;
use crate::tokenizer::vocab::{Vocab, build};

/// SplitMix64, for budgets that are random but the same on every run.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> usize {
        (self.next() % n) as usize
    }
}

/// The ids and summary of `text` read in steps whose budgets `budget` picks.
fn stepped(
    tokenizer: &Tokenizer<'_>,
    text: &str,
    scratch: &mut Scratch,
    mut budget: impl FnMut() -> usize,
) -> (Vec<u32>, Summary) {
    let mut ids = Vec::new();
    let mut stream = tokenizer.stream(text, scratch);
    loop {
        if let Progress::Done(summary) = stream.step(tokenizer, budget(), &mut |id| ids.push(id)) {
            return (ids, summary);
        }
    }
}

const FILES: [&str; 4] =
    ["unigram-capped", "wordpiece-capped", "wordpiece-multilingual", "wordpiece-english"];
/// Random cuts per text; one under Miri, which interprets every step.
const ROUNDS: usize = if cfg!(miri) { 1 } else { 8 };
/// Bytes of the text without a space; under Miri a few steps of it, past the hundred characters WordPiece looks at.
const LONG_WORD: usize = if cfg!(miri) { 1 << 8 } else { 1 << 20 };
/// Under Miri these tests read one in this many of the texts the tokenizing tests run, which interpret each text
/// several times.
const CASE_STEP: usize = if cfg!(miri) { 4 } else { 1 };
/// The largest random budget, in bytes.
const MAX_BUDGET: u64 = 24;

#[test]
fn the_ids_do_not_depend_on_where_the_steps_cut() {
    let mut rng = Rng(2026);
    let mut scratch = Scratch::new();
    for name in FILES {
        let data = load(name);
        let added = data.added_tokens();
        let tokenizer = data.tokenizer(&added);
        for case in data.run_cases().step_by(CASE_STEP) {
            let mut whole = Vec::new();
            let summary = tokenizer.encode(&case.text, &mut scratch, &mut whole);
            assert_eq!(whole, case.ids, "{name}: {:?}", case.text);
            let one_byte = stepped(&tokenizer, &case.text, &mut scratch, || 1);
            assert_eq!(one_byte, (whole.clone(), summary), "{name}: one byte, {:?}", case.text);
            for _ in 0..ROUNDS {
                let cut =
                    stepped(&tokenizer, &case.text, &mut scratch, || rng.below(MAX_BUDGET) + 1);
                assert_eq!(cut, (whole.clone(), summary), "{name}: random cuts, {:?}", case.text);
            }
        }
    }
}

/// 026 T076: a stream parked after every step and resumed over the same text, as the embedding job does, gives the
/// ids of the text read at once.
#[test]
fn a_stream_parked_and_resumed_after_each_step_gives_the_same_ids() {
    let mut rng = Rng(7076);
    let mut scratch = Scratch::new();
    for name in FILES {
        let data = load(name);
        let added = data.added_tokens();
        let tokenizer = data.tokenizer(&added);
        for case in data.run_cases().step_by(CASE_STEP) {
            let mut whole = Vec::new();
            let summary = tokenizer.encode(&case.text, &mut scratch, &mut whole);
            let mut ids = Vec::new();
            let mut place = tokenizer.start(&case.text, &mut scratch);
            let parked = loop {
                let mut stream = tokenizer.resume(&case.text, place, &mut scratch);
                let budget = rng.below(MAX_BUDGET) + 1;
                if let Progress::Done(s) = stream.step(&tokenizer, budget, &mut |id| ids.push(id)) {
                    break s;
                }
                place = stream.park();
            };
            assert_eq!((ids, parked), (whole, summary), "{name}: {:?}", case.text);
        }
    }
}

#[test]
#[should_panic(expected = "byte index")]
fn a_place_does_not_resume_over_a_shorter_text() {
    let data = load("wordpiece-english");
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&added);
    let mut scratch = Scratch::new();
    let place = tokenizer.start("hello world", &mut scratch);
    let _ = tokenizer.resume("hello", place, &mut scratch);
}

#[test]
fn a_step_reads_about_its_budget() {
    let data = load("unigram-capped");
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&added);
    let mut scratch = Scratch::new();
    let text = "Hola, mundo. ".repeat(if cfg!(miri) { 4 } else { 40 });
    let mut stream = tokenizer.stream(&text, &mut scratch);
    let mut steps = 0;
    let mut last = 0;
    while stream.step(&tokenizer, 10, &mut |_| {}) == Progress::Pending {
        // A unit is a character or a cluster under six bytes.
        assert!(stream.pos - last <= 10 + 6, "read {} bytes", stream.pos - last);
        last = stream.pos;
        steps += 1;
    }
    assert!(steps >= text.len() / 16, "{steps} steps");
}

#[test]
fn only_the_word_in_progress_is_kept_between_steps() {
    // A megabyte without a space, for a model without a cap: one unknown word, and the word kept between steps never
    // holds more than the hundred characters WordPiece looks at.
    let data = load("wordpiece-english");
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&added);
    let mut scratch = Scratch::new();
    let text = "x".repeat(LONG_WORD);
    let mut ids = Vec::new();
    let mut stream = tokenizer.stream(&text, &mut scratch);
    let summary = loop {
        match stream.step(&tokenizer, LONG_WORD / 8, &mut |id| ids.push(id)) {
            Progress::Pending => assert!(stream.scratch.word.chars().count() <= 100),
            Progress::Done(summary) => break summary,
        }
    };
    assert_eq!(ids, vec![data.unk_id]);
    assert_eq!(summary, Summary { tokens: 1, truncated: false });
    assert!(scratch.word.capacity() <= 4 * 100);
}

#[test]
fn a_steady_stream_reuses_its_memory() {
    // Under Miri one Unigram and one WordPiece model.
    for name in FILES.into_iter().take(if cfg!(miri) { 2 } else { FILES.len() }) {
        let data = load(name);
        let added = data.added_tokens();
        let tokenizer = data.tokenizer(&added);
        let mut scratch = Scratch::new();
        let mut ids = Vec::with_capacity(1024);
        for case in data.run_cases().step_by(CASE_STEP) {
            tokenizer.encode(&case.text, &mut scratch, &mut ids);
            ids.clear();
        }
        let word = scratch.word.capacity();
        let nodes = scratch.lattice.capacity();
        for case in data.run_cases().step_by(CASE_STEP) {
            tokenizer.encode(&case.text, &mut scratch, &mut ids);
            ids.clear();
        }
        assert_eq!((scratch.word.capacity(), scratch.lattice.capacity()), (word, nodes), "{name}");
    }
}

#[test]
fn a_unigram_tokenizer_needs_a_cap() {
    let keys: [(&[u8], u32); 1] = [(b"[UNK]", 0)];
    let vocab = build(&keys).unwrap();
    let scores = 0f64.to_le_bytes();
    let model =
        Unigram::new(Vocab::from_bytes(&vocab).unwrap(), Scores::from_bytes(&scores).unwrap(), 0)
            .unwrap();
    let normalizer =
        MetaspaceNormalizer { charsmap: None, spaced_ascii: 0, collapse_whitespace: true };
    let pipeline = Pipeline::Unigram { normalizer, model };
    let none = AddedTokens::new(&[]).unwrap();
    assert_eq!(
        Tokenizer::new(pipeline, none, Limits::NONE).unwrap_err(),
        TokenizerError::UnboundedWord
    );
    let limits = Limits { max_tokens: Some(8), chars_per_token: 4, drop_unk: false };
    assert!(Tokenizer::new(pipeline, none, limits).is_ok());
}

#[test]
fn an_added_token_ends_the_grapheme_cluster_the_charsmap_reads() {
    // A prepended concatenation mark joins the next character into one cluster, unless that character starts an added
    // token: then the part ends before it, as the reference cuts the text there.
    let data = load("unigram-capped");
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&added);
    let unk = AddedToken { content: "[UNK]", id: data.unk_id };
    assert!(added.contains(&unk));
    let case = data.cases.iter().find(|c| c.text.starts_with("\u{600}[UNK]")).unwrap();
    let mut ids = Vec::new();
    tokenizer.encode(&case.text, &mut Scratch::new(), &mut ids);
    assert_eq!(ids, case.ids);
    // The mark alone is a part of its own: its ids are those of the text without what follows it.
    let mut alone = Vec::new();
    tokenizer.encode("\u{600}", &mut Scratch::new(), &mut alone);
    assert_eq!(ids[..alone.len()], alone[..]);
}
