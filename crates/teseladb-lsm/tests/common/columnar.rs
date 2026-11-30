//! Columnar scans checked against the rows, shared by the tests of the column pieces of 025
//! FR-058.

use std::path::PathBuf;
use std::sync::Arc;

use teseladb_bson::{RawDoc, RawValue, Value};
use teseladb_keys::KeyBuilder;
use teseladb_keys::columns::path_key;
use teseladb_lsm::{ColumnStep, Lsm, Step};
use teseladb_raftlog::{Disk, MemDisk};
use teseladb_types::Nanos;

use super::ts;

/// The keys of collection 7 of database 1.
pub fn span() -> (Vec<u8>, Vec<u8>) {
    let (s, e) = (KeyBuilder::collection_start(1, 7), KeyBuilder::collection_end(1, 7));
    (s.as_bytes().to_vec(), e.as_bytes().to_vec())
}

/// What path `path` names in stored document `stored`: the value where each step before the
/// last is a document that holds the next.
pub fn at_path(stored: &[u8], path: &[&str]) -> Option<Value> {
    let mut d = RawDoc::from_bytes(&stored[1..]).unwrap();
    let (last, steps) = path.split_last().unwrap();
    for step in steps {
        match d.get(step)? {
            RawValue::Document(inner) => d = inner,
            _ => return None,
        }
    }
    d.get(last).map(Value::from)
}

/// The documents of the collection, newest versions, as the scan of the rows gives them.
pub fn rows(lsm: &mut Lsm, disk: &mut MemDisk) -> Vec<(Vec<u8>, Vec<u8>)> {
    let (start, end) = span();
    let mut s = lsm.view().scan(&start, &end, ts(1 << 40, 0));
    let mut out = Vec::new();
    loop {
        match s.next(lsm) {
            Step::Item(i) => out.push((i.key, i.value.to_vec())),
            Step::Miss(_) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            Step::Done => return out,
            Step::Failed(e) => panic!("{e}"),
        }
    }
}

/// Scans asking for the columns of `paths`, checks each batch against the rows and gives the
/// documents that came in batches.
pub fn batched(lsm: &mut Lsm, disk: &mut MemDisk, paths: &[&[&str]]) -> usize {
    let all = rows(lsm, disk);
    let (start, end) = span();
    let want: Arc<[String]> = paths.iter().map(|p| path_key(p)).collect();
    let mut s = lsm.view().scan(&start, &end, ts(1 << 40, 0)).with_columns(want.clone());
    let (mut at, mut batched) = (0, 0);
    loop {
        match s.next_columns(lsm, None) {
            ColumnStep::Step(Step::Item(i)) => {
                assert_eq!(i.key, all[at].0, "row {at}");
                at += 1;
            }
            ColumnStep::Step(Step::Miss(_)) => {
                lsm.run_io(disk, Nanos::ZERO);
            }
            ColumnStep::Step(Step::Done) => break,
            ColumnStep::Step(Step::Failed(e)) => panic!("{e}"),
            ColumnStep::Columns(c) => {
                let view = c.view();
                for (path, key) in paths.iter().zip(want.iter()) {
                    let cells = view.cells(key).expect("a batch gives every path asked for");
                    for (j, cell) in cells.enumerate() {
                        let expected = at_path(&all[at + j].1, path);
                        assert_eq!(cell.map(Value::from), expected, "{path:?} of row {}", at + j);
                    }
                }
                at += c.docs;
                batched += c.docs;
                assert_eq!(c.last, all[at - 1].0);
            }
        }
    }
    assert_eq!(at, all.len(), "every row");
    batched
}

/// The bytes of every data file of `disk`, by name.
pub fn files(disk: &mut MemDisk) -> Vec<(PathBuf, Vec<u8>)> {
    let mut names = disk.list("core-00/lsm".as_ref()).unwrap();
    names.retain(|p| p.extension().is_some_and(|e| e == "sst"));
    names.sort();
    names.into_iter().map(|p| (p.clone(), disk.read_all(&p).unwrap())).collect()
}
