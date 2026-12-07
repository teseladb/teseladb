//! Tests of the chunker in steps (026 T128, FR-024): the passages do not depend on where the steps cut, a step reads
//! about its budget, what it holds between steps does not grow with the document, and past the cap of passages per
//! document the rest are counted and not emitted.

use super::*;
use crate::chunk::{ChunkingSpec, Format, MAX_PASSAGES_PER_DOCUMENT, fixed};

/// One token per four characters of each run without white space.
struct Words;

impl TokenCounter for Words {
    fn count(&mut self, text: &str) -> usize {
        text.split_whitespace().map(|w| w.chars().count().div_ceil(4)).sum()
    }
}

fn config(strategy: Strategy, max: i64, overlap: i64) -> ChunkConfig {
    let format = (strategy == Strategy::Structure).then_some(Format::Markdown);
    ChunkingSpec { strategy, max_tokens: Some(max), overlap_tokens: Some(overlap), format }
        .resolve(None)
        .unwrap()
}

/// Bytes of a run of white space in [`document`]: three units natively, and under Miri, which takes milliseconds per
/// byte, one unit and one byte, still more than a unit holds.
const WHITE_RUN: usize = if cfg!(miri) { fixed::UNIT_BYTES + 1 } else { 3 * fixed::UNIT_BYTES };

/// A document of headings, paragraphs of sentences, lists and long runs of white space, about `bytes` long.
fn document(bytes: usize) -> String {
    let mut text = String::new();
    let mut i = 0;
    while text.len() < bytes {
        text.push_str(&format!(
            "## Sección {i}\n\nUna frase {i} corta. Otra más larga con palabras.\n"
        ));
        text.push_str("- uno\n- dos\n\n");
        if i % 7 == 0 {
            text.push_str(&" ".repeat(WHITE_RUN));
            text.push('\n');
        }
        i += 1;
    }
    text
}

/// The passages of `text` in steps of the budgets `budget` gives, with the most bytes a step moved and the most
/// units it held between steps.
fn stepped(
    text: &str,
    config: &ChunkConfig,
    mut budget: impl FnMut() -> usize,
) -> (Vec<Passage>, usize, usize) {
    let mut chunker = Chunker::new(text, config);
    let mut passages = Vec::new();
    let (mut moved, mut held) = (0, 0);
    loop {
        let before = chunker.position();
        let b = budget();
        let progress = chunker.step(&mut Words, b, &mut |p| passages.push(p));
        moved = moved.max((chunker.position() - before).saturating_sub(b));
        held = held.max(chunker.held());
        if progress == ChunkProgress::Done {
            return (passages, moved, held);
        }
    }
}

const STRATEGIES: [Strategy; 3] = [Strategy::Fixed, Strategy::Sentence, Strategy::Structure];

#[test]
fn the_passages_do_not_depend_on_where_the_steps_cut() {
    let text = document(if cfg!(miri) { 700 } else { 40_000 });
    let mut seed = 2026u64;
    for strategy in STRATEGIES {
        let c = config(strategy, 24, 6);
        let whole = chunk_text(&text, &c, &mut Words).passages;
        // Several windows even in the short document of Miri.
        assert!(whole.len() > 3, "{strategy:?}: {} passages", whole.len());
        assert_eq!(stepped(&text, &c, || 1).0, whole, "{strategy:?}: one byte");
        let random = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as usize % 200 + 1
        };
        assert_eq!(stepped(&text, &c, random).0, whole, "{strategy:?}: random budgets");
    }
}

#[test]
fn a_step_reads_about_its_budget_and_holds_what_a_window_holds() {
    let text = document(if cfg!(miri) { 1_200 } else { 4 << 20 });
    for strategy in STRATEGIES {
        let c = config(strategy, 32, 8);
        let (_, moved, held) = stepped(&text, &c, || 64);
        // Past its budget a step finishes the unit it is in: a word and its white space, each of at most UNIT_BYTES.
        assert!(moved <= 2 * fixed::UNIT_BYTES + 4, "{strategy:?}: {moved}");
        // The window and the sentence and block in progress: each at most maxTokens + 1 units.
        assert!(held <= 3 * (c.max_tokens + 1), "{strategy:?}: {held}");
    }
}

#[test]
fn white_space_alone_is_read_in_units_too() {
    let text = format!("a{}b", " ".repeat(10 * fixed::UNIT_BYTES));
    let c = config(Strategy::Fixed, 16, 0);
    let (passages, moved, _) = stepped(&text, &c, || 1);
    assert!(moved <= 2 * fixed::UNIT_BYTES + 4, "{moved}");
    assert_eq!(passages, vec![Passage { ordinal: 0, start: 0, end: text.len() }]);
}

#[test]
fn passages_past_the_cap_are_counted_and_not_emitted() {
    let c = config(Strategy::Fixed, 16, 0);
    // 16 one-token words per passage.
    let words = |n: usize| "w ".repeat(n);
    let cap = if cfg!(miri) { 8 } else { MAX_PASSAGES_PER_DOCUMENT };
    let text = words(16 * (cap + 5));
    let mut chunker = Chunker::with_cap(&text, &c, cap);
    let mut passages = Vec::new();
    while chunker.step(&mut Words, 1 << 12, &mut |p| passages.push(p)) == ChunkProgress::Pending {}
    assert_eq!(passages.len(), cap);
    assert_eq!(chunker.dropped(), 5);
    assert_eq!(chunker.emitted(), cap);
    assert_eq!(passages.last().unwrap().ordinal as usize, cap - 1);
    // The cap of a document is the contract's.
    if !cfg!(miri) {
        let out = chunk_text(&text, &c, &mut Words);
        assert_eq!((out.passages.len(), out.dropped), (MAX_PASSAGES_PER_DOCUMENT, 5));
    }
    // A finished chunker stays finished.
    assert_eq!(
        chunker.step(&mut Words, 1, &mut |_| panic!("no more passages")),
        ChunkProgress::Done
    );
}

/// With `array` each string is one passage, and an empty string is none.
#[test]
fn an_array_string_is_one_passage_and_an_empty_one_none() {
    let spec = ChunkingSpec {
        strategy: Strategy::Array,
        max_tokens: None,
        overlap_tokens: None,
        format: None,
    };
    let c = spec.resolve(None).unwrap();
    for (text, want) in [("", vec![]), ("una frase", vec![(0, 9)])] {
        let mut chunker = Chunker::with_cap(text, &c, 4);
        let mut passages = Vec::new();
        assert_eq!(chunker.step(&mut Words, 1, &mut |p| passages.push(p)), ChunkProgress::Done);
        let spans: Vec<(usize, usize)> = passages.iter().map(|p| (p.start, p.end)).collect();
        assert_eq!(spans, want, "{text:?}");
    }
}
