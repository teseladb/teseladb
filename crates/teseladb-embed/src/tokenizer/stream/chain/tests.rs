//! Tests of the head and the rest (026 T138): a prefix and a text read as a head and the rest in place give the ids
//! and the cut of the joined string with every reference tokenizer, every prefix (one that ends inside a word, inside
//! an added token or before a combining mark of the text included) and any step budget, and the head does not grow
//! with the text.

use super::super::{Progress, Scratch, Summary, Tokenizer};
use super::UNIT_READ;
use crate::tokenizer::tests::load;

const FILES: [&str; 4] =
    ["unigram-capped", "wordpiece-capped", "wordpiece-multilingual", "wordpiece-english"];
/// Under Miri these tests read one in this many of the reference texts.
const CASE_STEP: usize = if cfg!(miri) { 32 } else { 1 };
/// Under Miri these tests read one in this many of the reference files (a Unigram and a WordPiece one), one in this
/// many of the prefixes and this many long texts; native runs read them all.
const FILE_STEP: usize = if cfg!(miri) { 3 } else { 1 };
const PREFIX_STEP: usize = if cfg!(miri) { 2 } else { 1 };
const LONG_TEXTS: usize = if cfg!(miri) { 4 } else { usize::MAX };
/// Step budgets in bytes.
const BUDGETS: [usize; 3] = [1, 7, usize::MAX];
/// Under Miri, which interprets every step, one budget in this many of [`BUDGETS`] (1 and `usize::MAX`).
const BUDGET_STEP: usize = if cfg!(miri) { 2 } else { 1 };

/// The ids and summary of `prefix` and `text` read as a head and the rest, in steps of `budget` bytes.
fn chained(t: &Tokenizer<'_>, prefix: &str, text: &str, budget: usize) -> (Vec<u32>, Summary) {
    let mut scratch = Scratch::new();
    let mut head = String::new();
    let cut = t.fill_head(prefix, text, &mut scratch, &mut head);
    let bound = prefix.len() + 2 * (UNIT_READ + t.added.longest()) + 3;
    assert!(head.len() <= bound, "a head of {} bytes past {bound}", head.len());
    let mut ids = Vec::new();
    let mut place = t.start_head(&head, cut, &mut scratch);
    while !place.at_stop() {
        let mut stream = t.resume(&head, place, &mut scratch);
        if let Progress::Done(summary) = stream.step(t, budget, &mut |id| ids.push(id)) {
            return (ids, summary);
        }
        place = stream.park();
    }
    let rest = &text[cut.rest_from..];
    let mut place = t.continue_into(place, &head, rest);
    loop {
        let mut stream = t.resume(rest, place, &mut scratch);
        if let Progress::Done(summary) = stream.step(t, budget, &mut |id| ids.push(id)) {
            return (ids, summary);
        }
        place = stream.park();
    }
}

/// The ids and summary of the joined string in one go.
fn joined(t: &Tokenizer<'_>, prefix: &str, text: &str) -> (Vec<u32>, Summary) {
    let mut ids = Vec::new();
    let summary = t.encode(&format!("{prefix}{text}"), &mut Scratch::new(), &mut ids);
    (ids, summary)
}

/// Texts longer than a head, with the joins that a cut could get wrong at their start.
fn long_texts() -> Vec<String> {
    // Past the longest head, which twice the longest added token of the reference files and the lookahead make.
    let words = "gato negro perro blanco ".repeat(if cfg!(miri) { 6 } else { 12 });
    vec![
        words.clone(),
        format!("\u{301}{words}"),
        format!("cole {words}"),
        format!("SK] {words}"),
        format!("   \t {words}"),
        format!("{}{words}", "x".repeat(150)),
        format!("[MASK]{words}[UNK]"),
        "\u{2581}".repeat(40),
        format!("¿Él? «{words}»"),
    ]
}

#[test]
fn a_head_and_the_rest_give_the_ids_of_the_joined_string() {
    for name in FILES.into_iter().step_by(FILE_STEP) {
        let data = load(name);
        let added = data.added_tokens();
        let t = data.tokenizer(&added);
        let mut prefixes: Vec<String> =
            ["", "passage: ", "query:", "e", "a", "search_document: ", " "]
                .map(str::to_owned)
                .to_vec();
        // A prefix that ends inside an added token, and one that is a whole added token.
        if let Some(token) = added.iter().find(|a| a.content.len() > 2) {
            let half = token.content.char_indices().nth(1).map_or(1, |(at, _)| at);
            prefixes.push(token.content[..half].to_owned());
            prefixes.push(token.content.to_owned());
        }
        let cases = data.run_cases().step_by(CASE_STEP).map(|c| c.text.clone());
        let texts: Vec<String> = cases.chain(long_texts().into_iter().take(LONG_TEXTS)).collect();
        for prefix in prefixes.iter().step_by(PREFIX_STEP) {
            for text in &texts {
                let want = joined(&t, prefix, text);
                for budget in BUDGETS.into_iter().step_by(BUDGET_STEP) {
                    let got = chained(&t, prefix, text, budget);
                    assert_eq!(got, want, "{name}: {prefix:?} + {text:?}, budget {budget}");
                }
            }
        }
    }
}

#[test]
fn the_head_does_not_grow_with_the_text() {
    let data = load("wordpiece-english");
    let added = data.added_tokens();
    let t = data.tokenizer(&added);
    let mut scratch = Scratch::new();
    let mut head = String::new();
    let mut sizes = Vec::new();
    for words in [40, 1_000, if cfg!(miri) { 2_000 } else { 100_000 }] {
        let text = "gato negro ".repeat(words);
        let cut = t.fill_head("passage: ", &text, &mut scratch, &mut head);
        assert!(cut.rest_from < text.len());
        sizes.push(head.len());
    }
    assert!(sizes.windows(2).all(|w| w[0] == w[1]), "{sizes:?}");
}
