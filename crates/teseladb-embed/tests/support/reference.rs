//! `tests/data/tokenizer_ids.bin`: the ids the reference gives the seeded texts with each of the four tokenizers of
//! the level-1 list (026 T063, FR-019, SC-002), pinned in `scripts/embed-vectors.sha256`.
//!
//! The compatibility repository writes it (`embed/differential/tokenizer/ids_bin.py`) with
//! `embed/reference/static/run.sh`. It keeps no text: the texts are those of [`super::texts`] with the file's seed,
//! and their SHA-256 is in the file. Layout, little-endian: `TIDS`, version 1 (`u32`), the seed (`u64`), the count of
//! texts (`u32`), the SHA-256 of the texts written each as a `u32` length and its bytes (32 bytes), the count of
//! models (`u32`) and, per model, its record ([`super::model_data`]), the byte length of its ids (`u32`) and, per
//! text, `2 × ids + cut` and the ids, as unsigned LEB128.

use std::sync::OnceLock;

use super::model_data::{ModelData, Reader, read_model_pending};
use super::texts::texts;

/// The file, built in.
pub const DATA: &[u8] = include_bytes!("../data/tokenizer_ids.bin");
/// The list of pinned digests.
pub const PINS: &str = include_str!("../../../../scripts/embed-vectors.sha256");

const MAGIC: &[u8] = b"TIDS";
const VERSION: u32 = 1;

/// What the reference gave one text.
pub struct Answer {
    /// The ids.
    pub ids: Vec<u32>,
    /// Whether it cut the text.
    pub cut: bool,
}

/// One model with the reference's answers.
pub struct ReferenceModel {
    /// The model's tokenizer data.
    pub data: ModelData,
    /// The answers to the first texts, as many as were read.
    pub answers: Vec<Answer>,
}

/// The file, read.
pub struct ReferenceFile {
    /// The seed of the texts.
    pub seed: u64,
    /// The count of texts.
    pub count: usize,
    /// The SHA-256 of the texts.
    pub texts_digest: [u8; 32],
    /// The four models.
    pub models: Vec<ReferenceModel>,
}

/// Reads the file with the answers to the first `texts` texts of each model (all of them if it has fewer).
///
/// Natively each model has every piece of its record. Under Miri, where reading the 87,000 pieces of the four records
/// takes longer than the whole gate, each model keeps the pieces whose ids the answers read give and its unknown
/// token. Their ids do not change: WordPiece takes at each step the longest piece that matches, which is one of
/// those, and Unigram's best cut is made of them (the record carries the lowest score of the whole vocabulary).
///
/// A test program reads the file once, with the count of texts of its first call, which every call names.
pub fn read(texts: usize) -> &'static ReferenceFile {
    static FILE: OnceLock<(usize, ReferenceFile)> = OnceLock::new();
    let (read, file) = FILE.get_or_init(|| (texts, read_file(texts)));
    assert_eq!(*read, texts, "a test program reads one count of texts");
    file
}

fn read_file(texts: usize) -> ReferenceFile {
    let mut r = Reader::new(DATA);
    assert_eq!(r.take(4), MAGIC);
    assert_eq!(r.u32(), VERSION);
    let seed = r.u64();
    let count = r.u32() as usize;
    let texts_digest: [u8; 32] = r.take(32).try_into().unwrap();
    let models = (0..r.u32())
        .map(|_| {
            let pending = read_model_pending(&mut r);
            let len = r.u32() as usize;
            let mut section = Reader::new(r.take(len));
            let mut answers = Vec::new();
            for _ in 0..count.min(texts) {
                let head = section.varint();
                let ids = (0..head / 2).map(|_| section.varint() as u32).collect();
                answers.push(Answer { ids, cut: head % 2 == 1 });
            }
            assert!(texts < count || section.at_end(), "{}: bytes left in the ids", pending.name());
            let data = match cfg!(miri) {
                true => {
                    // A flag per id: one lookup per piece, where a set costs Miri a walk of its tree.
                    let ids = answers.iter().flat_map(|a| a.ids.iter().copied());
                    let used: Vec<u32> = ids.chain([pending.unk_id()]).collect();
                    let mut kept = vec![false; used.iter().max().map_or(0, |m| *m as usize + 1)];
                    for id in used {
                        kept[id as usize] = true;
                    }
                    pending.keep(|id| kept.get(id as usize).copied().unwrap_or(false))
                }
                false => pending.keep(|_| true),
            };
            ReferenceModel { data, answers }
        })
        .collect();
    assert!(r.at_end(), "bytes left after the models");
    ReferenceFile { seed, count, texts_digest, models }
}

/// Whether the first `count` seeded texts hash, written each as a `u32` length and its bytes, to the file's digest
/// of its texts: with `count` the file's count, the texts are the ones the reference read.
pub fn texts_match(file: &ReferenceFile, count: usize) -> bool {
    let mut framed = Vec::new();
    for text in texts(file.seed).take(count) {
        framed.extend_from_slice(&(text.len() as u32).to_le_bytes());
        framed.extend_from_slice(text.as_bytes());
    }
    teseladb_hash::sha256(&framed) == file.texts_digest
}

/// The SHA-256 that `scripts/embed-vectors.sha256` pins for `name`, if it has a line.
pub fn pinned(name: &str) -> Option<String> {
    PINS.lines().filter(|l| !l.starts_with('#')).find_map(|l| {
        let (digest, entry) = l.split_once(char::is_whitespace)?;
        (entry.trim() == name).then(|| digest.to_owned())
    })
}

/// Lowercase hexadecimal.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
