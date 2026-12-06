//! The tokenizers against any text and against damaged `tokenizer.json` files (026 FR-019, FR-028, FR-113).
//!
//! - The four tokenizers of level 1 (WordPiece and Unigram, from the files of `tokenizer/testdata`) read each text in
//!   one go and in steps of random budgets: the ids are the same, each step that is not the last moves on, and no step
//!   reads more than its budget plus the unit that crosses it.
//! - The tokenizers of the pinned models' `tokenizer.json` (WordPiece, Unigram and BPE) give at most the model's
//!   maximum length of ids for any text.
//! - A damaged `tokenizer.json` is read, or refused, without panicking.
//!
//! Every reading holds memory bounded by its input.

use std::sync::OnceLock;

use teseladb_sqltest::fuzz;
use teseladb_sqltest::rand::StdRng;

use super::{bounded, mutated, pinned, run, texts};
use crate::convert::tokenizer::Cap;
use crate::import::TokenizerConfig;
use crate::tokenizer::graph::GraphScratch;
use crate::tokenizer::grapheme::next_boundary;
use crate::tokenizer::stream::{Progress, Scratch, Tokenizer};
use crate::tokenizer::tests::load;

/// The test data files of the level-1 tokenizers.
const LEVEL_ONE: [&str; 4] =
    ["unigram-capped", "wordpiece-capped", "wordpiece-multilingual", "wordpiece-english"];
/// Inputs per target without a budget.
const CASES: u64 = 400;
/// The damaged `tokenizer.json` files per run without a budget: each is a large file read whole.
const JSON_CASES: u64 = 6;
/// The largest text drawn, in bytes.
const TEXT_BYTES: usize = 4096;
/// The `tokenizer.json` files a target reads once, whatever their size.
const ALL_JSON_BYTES: usize = 64 << 20;
/// The `tokenizer.json` files the damaging target reads, read again for every input.
const DAMAGED_JSON_BYTES: usize = 1 << 20;
/// What a step may read past its budget besides the longest grapheme cluster and the longest added token: the bytes
/// the charsmap looks ahead within a unit.
const UNIT_SLACK: usize = 64;
/// Bytes a reading may hold for each byte of its input, and besides that.
const PER_BYTE: usize = 64;
const SLACK: usize = 4 << 20;

/// The longest grapheme cluster of `text`, in bytes.
fn longest_cluster(text: &str) -> usize {
    let mut longest = 0;
    let mut at = 0;
    while at < text.len() {
        let next = next_boundary(text, at);
        longest = longest.max(next - at);
        at = next;
    }
    longest
}

/// The ids of `text` in steps of random budgets, checking each step against its budget.
fn in_steps(rng: &mut StdRng, t: &Tokenizer<'_>, text: &str, longest_added: usize) -> Vec<u32> {
    let unit = longest_cluster(text).max(longest_added) + UNIT_SLACK;
    let mut scratch = Scratch::new();
    let mut stream = t.stream(text, &mut scratch);
    let mut ids = Vec::new();
    loop {
        let budget = *fuzz::pick(rng, &[0, 1, 2, 3, 7, 16, 64, 1000]);
        let before = stream.position();
        let progress = stream.step(t, budget, &mut |id| ids.push(id));
        let after = stream.position();
        assert!(after <= text.len(), "a step left the text: {after} of {} bytes", text.len());
        assert!(
            after - before < budget.max(1) + unit,
            "a step of budget {budget} read {} bytes (unit {unit}) of {text:?}",
            after - before
        );
        match progress {
            Progress::Pending => {
                assert!(after > before, "a step stood still at {before} of {text:?}")
            }
            Progress::Done(_) => return ids,
        }
    }
}

#[test]
fn level_one_tokenizers_read_any_text_in_steps_within_their_budget() {
    let data: Vec<_> = LEVEL_ONE.iter().map(|name| load(name)).collect();
    let added: Vec<_> = data.iter().map(|d| d.added_tokens()).collect();
    let tokenizers: Vec<_> = data.iter().zip(&added).map(|(d, a)| d.tokenizer(a)).collect();
    let longest_added: Vec<usize> =
        added.iter().map(|a| a.iter().map(|t| t.content.len()).max().unwrap_or(0)).collect();
    run(0x544b_0001, CASES, |rng| {
        let which = rng.random_range(0..tokenizers.len());
        let t = &tokenizers[which];
        let text = texts::any(rng, TEXT_BYTES);
        let mut whole = Vec::new();
        let summary = bounded(text.len(), PER_BYTE, SLACK, "a level-1 tokenizer", || {
            t.encode(&text, &mut Scratch::new(), &mut whole)
        });
        assert_eq!(summary.tokens, whole.len(), "{text:?}");
        if let Some(cap) = t.limits().max_tokens {
            assert!(whole.len() <= cap, "{} ids past the cap of {cap}", whole.len());
        }
        let stepped = in_steps(rng, t, &text, longest_added[which]);
        assert_eq!(whole, stepped, "the steps changed the ids of {text:?}");
    });
}

/// The tokenizers of the pinned models' `tokenizer.json`, read once per test process.
fn pinned_configs() -> &'static [TokenizerConfig] {
    static CONFIGS: OnceLock<Vec<TokenizerConfig>> = OnceLock::new();
    CONFIGS.get_or_init(|| {
        let configs: Vec<TokenizerConfig> = pinned("/tokenizer.json", ALL_JSON_BYTES)
            .iter()
            .filter_map(|json| TokenizerConfig::from_json(json, Cap::Graph).ok())
            .collect();
        assert!(configs.len() >= 3, "only {} pinned tokenizers read", configs.len());
        configs
    })
}

#[test]
fn graph_tokenizers_of_the_pinned_models_give_at_most_their_length_for_any_text() {
    let configs = pinned_configs();
    run(0x544b_0002, CASES, |rng| {
        let config = fuzz::pick(rng, configs);
        let max_tokens = *fuzz::pick(rng, &[0u32, 1, 2, 3, 16, 128, 512, 8192]);
        let Ok(t) = config.tokenizer(max_tokens) else {
            return;
        };
        let text = texts::any(rng, TEXT_BYTES);
        let mut ids = Vec::new();
        let summary = bounded(text.len(), PER_BYTE, SLACK, "a graph tokenizer", || {
            t.encode(&text, &mut GraphScratch::new(), &mut ids)
        });
        let (prefix, suffix) = config.special_tokens();
        let most = (max_tokens as usize).max(prefix.len() + suffix.len());
        assert!(ids.len() <= most, "{} ids for a length of {max_tokens}: {text:?}", ids.len());
        assert!(summary.tokens <= ids.len(), "{summary:?} of {} ids", ids.len());
    });
}

/// The values a number of a damaged `tokenizer.json` is rewritten with.
const NUMBERS: [&str; 9] = [
    "0",
    "-1",
    "1e308",
    "-0.0",
    "4294967295",
    "4294967296",
    "18446744073709551616",
    "99999999999999999999999",
    "NaN",
];

/// `json` with a run of digits replaced by one of [`NUMBERS`], or a string emptied or made long.
fn json_damage(rng: &mut StdRng, json: &[u8]) -> Vec<u8> {
    if json.is_empty() {
        return Vec::new();
    }
    let at = rng.random_range(0..json.len());
    let digit = json[at..].iter().position(u8::is_ascii_digit).map(|i| at + i);
    let quote = json[at..].iter().position(|b| *b == b'"').map(|i| at + i);
    let mut out = json.to_vec();
    match (rng.random_bool(0.5), digit, quote) {
        (true, Some(start), _) | (false, Some(start), None) => {
            let end = json[start..]
                .iter()
                .position(|b| !b.is_ascii_digit())
                .map_or(json.len(), |i| start + i);
            out.splice(start..end, fuzz::pick(rng, &NUMBERS).bytes());
        }
        (_, _, Some(start)) => {
            let end = json[start + 1..]
                .iter()
                .position(|b| *b == b'"')
                .map_or(json.len(), |i| start + 1 + i);
            let long = "x".repeat(rng.random_range(0..70_000usize));
            let value = *fuzz::pick(rng, &["", "\\u0000", "\\ud800", long.as_str()]);
            out.splice(start + 1..end, value.bytes());
        }
        _ => {}
    }
    out
}

#[test]
fn damaged_tokenizer_json_files_are_read_or_refused() {
    let seeds = pinned("/tokenizer.json", DAMAGED_JSON_BYTES);
    run(0x544b_0003, JSON_CASES, |rng| {
        let json = if rng.random_bool(0.5) {
            let seed = rng.random_range(0..seeds.len());
            json_damage(rng, &seeds[seed])
        } else {
            mutated(rng, &seeds, 4)
        };
        let cap = *fuzz::pick(rng, &[Cap::Graph, Cap::Capped, Cap::None]);
        bounded(json.len(), PER_BYTE, SLACK, "a damaged tokenizer.json", || {
            let Ok(config) = TokenizerConfig::from_json(&json, cap) else {
                return;
            };
            let Ok(t) = config.tokenizer(128) else {
                return;
            };
            let text = texts::random(rng, 256);
            t.encode(&text, &mut GraphScratch::new(), &mut Vec::new());
        });
    });
}
