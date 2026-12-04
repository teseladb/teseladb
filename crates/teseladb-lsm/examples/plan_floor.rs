//! What the plan of a scan with a filter costs a statement that reads a table in parts (025 campaign, 0.3.0).
//!
//! A collection of 400,000 documents in one file, some thousands of data blocks, read as a statement reads a
//! table: a scan for each part of 8,192 documents, from where the part before ended to the end of the
//! collection. Each part is read without a filter and with one that rules no block out; what the second takes
//! over the first is its plan, which looks for the blocks of the file over its span and at the zones of those of
//! the piece it plans, and what asking the zones of each block it reads costs. A part that gives one document
//! leaves the plan almost alone. The plan was 20.7 % of the CPU of a filtered scan of ten million rows and 9.3 % of an
//! aggregation of as many (profiled pass `g9-all`).
//!
//! ```text
//! cargo run --release -p teseladb-lsm --example plan_floor
//! ```

use std::time::Instant;

use teseladb_bson::{Document, RawValue};
use teseladb_keys::zone::Zones;
use teseladb_keys::{Hlc, KeyBuilder};
use teseladb_lsm::{DOCUMENT_VALUE, Lsm, LsmConfig, Step};
use teseladb_raftlog::MemDisk;
use teseladb_types::{GroupId, Nanos};

const DOCS: i32 = 400_000;
const PART: usize = 8192;
const ROUNDS: usize = 5;

fn main() {
    let mut disk = MemDisk::new();
    let cfg = LsmConfig {
        dir: "core-00/lsm".into(),
        memtable_bytes: 256 << 20,
        cache_bytes: 1 << 30,
        ..LsmConfig::default()
    };
    let mut lsm = Lsm::recover(&cfg, &mut disk).expect("recovery").0;
    let mut keys: Vec<Vec<u8>> = (0..DOCS)
        .map(|i| KeyBuilder::document(1, 7, RawValue::Int32(i)).as_bytes().to_vec())
        .collect();
    keys.sort();
    for (rank, key) in keys.iter().enumerate() {
        let document = Document::new().with("a", rank as i32).with("pad", "p".repeat(60));
        let value = [&[DOCUMENT_VALUE][..], &document.to_bytes().expect("a document")].concat();
        lsm.put(GroupId(1), rank as u64 + 1, key, Hlc { physical: 10, logical: 0 }, &value)
            .expect("put");
    }
    lsm.flush();
    lsm.run_io(&mut disk, Nanos::ZERO);
    let newest = Hlc { physical: u64::MAX >> 1, logical: 0 };
    let end = KeyBuilder::collection_end(1, 7);
    let every = |_: &dyn Zones| true;
    println!(
        "{DOCS} documents read in parts of {PART}, a scan a part; the fastest of {ROUNDS} runs"
    );
    // Each part as a scan from its first key to the end of the collection, which gives `docs` documents: one,
    // which leaves the opening of the scan and its plan, and all those of the part.
    for (name, docs) in [("one document of each part", 1), ("every document of each part", PART)] {
        let mut took = [0.0_f64; 2];
        let mut parts = 0;
        for (filtered, took) in [false, true].into_iter().zip(took.iter_mut()) {
            let mut best = f64::MAX;
            for _ in 0..ROUNDS {
                let began = Instant::now();
                parts = 0;
                for from in keys.iter().step_by(PART) {
                    let view = lsm.view();
                    let mut scan = view.scan(from, end.as_bytes(), newest);
                    let mut given = 0;
                    while given < docs {
                        let step = match filtered {
                            true => scan.next_pruned(&mut lsm, &every),
                            false => scan.next(&mut lsm),
                        };
                        match step {
                            Step::Item(_) => given += 1,
                            Step::Done => break,
                            Step::Miss(_) => {
                                lsm.run_io(&mut disk, Nanos::ZERO);
                            }
                            Step::Failed(e) => panic!("{e}"),
                        }
                    }
                    parts += 1;
                }
                best = best.min(began.elapsed().as_nanos() as f64 / f64::from(parts));
            }
            *took = best / 1e3;
        }
        println!(
            "   {name:<30} {:8.2} us a part without a filter, {:8.2} with one that rules no block out: \
             the plan {:6.2} us a part of {parts}",
            took[0],
            took[1],
            took[1] - took[0]
        );
    }
}
