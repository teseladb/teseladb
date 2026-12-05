//! Tests of the embedding job (026 T076, FR-028, FR-049): the vector is the one of the whole text with any token
//! budget and any kernel, a step reads at most its budget, the memory held between steps does not grow with the text,
//! a text without tokens or with a token outside the table gives no vector, the cuts are counted, and a job is reused
//! from text to text.

use super::*;
use crate::static_model::{MAX_TOKENS, embed};
use crate::tokenizer::added::{AddedToken, AddedTokens};
use crate::tokenizer::max_length::Limits;
use crate::tokenizer::normalize::{BertNormalizer, MetaspaceNormalizer};
use crate::tokenizer::stream::{Pipeline, Scratch};
use crate::tokenizer::unigram::{Scores, Unigram};
use crate::tokenizer::vocab::{Vocab, build};
use crate::tokenizer::wordpiece::WordPiece;

/// The WordPiece pieces of the hand vocabulary, by id.
const WORDPIECE: [&str; 12] =
    ["[UNK]", "un", "##aff", "##able", "hello", "!", "world", "a", "##a", "café", "##s", "[MASK]"];
/// The Unigram pieces with their scores, by id; the first is the unknown token.
const UNIGRAM: [(&str, f64); 12] = [
    ("<unk>", 0.0),
    ("\u{2581}", -2.0),
    ("\u{2581}hello", -1.0),
    ("\u{2581}world", -1.5),
    ("h", -4.0),
    ("e", -4.0),
    ("l", -3.5),
    ("o", -3.0),
    ("w", -4.0),
    ("r", -4.0),
    ("d", -4.0),
    ("\u{2581}he", -2.5),
];
/// The most ids a WordPiece job of the hand vocabulary holds between steps: those of one read of
/// [`STEP_BYTES`] (one word of at most 100 characters and the one-character words around it) and a batch.
const HELD_IDS_BOUND: usize = 512;
/// Dimensions of the test table: odd, so that the kernels' tails run.
const DIMS: usize = 5;
/// The job's cap under Miri, in place of [`MAX_TOKENS`].
const MIRI_CAP: usize = 24;
/// Budgets of the steps, in tokens: 0 reads as 1.
const BUDGETS: [u32; 8] = [0, 1, 2, 3, 5, 17, 1000, u32::MAX];
/// Under Miri, which interprets every byte, one budget in this many of [`BUDGETS`] (0, 3 and 1000) and one text in
/// this many of [`TEXTS`]; the kernels are the scalar one and the one the build chooses.
const MIRI_STEP: usize = 3;

/// The budgets the comparisons run: all natively, a spread of them under Miri.
fn budgets() -> impl Iterator<Item = u32> {
    BUDGETS.into_iter().step_by(if cfg!(miri) { MIRI_STEP } else { 1 })
}

/// The texts the comparisons run: all natively, a spread of them under Miri.
fn texts() -> impl Iterator<Item = &'static str> {
    TEXTS.into_iter().step_by(if cfg!(miri) { MIRI_STEP } else { 1 })
}

/// The kernels the comparisons run: every one natively; under Miri the scalar one and the one the build chooses,
/// the SIMD code that the gate is there for.
fn kernels() -> Vec<RowSums> {
    match cfg!(miri) {
        true => {
            let mut k = vec![RowSums::scalar(), RowSums::detect()];
            k.dedup_by_key(|r| r.name());
            k
        }
        false => RowSums::available().into_iter().collect(),
    }
}
/// The texts of the comparisons.
const TEXTS: [&str; 8] = [
    "hello world",
    "unaffable hello! world! café cafés",
    "  hello   world  hello\tworld\n",
    "xyz hello [MASK] world",
    "hello",
    "a aa aaa aaaa",
    "helloworld hellow orld",
    "!",
];

fn keys(pieces: &[&str]) -> Vec<u8> {
    let entries: Vec<(&[u8], u32)> =
        pieces.iter().enumerate().map(|(i, p)| (p.as_bytes(), i as u32)).collect();
    build(&entries).unwrap()
}

fn wordpiece<'a>(vocab: &'a [u8], added: &'a [AddedToken<'a>], limits: Limits) -> Tokenizer<'a> {
    let model = WordPiece {
        vocab: Vocab::from_bytes(vocab).unwrap(),
        unk_id: 0,
        prefix: b"##",
        max_input_chars_per_word: 100,
    };
    let pipeline = Pipeline::WordPiece { normalizer: BertNormalizer::BERT, model };
    Tokenizer::new(pipeline, AddedTokens::new(added).unwrap(), limits).unwrap()
}

fn scores() -> Vec<u8> {
    UNIGRAM.iter().flat_map(|p| p.1.to_le_bytes()).collect()
}

fn unigram<'a>(vocab: &'a [u8], scores: &'a [u8], limits: Limits) -> Tokenizer<'a> {
    let model =
        Unigram::new(Vocab::from_bytes(vocab).unwrap(), Scores::from_bytes(scores).unwrap(), 0)
            .unwrap();
    let normalizer = MetaspaceNormalizer {
        charsmap: None,
        spaced_ascii: MetaspaceNormalizer::ASCII_PUNCTUATION,
        collapse_whitespace: true,
    };
    let pipeline = Pipeline::Unigram { normalizer, model };
    Tokenizer::new(pipeline, AddedTokens::new(&[]).unwrap(), limits).unwrap()
}

/// A table of `rows` rows of [`DIMS`] values with weights from 0 to 255, the same on every run.
fn table_data(rows: usize) -> (Vec<i8>, Vec<u8>) {
    let values = (0..rows * DIMS).map(|i| ((i * 37 + 11) % 255) as i16 - 127).map(|v| v as i8);
    let weights = (0..rows).map(|i| ((i * 91 + 3) % 256) as u8).collect();
    (values.collect(), weights)
}

/// The vector of `text` read by `job` in steps of `budget` tokens, the steps taken and the tokens of each step.
fn run(job: &mut StaticJob<'_>, text: &str, budget: u32) -> (Option<Vec<f32>>, usize) {
    job.start();
    let mut steps = 0;
    loop {
        let before = job.tokens();
        let progress = job.step(text, budget);
        steps += 1;
        assert!(job.tokens() - before <= u64::from(budget.max(1)), "a step read past its budget");
        assert!(steps <= text.len() + 2, "the job keeps asking for steps");
        if progress == JobProgress::Done {
            break;
        }
    }
    let mut out = vec![f32::NAN];
    let some = job.finish(&mut out);
    assert_eq!(some, !out.is_empty());
    (some.then_some(out), steps)
}

/// The vector of the whole text at once: the tokenizer's ids, then the static model.
fn whole(tokenizer: &Tokenizer<'_>, table: &StaticTableView<'_>, text: &str) -> Option<Vec<f32>> {
    let mut ids = Vec::new();
    tokenizer.encode(text, &mut Scratch::new(), &mut ids);
    embed(table, &ids, RowSums::scalar()).unwrap()
}

fn same_with_any_budget(tokenizer: Tokenizer<'_>, rows: usize, normalize: bool) {
    let (values, weights) = table_data(rows);
    let table = StaticTableView::new(&values, &weights, DIMS, 3.5, normalize).unwrap();
    for kernel in kernels() {
        let mut job = StaticJob::new(tokenizer, table, kernel);
        for text in texts() {
            let expected = whole(&tokenizer, &table, text);
            let mut ids = Vec::new();
            tokenizer.encode(text, &mut Scratch::new(), &mut ids);
            for budget in budgets() {
                let (got, steps) = run(&mut job, text, budget);
                assert_eq!(got, expected, "{text:?}, budget {budget}, {}", kernel.name());
                assert_eq!(job.tokens(), ids.len() as u64, "{text:?}, budget {budget}");
                let least = ids.len().div_ceil(budget.max(1) as usize).max(1);
                assert!(steps >= least && steps <= least + 1, "{text:?}: {steps} steps");
            }
        }
    }
}

#[test]
fn wordpiece_gives_the_vector_of_the_whole_text_with_any_budget() {
    let vocab = keys(&WORDPIECE);
    let added = [AddedToken { content: "[MASK]", id: 11 }];
    for normalize in [true, false] {
        same_with_any_budget(wordpiece(&vocab, &added, Limits::NONE), WORDPIECE.len(), normalize);
    }
}

#[test]
fn unigram_gives_the_vector_of_the_whole_text_with_any_budget() {
    let pieces: Vec<&str> = UNIGRAM.iter().map(|p| p.0).collect();
    let vocab = keys(&pieces);
    let scores = scores();
    let limits = Limits { max_tokens: Some(512), chars_per_token: 8, drop_unk: true };
    for normalize in [true, false] {
        same_with_any_budget(unigram(&vocab, &scores, limits), UNIGRAM.len(), normalize);
    }
}

#[test]
fn a_text_without_tokens_gives_no_vector() {
    let vocab = keys(&WORDPIECE);
    let tokenizer = wordpiece(&vocab, &[], Limits::NONE);
    let (values, weights) = table_data(WORDPIECE.len());
    let table = StaticTableView::new(&values, &weights, DIMS, 1.0, true).unwrap();
    let mut job = StaticJob::new(tokenizer, table, RowSums::detect());
    for text in ["", "   ", "\u{200b}\u{feff}"] {
        assert_eq!(run(&mut job, text, 4), (None, 1), "{text:?}");
        assert_eq!(job.tokens(), 0);
        assert!(!job.clipped());
    }
}

#[test]
fn a_token_outside_the_table_gives_no_vector_and_the_job_goes_on() {
    let vocab = keys(&WORDPIECE);
    let tokenizer = wordpiece(&vocab, &[], Limits::NONE);
    // A table without the row of "world" (6) and those after it.
    let (values, weights) = table_data(6);
    let table = StaticTableView::new(&values, &weights, DIMS, 1.0, true).unwrap();
    let mut job = StaticJob::new(tokenizer, table, RowSums::detect());
    assert_eq!(run(&mut job, "hello world unaffable", 1).0, None);
    assert!(matches!(job.error(), Some(StaticModelError::TokenOutOfRange { token: 6, .. })));
    // The next text starts clean.
    let next = run(&mut job, "hello unaffable!", 1).0;
    assert_eq!(next, whole(&tokenizer, &table, "hello unaffable!"));
    assert!(next.is_some());
    assert_eq!(job.error(), None);
}

#[test]
fn the_cut_of_the_tokenizer_is_counted() {
    let pieces: Vec<&str> = UNIGRAM.iter().map(|p| p.0).collect();
    let vocab = keys(&pieces);
    let scores = scores();
    let limits = Limits { max_tokens: Some(3), chars_per_token: 8, drop_unk: true };
    let tokenizer = unigram(&vocab, &scores, limits);
    let (values, weights) = table_data(UNIGRAM.len());
    let table = StaticTableView::new(&values, &weights, DIMS, 1.0, true).unwrap();
    let mut job = StaticJob::new(tokenizer, table, RowSums::detect());
    for budget in budgets() {
        let (got, _) = run(&mut job, "hello world hello world", budget);
        assert_eq!(got, whole(&tokenizer, &table, "hello world hello world"));
        assert_eq!(job.tokens(), 3);
        assert!(job.clipped(), "budget {budget}");
        run(&mut job, "hello world", budget);
        assert!(!job.clipped(), "budget {budget}");
    }
}

#[test]
fn a_text_past_the_most_tokens_of_the_model_is_cut_there() {
    // The uncapped tokenizers give every id; the job keeps the first MAX_TOKENS, which the accumulators take
    // without overflowing, and counts the text as cut. Under Miri the job's cap is lowered to a few hundred tokens:
    // tokenizing MAX_TOKENS words there takes minutes.
    let vocab = keys(&WORDPIECE);
    let tokenizer = wordpiece(&vocab, &[], Limits::NONE);
    let (values, weights) = table_data(WORDPIECE.len());
    let table = StaticTableView::new(&values, &weights, DIMS, 1.0, true).unwrap();
    let cap = if cfg!(miri) { MIRI_CAP } else { MAX_TOKENS };
    let mut job = StaticJob::new(tokenizer, table, RowSums::detect()).with_cap(cap);
    let text = "hello ".repeat(cap + 10);
    let exact = "hello ".repeat(cap);
    let (got, _) = run(&mut job, &text, 4096);
    assert_eq!(job.tokens(), cap as u64);
    assert!(job.clipped());
    assert_eq!(got, whole(&tokenizer, &table, &exact));
    run(&mut job, &exact, 4096);
    assert_eq!(job.tokens(), cap as u64);
    assert!(!job.clipped());
}

#[test]
fn the_memory_held_between_steps_does_not_grow_with_the_text() {
    let vocab = keys(&WORDPIECE);
    let tokenizer = wordpiece(&vocab, &[], Limits::NONE);
    let (values, weights) = table_data(WORDPIECE.len());
    let table = StaticTableView::new(&values, &weights, DIMS, 1.0, true).unwrap();
    let mut job = StaticJob::new(tokenizer, table, RowSums::detect());
    // One word without a space, and many short words, read one token per step: natively a megabyte of each, whose
    // ids are far more than the bound. Under Miri, where a megabyte takes hours, a text of a few steps and one four
    // times as long hold the same.
    let (word, words) = if cfg!(miri) { (120, 15) } else { (1 << 20, (1 << 20) / 5) };
    for (short, long) in [
        ("a".repeat(word), "a".repeat(4 * word)),
        ("a aa ".repeat(words), "a aa ".repeat(4 * words)),
    ] {
        run(&mut job, &short, 1);
        let held = job.held_ids();
        run(&mut job, &long, 1);
        assert_eq!(job.held_ids(), held, "the ids held grew with the text");
        assert!(held <= HELD_IDS_BOUND, "{held} ids held");
    }
}

/// The document prefix of the tests: it ends inside a word of the hand vocabulary, which the text goes on.
const PREFIX: &str = "hello un";

/// The vector `job`, with [`PREFIX`], gives `text` read in steps of `budget` tokens, each step within its budget.
fn prefixed(job: &mut StaticJob<'_>, text: &str, budget: u32) -> Option<Vec<f32>> {
    job.start();
    let mut steps = 0;
    loop {
        let before = job.tokens();
        let progress = job.step(text, budget);
        steps += 1;
        assert!(job.tokens() - before <= u64::from(budget.max(1)), "a step read past its budget");
        assert!(steps <= PREFIX.len() + text.len() + 2, "the job keeps asking for steps");
        if progress == JobProgress::Done {
            break;
        }
    }
    let mut out = Vec::new();
    job.finish(&mut out).then_some(out)
}

/// 026 T138 (FR-022, FR-024): a job with the model's document prefix gives the vector of the prefix and the text
/// joined, with any budget and kernel, and copies of the text only the bytes of its head: its memory is the same for a
/// text of a few steps and for one four times as long, and a release gives the room back.
#[test]
fn a_prefix_is_read_before_the_text_without_copying_the_text() {
    let vocab = keys(&WORDPIECE);
    let added = [AddedToken { content: "[MASK]", id: 11 }];
    let tokenizer = wordpiece(&vocab, &added, Limits::NONE);
    let (values, weights) = table_data(WORDPIECE.len());
    let table = StaticTableView::new(&values, &weights, DIMS, 3.5, true).unwrap();
    // Under Miri, which interprets every step, the long text is shorter; native runs read it whole.
    let more = [
        "affable world".to_owned(),
        "affable hello world ".repeat(if cfg!(miri) { 3 } else { 20 }),
    ];
    for kernel in kernels() {
        let mut job = StaticJob::new(tokenizer, table, kernel).with_prefix(PREFIX);
        for text in texts().map(str::to_owned).chain(more.iter().cloned()) {
            let expected = whole(&tokenizer, &table, &format!("{PREFIX}{text}"));
            for budget in budgets() {
                assert_eq!(
                    prefixed(&mut job, &text, budget),
                    expected,
                    "{text:?}, budget {budget}"
                );
            }
        }
    }
    let mut job = StaticJob::new(tokenizer, table, RowSums::detect()).with_prefix(PREFIX);
    let words = if cfg!(miri) { 40 } else { 1 << 16 };
    prefixed(&mut job, &"hello world ".repeat(words), 1);
    let held = job.memory_bytes();
    prefixed(&mut job, &"hello world ".repeat(4 * words), 1);
    assert_eq!(job.memory_bytes(), held, "the memory grew with the text");
    assert!(held < 4 * 1024, "{held} bytes held");
    job.release_memory();
    assert!(job.memory_bytes() < held, "{} bytes after the release", job.memory_bytes());
    let again = prefixed(&mut job, "hello world", 3);
    assert_eq!(again, whole(&tokenizer, &table, "hello unhello world"));
}
