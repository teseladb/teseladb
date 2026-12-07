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

/// The tokenizers of the level-2 models (026 T310, FR-020, SC-002): each `tokenizer.json` of the list, found by its
/// SHA-256 among the files `scripts/fetch-pinned.sh scripts/embed-weights.sha256` brings, read by the importer and run
/// as a graph model file carries it, gives the reference's ids of `tests/data/graph_tokenizer_ids.bin` for every
/// seeded text: the special tokens around the text and the cut at the model's maximum length. That file keeps no text
/// either; its layout is in `embed/differential/tokenizer/graph_diff.py` of the compatibility repository.
mod graph {
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;

    use super::support::model_data::Reader;
    use super::support::reference::{self, Answer};
    use super::support::texts::{SEED, texts};
    use super::texts_read;
    use teseladb_embed::convert::tokenizer::Cap;
    use teseladb_embed::import::TokenizerConfig;
    use teseladb_embed::tokenizer::graph::GraphScratch;

    /// The file's path in the repository, as `scripts/embed-vectors.sha256` names it.
    const PATH: &str = "crates/teseladb-embed/tests/data/graph_tokenizer_ids.bin";
    const DATA: &[u8] = include_bytes!("data/graph_tokenizer_ids.bin");
    const MAGIC: &[u8] = b"TGID";
    const VERSION: u32 = 1;
    /// The records of the file, in its order: one per `tokenizer.json` of the level-2 models.
    pub const RECORDS: [&str; 6] = [
        "wordpiece-uncased-a",
        "wordpiece-uncased-b",
        "wordpiece-uncased-c",
        "wordpiece-multilingual-uncased",
        "unigram-multilingual",
        "bpe-multilingual",
    ];

    struct Record {
        name: String,
        sha256: String,
        max_tokens: u32,
        answers: Vec<Answer>,
    }

    struct File {
        seed: u64,
        count: usize,
        texts_digest: [u8; 32],
        records: Vec<Record>,
    }

    fn file() -> &'static File {
        static FILE: OnceLock<File> = OnceLock::new();
        FILE.get_or_init(|| read(texts_read()))
    }

    fn read(texts: usize) -> File {
        let mut r = Reader::new(DATA);
        assert_eq!(r.take(4), MAGIC);
        assert_eq!(r.u32(), VERSION);
        let seed = r.u64();
        let count = r.u32() as usize;
        let texts_digest: [u8; 32] = r.take(32).try_into().unwrap();
        let records = (0..r.u32())
            .map(|_| {
                let len = r.u32() as usize;
                let name = String::from_utf8(r.take(len).to_vec()).unwrap();
                let sha256 = reference::hex(r.take(32));
                let max_tokens = r.u32();
                let len = r.u32() as usize;
                let mut section = Reader::new(r.take(len));
                let answers = (0..count.min(texts))
                    .map(|_| {
                        let head = section.varint();
                        let ids = (0..head / 2).map(|_| section.varint() as u32).collect();
                        Answer { ids, cut: head % 2 == 1 }
                    })
                    .collect();
                Record { name, sha256, max_tokens, answers }
            })
            .collect();
        assert!(r.at_end(), "bytes left after the records");
        File { seed, count, texts_digest, records }
    }

    /// Every file called `name` under `dir`.
    fn files_named(dir: &Path, name: &str, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                files_named(&path, name, out);
            } else if path.file_name().is_some_and(|n| n == name) {
                out.push(path);
            }
        }
    }

    /// The pinned `tokenizer.json` whose SHA-256 is `sha256`.
    fn pinned_tokenizer(sha256: &str) -> Vec<u8> {
        let mut paths = Vec::new();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../.tools/embed");
        files_named(&dir, "tokenizer.json", &mut paths);
        paths
            .iter()
            .filter_map(|p| std::fs::read(p).ok())
            .find(|bytes| reference::hex(&teseladb_hash::sha256(bytes)) == sha256)
            .unwrap_or_else(|| {
                panic!("no tokenizer.json of SHA-256 {sha256}; run scripts/fetch-pinned.sh scripts/embed-weights.sha256")
            })
    }

    #[test]
    fn the_file_is_the_pinned_one_of_the_seeded_texts() {
        let pinned =
            reference::pinned(PATH).expect("a line for the file in scripts/embed-vectors.sha256");
        if !cfg!(miri) {
            assert_eq!(reference::hex(&teseladb_hash::sha256(DATA)), pinned);
        }
        let file = file();
        assert_eq!((file.seed, file.count), (SEED, super::TEXTS));
        let names: Vec<&str> = file.records.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, RECORDS);
        if !cfg!(miri) {
            let mut framed = Vec::new();
            for text in texts(file.seed).take(file.count) {
                framed.extend_from_slice(&(text.len() as u32).to_le_bytes());
                framed.extend_from_slice(text.as_bytes());
            }
            assert_eq!(teseladb_hash::sha256(&framed), file.texts_digest);
        }
    }

    /// The ids and cut of each of `texts` with the tokenizer of `record`.
    pub fn encode_all(record: &str, texts: &[&str]) -> Vec<(Vec<u32>, bool)> {
        let r = file().records.iter().find(|r| r.name == record).unwrap();
        let json = pinned_tokenizer(&r.sha256);
        let config = TokenizerConfig::from_json(&json, Cap::Graph).expect("the importer reads it");
        let tokenizer = config.tokenizer(r.max_tokens).expect("the tokenizer builds");
        let mut scratch = GraphScratch::new();
        texts
            .iter()
            .map(|text| {
                let mut ids = Vec::new();
                let summary = tokenizer.encode(text, &mut scratch, &mut ids);
                (ids, summary.truncated)
            })
            .collect()
    }

    /// Every text gives the reference's ids and cut with the tokenizer of `record`.
    pub fn matches_the_reference(record: &str) {
        let r = file().records.iter().find(|r| r.name == record).unwrap();
        let json = pinned_tokenizer(&r.sha256);
        let config = TokenizerConfig::from_json(&json, Cap::Graph).expect("the importer reads it");
        let tokenizer = config.tokenizer(r.max_tokens).expect("the tokenizer builds");
        let mut scratch = GraphScratch::new();
        let mut differing = Vec::new();
        for (i, (text, answer)) in texts(SEED).zip(&r.answers).enumerate() {
            let mut ids = Vec::new();
            let summary = tokenizer.encode(&text, &mut scratch, &mut ids);
            if ids != answer.ids || summary.truncated != answer.cut {
                differing.push(format!(
                    "text {i} {text:?}: ids {ids:?} cut {}, reference {:?} cut {}",
                    summary.truncated, answer.ids, answer.cut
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
}

#[test]
fn graph_wordpiece_uncased_a_gives_the_reference_ids() {
    graph::matches_the_reference(graph::RECORDS[0]);
}

#[test]
fn graph_wordpiece_uncased_b_gives_the_reference_ids() {
    graph::matches_the_reference(graph::RECORDS[1]);
}

#[test]
fn graph_wordpiece_uncased_c_gives_the_reference_ids() {
    graph::matches_the_reference(graph::RECORDS[2]);
}

#[test]
fn graph_wordpiece_multilingual_gives_the_reference_ids() {
    graph::matches_the_reference(graph::RECORDS[3]);
}

#[test]
fn graph_unigram_multilingual_gives_the_reference_ids() {
    graph::matches_the_reference(graph::RECORDS[4]);
}

#[test]
fn graph_bpe_multilingual_gives_the_reference_ids() {
    graph::matches_the_reference(graph::RECORDS[5]);
}

/// A tokenizer that splits on white space before Metaspace cuts each word on its own, its paths starting at score 0
/// as the reference's are: carrying the previous word's best score changes the rounding of the sums, and with it
/// which of two cuts of equal pieces wins (the first text the full differential found to differ, reduced).
#[test]
fn graph_unigram_multilingual_cuts_each_word_from_zero() {
    let got = graph::encode_all(graph::RECORDS[4], &["i badan---------------"]);
    assert_eq!(got, [(vec![0, 17, 4407, 106115, 9, 195626, 2], false)]);
}

/// The six English corpus passages the full differential found to differ with the multilingual Unigram tokenizer
/// before each word was cut from score 0, with the reference's ids.
const UNIGRAM_WORDS_APART_PASSAGES: [(&str, &[u32]); 6] = [
    (
        "37. Jalta hai badan---------------------Razia Sultan",
        &[0, 4669, 5, 823, 8090, 1337, 4407, 106115, 9, 103428, 12248, 5320, 26672, 2],
    ),
    (
        r#"Local phone numbers in Brazil observe an eight-digit pattern ("nnnn-nnnn") for landlines and nine digits ("nnnnn-nnnn") for mobile phones. Mobile numbers share the same geographic area codes as landlines, but the first digit differentiates them. Landline numbers start with digits "2" through "5". Initial digits "6" through "9" are reserved for mobile numbers, but as of 2017 all mobile numbers in Brazil start with the digit "9". (There is an exception for some iDEN mobile lines operated by Nextel, which are eight digits long and start with "7".)"#,
        &[
            0, 24172, 24089, 101935, 23, 30089, 139999, 142, 136659, 9, 4803, 217, 103510, 24073,
            10713, 10713, 9, 10713, 10713, 18939, 100, 3551, 59801, 136, 300, 86, 153939, 7, 24073,
            10713, 19, 10713, 9, 10713, 10713, 18939, 100, 14288, 24089, 7, 5, 19745, 101935,
            12008, 70, 5701, 20787, 48461, 16128, 18151, 7, 237, 3551, 59801, 4, 1284, 70, 5117,
            153939, 99710, 63614, 2856, 5, 6557, 2256, 101935, 4034, 678, 153939, 7, 44, 304, 58,
            8305, 44, 758, 740, 360, 1890, 289, 153939, 7, 44, 910, 58, 8305, 44, 1126, 58, 621,
            70488, 100, 14288, 101935, 4, 1284, 237, 111, 505, 756, 14288, 101935, 23, 30089, 4034,
            678, 70, 153939, 44, 1126, 740, 15, 116959, 83, 142, 131527, 100, 3060, 17, 45854,
            14288, 124519, 160404, 71, 390, 4997, 583, 4, 3129, 621, 136659, 153939, 7, 4989, 136,
            4034, 678, 44, 966, 740, 16, 2,
        ],
    ),
    (
        r#"Noah at one time belonged to the group Tickle Tune Typhoon, and wrote the lyrics for some of their songs, including their theme. He later left the group to become a solo artist. In 1985, he released a movie entitled "In Search of the Wow Wow Wibble Woggle Wazzie Woodle Woo" ("WWWWWWW"), which was released throughout the U.S. The soundtrack to the video was a previous album by the same name. In 1990, Noah wrote and performed in the independent film "Daredreamer"."#,
        &[
            0, 438, 1366, 99, 1632, 1733, 186, 10617, 297, 47, 70, 21115, 133552, 8828, 1371, 86,
            33417, 497, 191, 4, 136, 54397, 70, 68944, 100, 3060, 111, 2363, 52336, 4, 26719, 2363,
            73986, 5, 1529, 14432, 25737, 70, 21115, 47, 24209, 10, 2639, 22104, 5, 360, 20231, 4,
            764, 121447, 10, 14277, 233234, 44, 4153, 33086, 111, 70, 53505, 53505, 5140, 73163,
            13787, 129384, 198550, 5556, 39076, 133, 89568, 58, 24073, 95162, 95162, 1456, 95162,
            74054, 3129, 509, 121447, 87420, 70, 345, 5, 294, 5, 581, 217148, 47, 70, 1202, 509,
            10, 96362, 7156, 390, 70, 5701, 9351, 5, 360, 11704, 4, 438, 1366, 54397, 136, 51339,
            297, 23, 70, 41371, 1346, 44, 62051, 297, 1283, 1991, 740, 2,
        ],
    ),
    (
        r#"Until 2005, some localities still used a seven-digit local number ("nnn-nnnn"). Until the 1990s, there were also certain regions with three-digit area codes and five- ("n-nnnn") or six-digit ("nn-nnnn") phone numbers. Even shorter numbers used to exist in previous decades, especially in small towns and before direct distance dialing became universal."#,
        &[
            0, 992, 3675, 73584, 3060, 39861, 2449, 7464, 11814, 10, 59671, 9, 4803, 217, 4000,
            14012, 24073, 10713, 19, 9, 10713, 10713, 51029, 992, 3675, 70, 11704, 7, 4, 2685,
            3542, 2843, 24233, 10776, 7, 678, 17262, 9, 4803, 217, 16128, 18151, 7, 136, 43606, 9,
            24073, 19, 9, 10713, 10713, 18939, 707, 37195, 9, 4803, 217, 24073, 10713, 9, 10713,
            10713, 18939, 24089, 101935, 5, 31267, 16610, 56, 101935, 11814, 47, 32316, 23, 96362,
            8, 23662, 7, 4, 41866, 23, 19336, 59444, 7, 136, 8108, 8951, 62488, 879, 2069, 100512,
            32813, 5, 2,
        ],
    ),
    (
        r#"Motorcycles are numbered in the same series as cars, but with the letters and numbers group transposed ("nnn XXX")."#,
        &[
            0, 15366, 75457, 7, 621, 14012, 297, 23, 70, 5701, 36549, 237, 2258, 7, 4, 1284, 678,
            70, 120820, 136, 101935, 21115, 3900, 144429, 24073, 10713, 19, 44585, 51029, 2,
        ],
    ),
    (
        "In 2013 after the Saradha Group financial scandal it was again bought by Kalom Welfare Association.\nnews editor-----ZAIDUL HAQUE\nSAHITYA EDITOR-------SHAFIQUL ISLAM",
        &[
            0, 360, 1210, 7103, 70, 13156, 5236, 10760, 53477, 98881, 442, 509, 13438, 123997, 390,
            50744, 39, 30982, 44937, 56187, 5, 7123, 30391, 106115, 9, 27008, 7146, 11176, 11666,
            53966, 170718, 63823, 284, 172864, 24638, 9, 110405, 67619, 22724, 2737, 11176, 129854,
            2,
        ],
    ),
];

#[test]
fn graph_unigram_multilingual_gives_the_reference_ids_of_the_six_passages() {
    let texts: Vec<&str> = UNIGRAM_WORDS_APART_PASSAGES.iter().map(|(t, _)| *t).collect();
    let got = graph::encode_all(graph::RECORDS[4], &texts);
    for ((text, want), (ids, cut)) in UNIGRAM_WORDS_APART_PASSAGES.iter().zip(got) {
        assert_eq!((ids.as_slice(), cut), (*want, false), "{text:?}");
    }
}
