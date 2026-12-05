//! The float32 vectors of 5,000 seeded texts, the same bits with every kernel of the static model and on every
//! architecture (026 T075, FR-026, FR-027, SC-003, `contracts/static-model.md`).
//!
//! Each of the four tokenizers of the level-1 list cuts the first 5,000 texts of `support/texts.rs` (their ids are
//! checked against the reference's, `tests/data/tokenizer_ids.bin`), and a test table gives each id a row and a
//! weight drawn from SplitMix64 of the id, with the dimensions and the normalization of the model the tokenizer comes
//! from. The vectors of every text, with each kernel the CPU has ([`RowSums::available`]), hash to the SHA-256 that
//! `scripts/embed-vectors.sha256` pins as `vectors/<record>/<texts>`: the first three texts and all 5,000. The weights
//! of the models of the list are not in the repository, so the table is a fixed test one; the arithmetic it goes
//! through is the model's.
//!
//! `TESELADB_EXPECT_ROW_SUMS` (as in `row_sums.rs`) names kernels that have to be among those run, so that a gate
//! cannot pass without them: `scripts/test-x86_64.sh` asks for SSE2 and AVX2 and `scripts/test-linux.sh` for NEON on
//! AArch64. Under Miri the test runs the first three texts with the pieces of the vocabulary they can reach.

mod support;

use std::collections::BTreeMap;

use support::model_data::{Built, ModelData};
use support::reference::{self, ReferenceModel};
use support::texts::{SEED, texts};
use teseladb_embed::static_model::job::{JobProgress, StaticJob};
use teseladb_embed::static_model::kernels::RowSums;
use teseladb_embed::static_model::{StaticTableView, embed};
use teseladb_embed::tokenizer::stream::Scratch;

/// The texts of the test.
const TEXTS: usize = 5_000;
/// The texts of the short pin, the ones Miri runs.
const SHORT: usize = 3;
const EXPECTED: &str = "TESELADB_EXPECT_ROW_SUMS";

/// The table of each record: its dimensions, whether it normalizes and its scale (research.md R2: the two capped
/// models give a normalized vector, the two others the mean).
const TABLES: [(&str, usize, bool, f32); 4] = [
    ("unigram-capped", 256, true, 1.0),
    ("wordpiece-capped", 512, true, 1.0),
    ("wordpiece-multilingual", 1024, false, 37.25),
    ("wordpiece-english", 1024, false, 101.5),
];

fn splitmix(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// A test table with one row per id that the texts use, in the order of the ids, and the tokens of each text as rows
/// of it.
struct Table {
    rows: Vec<i8>,
    weights: Vec<u8>,
    tokens: Vec<Vec<u32>>,
}

fn table(ids: &[Vec<u32>], dims: usize) -> Table {
    let mut index = BTreeMap::new();
    for &id in ids.iter().flatten() {
        index.insert(id, 0u32);
    }
    let mut rows = Vec::with_capacity(index.len() * dims);
    let mut weights = Vec::with_capacity(index.len());
    for (row, (&id, slot)) in index.iter_mut().enumerate() {
        *slot = row as u32;
        let seed = u64::from(id) << 16;
        // A value in [-127, 127] per dimension and a weight in [0, 255], 0 included.
        rows.extend((0..dims as u64).map(|d| ((splitmix(seed | d) % 255) as i16 - 127) as i8));
        weights.push((splitmix(!seed) % 256) as u8);
    }
    let tokens = ids.iter().map(|t| t.iter().map(|id| index[id]).collect()).collect();
    Table { rows, weights, tokens }
}

/// The model's vocabulary: all of its pieces, or under Miri those the texts can reach.
fn built(data: &ModelData, texts: &[String]) -> Built {
    if cfg!(miri) {
        let normalized: Vec<String> = texts.iter().map(|t| data.normalize(t)).collect();
        data.build(|piece| normalized.iter().any(|n| data.reachable(piece, n)))
    } else {
        data.build(|_| true)
    }
}

/// The ids our tokenizer gives the texts, checked against the reference's.
fn ids(model: &ReferenceModel, texts: &[String]) -> Vec<Vec<u32>> {
    let data: &ModelData = &model.data;
    let built = built(data, texts);
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&built, &added);
    let mut scratch = Scratch::new();
    texts
        .iter()
        .zip(&model.answers)
        .map(|(text, answer)| {
            let mut ids = Vec::new();
            let summary = tokenizer.encode(text, &mut scratch, &mut ids);
            assert_eq!((&ids, summary.truncated), (&answer.ids, answer.cut), "{}", data.name);
            ids
        })
        .collect()
}

/// The SHA-256 of the vectors of the first `count` texts: per text a `u32` with its dimensions (0 when it has no
/// vector) and its float32 values, little-endian.
fn digest(
    view: &StaticTableView<'_>,
    tokens: &[Vec<u32>],
    count: usize,
    kernel: RowSums,
) -> String {
    let mut bytes = Vec::new();
    for t in &tokens[..count] {
        match embed(view, t, kernel).unwrap() {
            Some(v) => {
                bytes.extend_from_slice(&(v.len() as u32).to_le_bytes());
                for x in v {
                    bytes.extend_from_slice(&x.to_le_bytes());
                }
            }
            None => bytes.extend_from_slice(&0u32.to_le_bytes()),
        }
    }
    reference::hex(&teseladb_hash::sha256(&bytes))
}

/// The kernels of `TESELADB_EXPECT_ROW_SUMS` are among those the test runs.
fn expected_kernels_run(run: &[&str]) {
    let Ok(expected) = std::env::var(EXPECTED) else {
        return;
    };
    for name in expected.split(',').map(str::trim).filter(|n| !n.is_empty()) {
        assert!(run.contains(&name), "the {name} kernel did not run, only {run:?}");
    }
}

fn vectors_match_the_pins(record: &str) {
    let count = if cfg!(miri) { SHORT } else { TEXTS };
    let file = reference::read(count);
    assert_eq!(file.seed, SEED);
    assert!(file.count >= TEXTS);
    // The texts are those the reference read (the native run checks all of them; Miri, the generator only).
    assert!(cfg!(miri) || reference::texts_match(file, file.count));
    let model = file.models.iter().find(|m| m.data.name == record).unwrap();
    let texts: Vec<String> = texts(SEED).take(count).collect();
    let (_, dims, normalize, scale) = TABLES.into_iter().find(|t| t.0 == record).unwrap();
    let table = table(&ids(model, &texts), dims);
    let view = StaticTableView::new(&table.rows, &table.weights, dims, scale, normalize).unwrap();
    let kernels = RowSums::available();
    let names: Vec<&str> = kernels.iter().map(|k| k.name()).collect();
    expected_kernels_run(&names);
    let sizes: &[usize] = if cfg!(miri) { &[SHORT] } else { &[SHORT, TEXTS] };
    for &n in sizes {
        let name = format!("vectors/{record}/{n}");
        let scalar = digest(&view, &table.tokens, n, RowSums::scalar());
        for &kernel in &kernels {
            let got = digest(&view, &table.tokens, n, kernel);
            assert_eq!(got, scalar, "{name}: the {} kernel and the scalar one", kernel.name());
        }
        assert_eq!(reference::pinned(&name), Some(scalar), "{name}");
    }
}

#[test]
fn unigram_capped_vectors_are_the_pinned_bits() {
    vectors_match_the_pins(TABLES[0].0);
}

#[test]
fn wordpiece_capped_vectors_are_the_pinned_bits() {
    vectors_match_the_pins(TABLES[1].0);
}

#[test]
fn wordpiece_multilingual_vectors_are_the_pinned_bits() {
    vectors_match_the_pins(TABLES[2].0);
}

#[test]
fn wordpiece_english_vectors_are_the_pinned_bits() {
    vectors_match_the_pins(TABLES[3].0);
}

/// Dimensions of the table of the job's test, which has a row for every id of the vocabulary.
const JOB_DIMS: usize = 8;
/// Token budgets of the job's steps, one per text in turn.
const JOB_BUDGETS: [u32; 4] = [1, 7, 64, u32::MAX];

/// Values drawn in a run of 509, a prime, under Miri.
const MIRI_DRAWN: usize = 509;

/// `n` values `draw` gives their index. Under Miri, where drawing the 244,000 values of a table of 30,522 rows takes
/// minutes, the first [`MIRI_DRAWN`] repeat: the job and the whole text read the same table either way.
fn drawn<T: Copy>(n: usize, draw: impl Fn(u64) -> T) -> Vec<T> {
    let run = if cfg!(miri) { n.min(MIRI_DRAWN) } else { n };
    let first: Vec<T> = (0..run as u64).map(draw).collect();
    let mut all = first.repeat(n.div_ceil(run.max(1)));
    all.truncate(n);
    all
}

/// 026 T076: the embedding job, run in steps over the real tokenizers with each kernel, gives every text the vector
/// of its whole ids.
fn job_matches_the_whole_text(record: &str) {
    let count = if cfg!(miri) { SHORT } else { TEXTS };
    let file = reference::read(count);
    let model = file.models.iter().find(|m| m.data.name == record).unwrap();
    let data = &model.data;
    let texts: Vec<String> = texts(SEED).take(count).collect();
    let built = built(data, &texts);
    let added = data.added_tokens();
    let tokenizer = data.tokenizer(&built, &added);
    let ids = ids(model, &texts);
    let most = data.pieces.iter().map(|p| p.1).chain(data.added.iter().map(|a| a.1)).max();
    let rows = most.unwrap() as usize + 1;
    let values: Vec<i8> = drawn(rows * JOB_DIMS, |i| ((splitmix(i) % 255) as i16 - 127) as i8);
    let weights: Vec<u8> = drawn(rows, |i| (splitmix(!i) % 256) as u8);
    let (_, _, normalize, scale) = TABLES.into_iter().find(|t| t.0 == record).unwrap();
    let view = StaticTableView::new(&values, &weights, JOB_DIMS, scale, normalize).unwrap();
    let mut out = Vec::new();
    for kernel in RowSums::available() {
        let mut job = StaticJob::new(tokenizer, view, kernel);
        for (i, (text, text_ids)) in texts.iter().zip(&ids).enumerate() {
            job.start();
            let budget = JOB_BUDGETS[i % JOB_BUDGETS.len()];
            while job.step(text, budget) == JobProgress::More {}
            let some = job.finish(&mut out);
            let expected = embed(&view, text_ids, RowSums::scalar()).unwrap();
            assert_eq!(some.then_some(&out), expected.as_ref(), "{record}, text {i}");
            assert_eq!(job.tokens(), text_ids.len() as u64, "{record}, text {i}");
            assert_eq!(job.clipped(), model.answers[i].cut, "{record}, text {i}");
        }
    }
}

#[test]
fn the_job_gives_the_vector_of_the_whole_text_with_any_budget() {
    // Under Miri the smallest vocabulary only: its table has a row for each of its 30,522 ids.
    let records: &[&str] = if cfg!(miri) { &[TABLES[3].0] } else { &TABLES.map(|t| t.0) };
    for record in records {
        job_matches_the_whole_text(record);
    }
}
