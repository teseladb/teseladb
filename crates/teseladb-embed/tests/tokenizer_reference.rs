//! The four tokenizers of the level-1 list against their reference on 20,000 seeded texts (026 T063, FR-019,
//! SC-002).
//!
//! The texts come from `support/texts.rs` with the seed of the file; the reference's ids for each text and each model
//! are in `tests/data/tokenizer_ids.bin` (`support/reference.rs`), pinned by its SHA-256 in
//! `scripts/embed-vectors.sha256`. Every text is compared on its own: the ids, their count and whether the text was
//! cut. Each text is read in steps of a byte budget that changes from text to text, so the comparison checks too that
//! the ids do not depend on where a step stops (FR-028).
//!
//! Under Miri, which interprets every byte, the test reads the first [`MIRI_TEXTS`] texts with the pieces of the
//! vocabulary that they can reach; native runs keep every text and every piece.

mod support;

use support::model_data::ModelData;
use support::reference::{self, ReferenceFile};
use support::texts::{SEED, texts};
use teseladb_embed::tokenizer::stream::{Progress, Scratch, Tokenizer};

/// The file's path in the repository, as `scripts/embed-vectors.sha256` names it.
const PATH: &str = "crates/teseladb-embed/tests/data/tokenizer_ids.bin";
/// The texts of the file.
const TEXTS: usize = 20_000;
/// The texts the test reads under Miri.
const MIRI_TEXTS: usize = 3;
/// The records of the file, in its order: the four tokenizers of the list.
const RECORDS: [&str; 4] =
    ["unigram-capped", "wordpiece-capped", "wordpiece-multilingual", "wordpiece-english"];
/// Byte budgets of the steps, one per text in turn.
const BUDGETS: [usize; 6] = [usize::MAX, 1, 3, 7, 64, 500];

fn texts_read() -> usize {
    if cfg!(miri) { MIRI_TEXTS } else { TEXTS }
}

fn file() -> &'static ReferenceFile {
    reference::read(texts_read())
}

/// The ids of `text` read in steps of `budget` bytes, and whether it was cut.
fn tokenize(tokenizer: &Tokenizer<'_>, text: &str, budget: usize) -> (Vec<u32>, bool, usize) {
    let mut scratch = Scratch::new();
    let mut stream = tokenizer.stream(text, &mut scratch);
    let mut ids = Vec::new();
    loop {
        if let Progress::Done(summary) = stream.step(tokenizer, budget, &mut |id| ids.push(id)) {
            return (ids, summary.truncated, summary.tokens);
        }
    }
}

#[test]
fn the_file_is_the_pinned_one() {
    let pinned =
        reference::pinned(PATH).expect("a line for the file in scripts/embed-vectors.sha256");
    assert_eq!(pinned.len(), 64, "{pinned}");
    // Hashing the 7 MB under Miri takes longer than the whole gate; the native run checks it.
    if !cfg!(miri) {
        assert_eq!(reference::hex(&teseladb_hash::sha256(reference::DATA)), pinned);
    }
}

#[test]
fn the_texts_are_the_seeded_ones() {
    let file = file();
    assert_eq!(file.seed, SEED);
    assert_eq!(file.count, TEXTS);
    let names: Vec<&str> = file.models.iter().map(|m| m.data.name.as_str()).collect();
    assert_eq!(names, RECORDS);
    // Under Miri the generator runs for the texts the test reads, and the digest of all of them is the native run's.
    if cfg!(miri) {
        assert_eq!(texts(SEED).take(MIRI_TEXTS).count(), MIRI_TEXTS);
    } else {
        assert!(reference::texts_match(file, TEXTS));
    }
}

/// Every text gives the reference's ids, count and cut with `model`'s tokenizer.
fn matches_the_reference(file: &ReferenceFile, record: &str) {
    let model = file.models.iter().find(|m| m.data.name == record).unwrap();
    let texts: Vec<String> = texts(SEED).take(texts_read()).collect();
    let data: &ModelData = &model.data;
    let built = if cfg!(miri) {
        let normalized: Vec<String> = texts.iter().map(|t| data.normalize(t)).collect();
        data.build(|piece| normalized.iter().any(|n| data.reachable(piece, n)))
    } else {
        data.build(|_| true)
    };
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&built, &added);
    assert_eq!(model.answers.len(), texts.len());
    let mut differing = Vec::new();
    for (i, (text, answer)) in texts.iter().zip(&model.answers).enumerate() {
        let (ids, cut, count) = tokenize(&tokenizer, text, BUDGETS[i % BUDGETS.len()]);
        assert_eq!(count, ids.len(), "{record}: count of text {i}");
        if ids != answer.ids || cut != answer.cut {
            differing.push(format!(
                "text {i} {text:?}: ids {ids:?} cut {cut}, reference {:?} cut {}",
                answer.ids, answer.cut
            ));
        }
    }
    assert!(
        differing.is_empty(),
        "{record}: {} texts differ, the first: {}",
        differing.len(),
        differing[0]
    );
}

#[test]
fn unigram_capped_gives_the_reference_ids() {
    matches_the_reference(file(), RECORDS[0]);
}

#[test]
fn wordpiece_capped_gives_the_reference_ids() {
    matches_the_reference(file(), RECORDS[1]);
}

#[test]
fn wordpiece_multilingual_gives_the_reference_ids() {
    matches_the_reference(file(), RECORDS[2]);
}

#[test]
fn wordpiece_english_gives_the_reference_ids() {
    matches_the_reference(file(), RECORDS[3]);
}
