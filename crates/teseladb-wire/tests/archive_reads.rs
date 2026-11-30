//! 025 T157: the reads of a collection whose archive rule released a window (FR-063, FR-064, contract
//! `archive.md`). Once the compaction dropped the window's local copies, `find`, `aggregate`, `count`, `distinct`
//! and the reads by `_id` still give its documents, from the files; a store that does not answer fails only the
//! reads that need a file, with a retryable error; a collection without a rule takes the path it took before.

mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};
use teseladb_hlc::Hlc;
use teseladb_meta::archive::{ArchiveState, ManifestEntry};
use teseladb_meta::catalog::{CatalogCommand, Namespace};
use teseladb_wire::archive_reads::{ArchiveSides, FileRows, Released, ReleasedFile, point, scan};
use teseladb_wire::commands::Backend;
use teseladb_wire::commands::mutation::delete_entry_keys;
use teseladb_wire::commands::query::documents_of;
use teseladb_wire::error::CommandError;

const HOST_UNREACHABLE: i32 = 6;
/// The window the job released: dates below it went to the file.
const WINDOW: (i64, i64) = (0, 1_000);
const OBJECT: &str = "p/c/events/1.parquet";

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn run(m: &mut Mem, cmd: &str) -> Document {
    m.run("db", json(cmd))
}

fn ok(m: &mut Mem, cmd: &str) -> Document {
    let r = run(m, cmd);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd}: {r:?}");
    r
}

fn batch(r: &Document) -> Vec<Document> {
    match field(r, "cursor.firstBatch") {
        Value::Array(a) => a
            .iter()
            .map(|v| match v {
                Value::Document(d) => d.clone(),
                other => panic!("{other:?}"),
            })
            .collect(),
        other => panic!("{other:?}"),
    }
}

/// The `_id`s of `docs`, sorted: a collection's documents come in the order of their keys, not of their `_id`.
fn sorted_ids(docs: &[Document]) -> Vec<i32> {
    let mut out = ids(docs);
    out.sort_unstable();
    out
}

fn ids(docs: &[Document]) -> Vec<i32> {
    docs.iter()
        .map(|d| match d.get("_id") {
            Some(Value::Int32(i)) => *i,
            other => panic!("{other:?}"),
        })
        .collect()
}

/// Ten documents `_id` 1..=10 with `k` = `_id`: the first six dated inside [`WINDOW`], the others after it.
fn fill(m: &mut Mem, coll: &str) {
    ok(m, &format!(r#"{{"create":"{coll}"}}"#));
    ok(m, &format!(r#"{{"createIndexes":"{coll}","indexes":[{{"key":{{"k":1}},"name":"k_1"}}]}}"#));
    let docs: Vec<String> = (1..=10)
        .map(|i| {
            let at = if i <= 6 { i64::from(i) * 100 } else { 5_000 + i64::from(i) };
            format!(r#"{{"_id":{i},"k":{i},"at":{{"$date":{{"$numberLong":"{at}"}}}}}}"#)
        })
        .collect();
    ok(m, &format!(r#"{{"insert":"{coll}","documents":[{}]}}"#, docs.join(",")));
}

/// What the archive job and the compaction leave of collection `coll`: the window's documents in a file the
/// manifest names as released, their local copies gone.
fn release_window(m: &mut Mem, coll: &str) {
    ok(
        m,
        &format!(
            r#"{{"collMod":"{coll}","archive":{{"field":"at","afterSeconds":60,"release":true}}}}"#
        ),
    );
    let entry =
        m.catalog.get(&Namespace { db: "db".into(), coll: coll.into() }).expect("coll").clone();
    let span = documents_of(&entry);
    let mut state = ArchiveState { field: "at".into(), ..ArchiveState::default() };
    state.entries.insert(0, ManifestEntry { released: true, ..ManifestEntry::default() });
    let holds = Released::of(&state, false).expect("released");
    let moved: Vec<(Vec<u8>, Vec<u8>)> = m
        .data
        .range(span.0.clone()..span.1.clone())
        .filter(|(_, doc)| holds.holds(doc, WINDOW))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    assert_eq!(moved.len(), 6, "the window holds six documents");
    for (k, _) in &moved {
        m.data.remove(k);
    }
    m.archive_files.insert(OBJECT.into(), moved);
    let file = ManifestEntry {
        object: OBJECT.into(),
        span,
        window: WINDOW,
        mark: Hlc { physical: 5, logical: 0 },
        rows: 6,
        bytes: 1,
        released: true,
        ..ManifestEntry::default()
    };
    let cmd = CatalogCommand::ArchiveManifestAdd { collection: entry.id, entry: Box::new(file) };
    m.catalog_write(cmd).expect("entry added");
}

fn node() -> Mem {
    let mut m = Mem::new();
    m.archive_ready = true;
    m
}

#[test]
fn every_read_kind_still_returns_a_released_window_after_its_local_copies_are_dropped() {
    let mut m = node();
    fill(&mut m, "events");
    release_window(&mut m, "events");

    let all = ok(&mut m, r#"{"find":"events","filter":{}}"#);
    assert_eq!(sorted_ids(&batch(&all)), (1..=10).collect::<Vec<_>>());
    let old =
        ok(&mut m, r#"{"find":"events","filter":{"at":{"$lt":{"$date":{"$numberLong":"1000"}}}}}"#);
    assert_eq!(sorted_ids(&batch(&old)), vec![1, 2, 3, 4, 5, 6]);
    // A filter and a sort an index of `k` would serve: the files' documents have no entries in it.
    let by_k = ok(&mut m, r#"{"find":"events","filter":{"k":{"$gte":2}},"sort":{"k":-1}}"#);
    assert_eq!(ids(&batch(&by_k)), vec![10, 9, 8, 7, 6, 5, 4, 3, 2]);
    let hinted = ok(&mut m, r#"{"find":"events","filter":{"k":3}}"#);
    assert_eq!(ids(&batch(&hinted)), vec![3]);
    let by_id = ok(&mut m, r#"{"find":"events","filter":{"_id":4}}"#);
    assert_eq!(ids(&batch(&by_id)), vec![4]);
    let page = ok(&mut m, r#"{"find":"events","filter":{},"sort":{"_id":-1},"limit":3}"#);
    assert_eq!(ids(&batch(&page)), vec![10, 9, 8]);

    let count = ok(&mut m, r#"{"count":"events"}"#);
    assert_eq!(field(&count, "n"), &Value::Int32(10));
    let counted = ok(&mut m, r#"{"count":"events","query":{"k":{"$lte":3}}}"#);
    assert_eq!(field(&counted, "n"), &Value::Int32(3));
    let distinct = ok(&mut m, r#"{"distinct":"events","key":"k"}"#);
    let values: Vec<i32> = match field(&distinct, "values") {
        Value::Array(a) => a.iter().map(|v| if let Value::Int32(i) = v { *i } else { 0 }).collect(),
        other => panic!("{other:?}"),
    };
    assert_eq!(values, (1..=10).collect::<Vec<_>>());
    let sum = ok(
        &mut m,
        r#"{"aggregate":"events","pipeline":[{"$match":{"k":{"$gte":1}}},{"$group":{"_id":null,"s":{"$sum":"$k"},"n":{"$sum":1}}}],"cursor":{}}"#,
    );
    assert_eq!(field(&sum, "cursor.firstBatch.0.s"), &Value::Int32(55));
    assert_eq!(field(&sum, "cursor.firstBatch.0.n"), &Value::Int32(10));
    let counted = ok(&mut m, r#"{"aggregate":"events","pipeline":[{"$count":"n"}],"cursor":{}}"#);
    assert_eq!(field(&counted, "cursor.firstBatch.0.n"), &Value::Int32(10));
    assert!(m.archive_file_reads > 0, "the reads took the file");
}

#[test]
fn a_store_that_does_not_answer_fails_only_the_reads_that_need_a_file() {
    let mut m = node();
    fill(&mut m, "events");
    release_window(&mut m, "events");
    m.archive_store_down = true;

    let r = run(&mut m, r#"{"find":"events","filter":{}}"#);
    assert_eq!(field(&r, "code"), &Value::Int32(HOST_UNREACHABLE), "{r:?}");
    let r = run(&mut m, r#"{"find":"events","filter":{"_id":4}}"#);
    assert_eq!(field(&r, "code"), &Value::Int32(HOST_UNREACHABLE), "{r:?}");
    // A document still local is read without the store.
    let local = ok(&mut m, r#"{"find":"events","filter":{"_id":8}}"#);
    assert_eq!(ids(&batch(&local)), vec![8]);
}

#[test]
fn a_collection_without_a_rule_takes_the_old_path() {
    let mut m = node();
    fill(&mut m, "plain");
    fill(&mut m, "events");
    release_window(&mut m, "events");
    let reads = m.archive_reads;

    ok(&mut m, r#"{"find":"plain","filter":{}}"#);
    ok(&mut m, r#"{"find":"plain","filter":{"_id":4}}"#);
    ok(&mut m, r#"{"count":"plain"}"#);
    ok(&mut m, r#"{"distinct":"plain","key":"k"}"#);
    ok(&mut m, r#"{"aggregate":"plain","pipeline":[{"$count":"n"}],"cursor":{}}"#);
    assert_eq!(m.archive_reads, reads, "no read of the plain collection went through the archive");
    // Its planner still takes its index.
    let plain = ok(&mut m, r#"{"explain":{"find":"plain","filter":{"k":3}}}"#);
    assert!(format!("{plain:?}").contains("IXSCAN"), "{plain:?}");
    // The released collection's index reads go through the archive; the plain one's never did.
    let reads = m.archive_reads;
    ok(&mut m, r#"{"find":"plain","filter":{"k":{"$gte":2}},"sort":{"k":-1}}"#);
    assert_eq!(m.archive_reads, reads, "an index read of the plain collection took the old path");
}

/// contracts/archive.md, «Lecturas»: «un plan por índice se completa con … los ficheros
/// liberados». The files' documents have no local index entries once their window is cleaned;
/// the index reads take the entries an insert of each would write, so every index plan sees the
/// whole collection, its order and its bounds included.
#[test]
fn an_index_plan_is_completed_with_the_entries_of_the_released_files() {
    let mut m = node();
    fill(&mut m, "events");
    release_window(&mut m, "events");
    // What the cleanup leaves: the released documents' local entries deleted.
    let ns = Namespace { db: "db".into(), coll: "events".into() };
    let coll = m.catalog.get(&ns).expect("coll").clone();
    let indexes = teseladb_wire::commands::crud::index_rules(&mut m, &coll).expect("indexes");
    let rules =
        teseladb_wire::commands::crud::rules_of(&ns, &coll, true, None, indexes).expect("rules");
    let moved = m.archive_files[OBJECT].clone();
    let mut removed = 0;
    for (key, doc) in &moved {
        let raw = teseladb_keys::stored::raw(doc).expect("stored").as_bytes().to_vec();
        for entry in delete_entry_keys(&rules, key, &raw).expect("entries") {
            removed += usize::from(m.data.remove(&entry).is_some());
        }
    }
    assert_eq!(removed, moved.len(), "each released document had its `k` entry locally");

    let plan = ok(&mut m, r#"{"explain":{"find":"events","filter":{"k":3}}}"#);
    assert!(format!("{plan:?}").contains("IXSCAN"), "{plan:?}");
    let one = ok(&mut m, r#"{"find":"events","filter":{"k":3}}"#);
    assert_eq!(ids(&batch(&one)), vec![3]);
    let down = ok(&mut m, r#"{"find":"events","filter":{"k":{"$gte":2}},"sort":{"k":-1}}"#);
    assert_eq!(ids(&batch(&down)), vec![10, 9, 8, 7, 6, 5, 4, 3, 2]);
    let hinted =
        ok(&mut m, r#"{"find":"events","filter":{"k":{"$lte":4}},"hint":"k_1","sort":{"k":1}}"#);
    assert_eq!(ids(&batch(&hinted)), vec![1, 2, 3, 4]);
    let page = ok(&mut m, r#"{"find":"events","filter":{"k":{"$gt":0}},"sort":{"k":1},"limit":2}"#);
    assert_eq!(ids(&batch(&page)), vec![1, 2]);
    let counted = ok(&mut m, r#"{"count":"events","query":{"k":{"$gte":5,"$lt":9}}}"#);
    assert_eq!(field(&counted, "n"), &Value::Int32(4));
    // A document written over a released one owns its key: the file's entry for the old one is
    // no match any more (the range lets such a write through once the window's entries are
    // cleared; here it is put in place directly).
    let key = |id: i32| {
        let coll = m.catalog.get(&Namespace { db: "db".into(), coll: "events".into() }).cloned();
        let coll = coll.expect("coll");
        teseladb_keys::KeyBuilder::document(
            coll.tenant,
            coll.id,
            teseladb_bson::RawValue::Int32(id),
        )
        .as_bytes()
        .to_vec()
    };
    let two = key(2);
    let again = doc(&[("_id", Value::Int32(2)), ("k", Value::Int32(20))]).to_bytes().expect("bson");
    m.data.insert(two, again);
    let gone = ok(&mut m, r#"{"find":"events","filter":{"k":2},"hint":"k_1"}"#);
    assert_eq!(ids(&batch(&gone)), Vec::<i32>::new(), "{gone:?}");
}

// The union of the local side and the files, on its own.

fn key(i: u8) -> Vec<u8> {
    vec![b'k', i]
}

/// A stored document dated `at`.
fn dated(at: i64) -> Vec<u8> {
    doc(&[("at", Value::DateTime(at))]).to_bytes().expect("bson")
}

struct Fake {
    local: BTreeMap<Vec<u8>, Vec<u8>>,
    files: BTreeMap<String, Vec<(Vec<u8>, Vec<u8>)>>,
    file_reads: Rc<RefCell<usize>>,
    /// The keys the files' Bloom filters admit; `None`: the files have no filter.
    admits: Option<Vec<Vec<u8>>>,
}

impl ArchiveSides for Fake {
    fn local(
        &mut self,
        (start, end): (&[u8], &[u8]),
        limit: usize,
        backward: bool,
    ) -> Result<Vec<(Vec<u8>, Vec<u8>)>, CommandError> {
        let rows =
            self.local.range(start.to_vec()..end.to_vec()).map(|(k, v)| (k.clone(), v.clone()));
        Ok(match backward {
            true => rows.rev().take(limit).collect(),
            false => rows.take(limit).collect(),
        })
    }

    fn file_rows(&mut self, file: &ReleasedFile) -> Result<FileRows, CommandError> {
        *self.file_reads.borrow_mut() += 1;
        Ok(std::sync::Arc::new(self.files[&file.object].clone()))
    }

    fn may_hold(&mut self, _file: &ReleasedFile, key: &[u8]) -> Result<bool, CommandError> {
        Ok(self.admits.as_ref().is_none_or(|keys| keys.iter().any(|k| k == key)))
    }
}

/// Keys 1..=9: the odd ones dated inside the window, in the file and (the first three) still local too; the even
/// ones local and later.
fn fake() -> (Fake, Released) {
    let mut local = BTreeMap::new();
    let mut file = Vec::new();
    for i in 1..=9u8 {
        match i % 2 {
            1 => {
                file.push((key(i), dated(i64::from(i))));
                if i <= 5 {
                    local.insert(key(i), dated(i64::from(i)));
                }
            }
            _ => {
                local.insert(key(i), dated(5_000));
            }
        }
    }
    let files = BTreeMap::from([("f".to_owned(), file)]);
    let released = Released {
        field: "at".into(),
        bucketed: false,
        files: vec![ReleasedFile {
            object: "f".into(),
            span: (key(0), Vec::new()),
            window: WINDOW,
            mark: Hlc { physical: 10, logical: 0 },
            bytes: 1,
            rows: 0,
            checksum: 0,
        }],
    };
    (Fake { local, files, file_reads: Rc::default(), admits: None }, released)
}

fn keys(rows: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    rows.iter().map(|(k, _)| k[1]).collect()
}

#[test]
fn a_scan_merges_the_files_in_key_order_each_key_once_in_both_directions_and_by_parts() {
    let (mut sides, released) = fake();
    let (start, end) = (key(0), key(100));
    for limit in [1, 2, 3, 4, 9, 100] {
        let fwd = scan(&mut sides, &released, None, (&start, &end, limit), false).expect("scan");
        let want: Vec<u8> = (1..=9).take(limit).collect();
        assert_eq!(keys(&fwd), want, "forward, limit {limit}");
        let back = scan(&mut sides, &released, None, (&start, &end, limit), true).expect("scan");
        let want: Vec<u8> = (1..=9).rev().take(limit).collect();
        assert_eq!(keys(&back), want, "backward, limit {limit}");
    }
    // A reader that goes on from the last key it got sees every key once.
    let mut from = start.clone();
    let mut seen = Vec::new();
    loop {
        let part = scan(&mut sides, &released, None, (&from, &end, 2), false).expect("scan");
        let Some((last, _)) = part.last() else { break };
        from = [last.as_slice(), &[0]].concat();
        seen.extend(keys(&part));
    }
    assert_eq!(seen, (1..=9).collect::<Vec<_>>());
}

#[test]
fn a_read_below_the_files_mark_takes_only_the_local_documents() {
    let (mut sides, released) = fake();
    let reads = Rc::clone(&sides.file_reads);
    let below = Some(Hlc { physical: 9, logical: 0 });
    let rows = scan(&mut sides, &released, below, (&key(0), &key(100), 100), false).expect("scan");
    assert_eq!(keys(&rows), vec![1, 2, 3, 4, 5, 6, 8]);
    assert_eq!(point(&mut sides, &released, below, &key(7)).expect("point"), None);
    assert_eq!(*reads.borrow(), 0, "no file read");
}

#[test]
fn a_point_read_takes_the_local_document_first_and_a_file_only_without_one() {
    let (mut sides, released) = fake();
    let reads = Rc::clone(&sides.file_reads);
    assert_eq!(point(&mut sides, &released, None, &key(4)).expect("point"), Some(dated(5_000)));
    assert_eq!(*reads.borrow(), 0, "a later local document needs no file");
    assert_eq!(point(&mut sides, &released, None, &key(7)).expect("point"), Some(dated(7)));
    assert_eq!(point(&mut sides, &released, None, &key(3)).expect("point"), Some(dated(3)));
    assert_eq!(point(&mut sides, &released, None, &key(50)).expect("point"), None);
}

#[test]
fn a_point_read_reads_only_the_files_whose_bloom_filter_admits_its_key() {
    let (mut sides, released) = fake();
    let reads = Rc::clone(&sides.file_reads);
    // The filter admits the keys the file holds, and none other.
    sides.admits = Some(vec![key(1), key(3), key(5), key(7), key(9)]);
    assert_eq!(point(&mut sides, &released, None, &key(50)).expect("point"), None);
    assert_eq!(*reads.borrow(), 0, "a key the filter rules out reads no file");
    assert_eq!(point(&mut sides, &released, None, &key(7)).expect("point"), Some(dated(7)));
    assert_eq!(*reads.borrow(), 1, "a key it admits reads the file");
}

#[test]
fn a_bucket_is_hidden_by_the_window_of_its_last_measurement() {
    let released = Released { field: "t".into(), bucketed: true, files: Vec::new() };
    let bucket = |min: i64, max: i64| {
        let control = Document::new()
            .with("min", Document::new().with("t", Value::DateTime(min)))
            .with("max", Document::new().with("t", Value::DateTime(max)));
        Document::new().with("control", control).to_bytes().expect("bson")
    };
    assert!(released.holds(&bucket(10, 20), WINDOW));
    assert!(!released.holds(&bucket(10, 2_000), WINDOW));
    // Its first measurement in an earlier window: it is this window's, as the job archived it.
    assert!(released.holds(&bucket(-50, 20), WINDOW));
    assert!(!released.holds(&dated(10), WINDOW), "a measurement is no bucket");
}
