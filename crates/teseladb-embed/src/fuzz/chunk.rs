//! The four chunkers against any text (026 FR-020 to FR-027, FR-113): `fixed`, `sentence`, `structure` over Markdown
//! and HTML, and `array`. Every passage is a span of the text on character boundaries, in order and numbered from 0,
//! with no more than the cap; the steps of random budgets give the passages of the whole text in one go, each step
//! that is not the last moves on and none reads more than its budget plus one unit; and the memory held is bounded by
//! the text.

use teseladb_sqltest::fuzz;
use teseladb_sqltest::rand::StdRng;

use super::{bounded, run, texts};
use crate::chunk::fixed::UNIT_BYTES;
use crate::chunk::stream::ChunkProgress;
use crate::chunk::{
    ChunkConfig, Chunked, Chunker, Format, MAX_PASSAGES_PER_DOCUMENT, Passage, Strategy,
    TokenCounter, TokenizerCounter, chunk_array, chunk_text,
};
use crate::tokenizer::tests::load;

const CASES: u64 = 400;
const TEXT_BYTES: usize = 8192;
/// The most a unit of the chunkers reads: a word cut past [`UNIT_BYTES`], the white space after it up to twice that,
/// and the character that crosses each cut.
const UNIT: usize = 2 * UNIT_BYTES + 8;
const PER_BYTE: usize = 64;
const SLACK: usize = 1 << 20;

/// A token per run of characters that are not white space, the way a plain counter would.
struct Words;

impl TokenCounter for Words {
    fn count(&mut self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

/// A configuration drawn at random, within the limits `ChunkingSpec::resolve` admits.
fn config(rng: &mut StdRng) -> ChunkConfig {
    let strategy = *fuzz::pick(rng, &[Strategy::Fixed, Strategy::Sentence, Strategy::Structure]);
    let max_tokens = *fuzz::pick(rng, &[16usize, 17, 32, 256, 512, 8192]);
    ChunkConfig {
        strategy,
        max_tokens,
        overlap_tokens: rng.random_range(0..=max_tokens / 2),
        format: *fuzz::pick(rng, &[Format::Markdown, Format::Html]),
    }
}

/// Checks that `passages` are spans of `text` in order, numbered from 0.
fn check_spans(text: &str, passages: &[Passage]) {
    assert!(passages.len() <= MAX_PASSAGES_PER_DOCUMENT, "{} passages", passages.len());
    for (i, p) in passages.iter().enumerate() {
        assert_eq!(p.ordinal as usize, i, "{passages:?}");
        assert!(p.start < p.end && p.end <= text.len(), "{p:?} of {} bytes", text.len());
        assert!(
            text.is_char_boundary(p.start) && text.is_char_boundary(p.end),
            "{p:?} cuts a character of {text:?}"
        );
    }
}

/// The passages of `text` in steps of random budgets, checking each step against its budget.
fn in_steps(
    rng: &mut StdRng,
    text: &str,
    config: &ChunkConfig,
    counter: &mut impl TokenCounter,
) -> Chunked {
    let mut chunker = Chunker::new(text, config);
    let mut passages = Vec::new();
    loop {
        let budget = *fuzz::pick(rng, &[0, 1, 5, 64, 300, 4096]);
        let before = chunker.position();
        let progress = chunker.step(counter, budget, &mut |p| passages.push(p));
        let after = chunker.position();
        assert!(after <= text.len(), "a step left the text: {after} of {}", text.len());
        assert!(
            after - before < budget.max(1) + UNIT,
            "a step of budget {budget} read {} bytes",
            after - before
        );
        match progress {
            ChunkProgress::Pending => assert!(after > before, "a step stood still at {before}"),
            ChunkProgress::Done => return Chunked { passages, dropped: chunker.dropped() },
        }
    }
}

fn chunk_any_text(rng: &mut StdRng, counter: &mut impl TokenCounter) {
    let config = config(rng);
    let text = texts::any(rng, TEXT_BYTES);
    let whole =
        bounded(text.len(), PER_BYTE, SLACK, "a chunker", || chunk_text(&text, &config, counter));
    check_spans(&text, &whole.passages);
    let stepped = in_steps(rng, &text, &config, counter);
    assert_eq!(whole, stepped, "the steps changed the passages of {text:?} with {config:?}");
}

#[test]
fn the_chunkers_cut_any_text_into_spans_of_it_within_their_budget() {
    run(0x4348_0001, CASES, |rng| chunk_any_text(rng, &mut Words));
}

#[test]
fn the_chunkers_cut_any_text_with_a_model_tokenizer() {
    let data = load("wordpiece-english");
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&added);
    let mut counter = TokenizerCounter::new(&tokenizer);
    run(0x4348_0002, CASES / 4, |rng| chunk_any_text(rng, &mut counter));
}

#[test]
fn the_array_chunker_gives_a_passage_per_text_of_the_array() {
    run(0x4348_0003, CASES, |rng| {
        let items: Vec<Option<String>> = (0..rng.random_range(0..6000usize))
            .map(|_| rng.random_bool(0.9).then(|| texts::random(rng, 16)))
            .collect();
        let chunked = chunk_array(items.iter().map(Option::as_deref));
        let mut last = None;
        for p in &chunked.passages {
            let item = items[p.ordinal as usize].as_deref().expect("a passage of a text");
            assert_eq!((p.start, p.end), (0, item.len()), "{p:?}");
            assert!(last < Some(p.ordinal), "{:?}", chunked.passages);
            last = Some(p.ordinal);
        }
        let texts = items.iter().flatten().filter(|t| !t.is_empty()).count();
        assert_eq!(chunked.passages.len() + chunked.dropped, texts);
        assert!(chunked.passages.len() <= MAX_PASSAGES_PER_DOCUMENT);
    });
}
