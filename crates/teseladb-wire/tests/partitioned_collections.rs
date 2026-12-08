//! Collections spread over partitions (003 FR-012, 009 FR-002, D-186): the same writes and reads
//! on a collection created with four partitions and on one created with one give the same
//! answers, in the same order where the command asks for one, and the partitioned one keeps its
//! documents and their index entries under its partitions' collection numbers.

mod common;

use std::collections::BTreeMap;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_keys::KeyParts;
use teseladb_wire::commands::{Ctx, Shared, run};
use teseladb_wire::ops::{Guarded, Op, op_type};

/// Runs `cmd` as the node runs a client's command: through the operation's guard, which sends
/// the reads of a collection spread over partitions to each of them.
fn guarded(m: &mut Mem, cmd: Document) -> Document {
    guarded_in(m, &Shared::default(), cmd)
}

/// [`guarded`] with the node's `shared` state, which keeps the cursors between two commands.
fn guarded_in(m: &mut Mem, shared: &Shared, cmd: Document) -> Document {
    let op = Op {
        conn: 1,
        client: None,
        metadata: None,
        app_name: None,
        op: op_type("command"),
        ns: "db.c".to_owned(),
        command: Document::new(),
        started_ms: 0,
        deadline_ms: None,
        killed: false,
        interrupt: None,
        user: None,
        tenant: 0,
        privileges: None,
        roles: None,
        desc: None,
        progress: None,
        metrics: None,
    };
    let id = teseladb_wire::commands::hot::of(shared).ops.begin(op);
    let mut g = Guarded::new(m, shared, id);
    let r = run(&mut Ctx { backend: &mut g, shared, db: "db", cmd: &cmd })
        .expect("a command of the module");
    match r {
        Ok(d) => d,
        Err(e) => e.to_document(),
    }
}

fn s(x: &str) -> Value {
    Value::from(x)
}

fn d(pairs: &[(&str, Value)]) -> Value {
    Value::Document(doc(pairs))
}

fn field_of(v: &Value, name: &str) -> Value {
    match v {
        Value::Document(d) => d.get(name).cloned().unwrap_or(Value::Null),
        other => panic!("not a document: {other:?}"),
    }
}

fn batch(r: &Document) -> Vec<Value> {
    match field(r, "cursor.firstBatch") {
        Value::Array(a) => a.clone(),
        other => panic!("no batch in {r:?}: {other:?}"),
    }
}

/// Creates collection `coll` spread over `parts` partitions, with an index on `v` and 3,000
/// documents: more than a scan reads at once, so the scans go on from where they stopped.
fn fill(m: &mut Mem, coll: &str, parts: u8) {
    fill_with(m, coll, parts, 3000);
}

/// [`fill`] with `n` documents.
fn fill_with(m: &mut Mem, coll: &str, parts: u8, n: i32) {
    m.partitions = parts;
    let r = guarded(m, doc(&[("create", s(coll))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m.partitions = 1;
    let index = d(&[("key", d(&[("v", 1.into())])), ("name", s("v_1"))]);
    // A catalog change, which does not read the partitions: as the module runs it alone.
    let r = m.run("db", doc(&[("createIndexes", s(coll)), ("indexes", Value::Array(vec![index]))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let docs: Vec<Value> = (0..n)
        .map(|i: i32| d(&[("_id", i.into()), ("v", (i % 17).into()), ("g", (i % 5).into())]))
        .collect();
    let r = guarded(m, doc(&[("insert", s(coll)), ("documents", Value::Array(docs))]));
    assert_eq!(field(&r, "n"), &Value::Int32(n), "{r:?}");
}

/// The answers of a battery of commands on `coll`.
fn answers(m: &mut Mem, coll: &str) -> Vec<Value> {
    let find = |m: &mut Mem, filter: Value, sort: Value, limit: i32| {
        let cmd = doc(&[
            ("find", s(coll)),
            ("filter", filter),
            ("sort", sort),
            ("limit", limit.into()),
            ("batchSize", 1000.into()),
        ]);
        Value::Array(batch(&guarded(m, cmd)))
    };
    let range = d(&[("v", d(&[("$gte", 3.into()), ("$lt", 9.into())]))]);
    let by_v = d(&[("v", 1.into()), ("_id", 1.into())]);
    let mut out = vec![
        find(m, d(&[("_id", 7.into())]), d(&[]), 0),
        find(m, range, by_v.clone(), 0),
        find(m, d(&[]), d(&[("_id", (-1).into())]), 10),
        find(m, d(&[("v", 5.into())]), d(&[("v", 1.into())]), 0),
    ];
    // A filter on a field without an index: every document examined, the accepted ones in
    // whatever order the scan reads them, compared by `_id`.
    let cmd = doc(&[
        ("find", s(coll)),
        ("filter", d(&[("g", 1.into()), ("v", d(&[("$lt", 4.into())]))])),
        ("projection", d(&[("_id", 1.into())])),
        ("batchSize", 100_000.into()),
    ]);
    let mut ids: Vec<i32> = batch(&guarded(m, cmd))
        .iter()
        .map(|d| match field_of(d, "_id") {
            Value::Int32(i) => i,
            other => panic!("{other:?}"),
        })
        .collect();
    ids.sort_unstable();
    out.push(Value::Array(ids.into_iter().map(Value::Int32).collect()));
    // An unordered insert over several partitions, two of its documents already there: the
    // others go in, and the errors name the two by their place in the command.
    let docs: Vec<Value> = [5000, 7, 5001, 5002, 11, 5003]
        .into_iter()
        .map(|i: i32| d(&[("_id", i.into()), ("v", 1.into()), ("g", 9.into())]))
        .collect();
    let cmd =
        doc(&[("insert", s(coll)), ("documents", Value::Array(docs)), ("ordered", false.into())]);
    let r = guarded(m, cmd);
    out.push(field(&r, "n").clone());
    let places: Vec<Value> = match r.get("writeErrors") {
        Some(Value::Array(e)) => e.iter().map(|x| field_of(x, "index")).collect(),
        other => panic!("no write errors: {other:?}"),
    };
    out.push(Value::Array(places));
    let count = guarded(m, doc(&[("count", s(coll)), ("query", d(&[("g", 2.into())]))]));
    out.push(field(&count, "n").clone());
    let group = d(&[("$group", d(&[("_id", s("$g")), ("n", d(&[("$sum", 1.into())]))]))]);
    let sort = d(&[("$sort", d(&[("_id", 1.into())]))]);
    let cmd = doc(&[
        ("aggregate", s(coll)),
        ("pipeline", Value::Array(vec![group, sort])),
        ("cursor", d(&[])),
    ]);
    out.push(Value::Array(batch(&guarded(m, cmd))));
    let inc = d(&[("$inc", d(&[("v", 100.into())]))]);
    let update = d(&[("q", d(&[("g", 3.into())])), ("u", inc), ("multi", true.into())]);
    let r = guarded(m, doc(&[("update", s(coll)), ("updates", Value::Array(vec![update]))]));
    out.push(field(&r, "nModified").clone());
    out.push(find(m, d(&[("v", d(&[("$gt", 100.into())]))]), by_v, 0));
    let delete = d(&[("q", d(&[("g", 4.into())])), ("limit", 0.into())]);
    let r = guarded(m, doc(&[("delete", s(coll)), ("deletes", Value::Array(vec![delete]))]));
    out.push(field(&r, "n").clone());
    let count = guarded(m, doc(&[("count", s(coll))]));
    out.push(field(&count, "n").clone());
    out
}

/// Every document `find` gives for `filter` and `sort` on `coll`, by batches of `size`: its first
/// batch and then each `getMore`, until the cursor ends.
fn found_by_batches(
    m: &mut Mem,
    coll: &str,
    (filter, sort): (Value, Value),
    size: i32,
) -> Vec<Value> {
    let shared = Shared::default();
    let find =
        doc(&[("find", s(coll)), ("filter", filter), ("sort", sort), ("batchSize", size.into())]);
    let r = guarded_in(m, &shared, find.clone());
    let mut out = batch(&r);
    let mut id = field(&r, "cursor.id").clone();
    while id != Value::Int64(0) {
        let cmd = doc(&[("getMore", id), ("collection", s(coll)), ("batchSize", size.into())]);
        let r = guarded_in(m, &shared, cmd);
        let Some(Value::Document(cursor)) = r.get("cursor") else {
            panic!("a getMore of {find:?} after {} documents answered {r:?}", out.len());
        };
        match cursor.get("nextBatch") {
            Some(Value::Array(a)) => out.extend(a.iter().cloned()),
            other => panic!("no next batch in {r:?}: {other:?}"),
        }
        id = field(&r, "cursor.id").clone();
    }
    out
}

/// A `find` over one index that a cursor reads by batches (010 FR-035) gives on a collection
/// spread over partitions every document it gives in one batch, in the same order: its entries
/// are under the partitions' numbers, and its `getMore` goes on from the last one in the
/// interval of the collection's own number (25-11-2026, 0.2.1: the cursor compared the
/// partition's key with the collection's intervals and ended after its first batch, or read the
/// whole collection into one reply). A read backward that went past a chunk of entries took the
/// rest of the partition's keys below the partition's own last key instead of each one's.
#[test]
fn a_cursor_over_four_partitions_reads_by_batches_what_one_batch_reads() {
    let mut m = Mem::new();
    fill(&mut m, "spread", 4);
    fill(&mut m, "plain", 1);
    let reads = [
        (d(&[("v", 5.into())]), d(&[])),
        (d(&[("v", d(&[("$gte", 3.into()), ("$lt", 9.into())]))]), d(&[("v", 1.into())])),
        (d(&[("v", d(&[("$gte", 3.into())]))]), d(&[("v", (-1).into())])),
        (d(&[]), d(&[("_id", 1.into())])),
        (d(&[]), d(&[("_id", (-1).into())])),
    ];
    for (filter, sort) in reads {
        let read = (filter.clone(), sort.clone());
        let whole = found_by_batches(&mut m, "plain", read.clone(), 100_000);
        assert!(whole.len() > 10, "{filter:?}: {} documents", whole.len());
        // A read in one batch of the spread one goes past a scan's chunk too, backward as well.
        for (coll, size) in [("spread", 10), ("plain", 10), ("spread", 100_000)] {
            let by_batches = found_by_batches(&mut m, coll, read.clone(), size);
            assert_eq!(by_batches.len(), whole.len(), "{coll} {size} {filter:?} {sort:?}");
            assert_eq!(by_batches, whole, "{coll} {size} {filter:?} {sort:?}");
        }
    }
}

/// 010 H-013, D-186: the key of an `_id` names its partition, so a `find` by `_id` reads that one
/// key as a point. Read as the interval of the key, the same `find` went to every partition of
/// the collection, each with a scan that opened every source of its range (one-node load,
/// profile of run n2bp: 97 % of the CPU of a read by `_id`, about 100 µs each).
#[test]
fn a_find_by_id_reads_its_key_in_its_partition_alone() {
    let mut m = Mem::default();
    fill(&mut m, "four", 4);
    let (span_reads, spans) = (m.span_reads, m.spans_batched);
    let find = doc(&[("find", s("four")), ("filter", d(&[("_id", 7.into())]))]);
    let found = batch(&guarded(&mut m, find));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(field_of(&found[0], "_id"), Value::Int32(7));
    assert_eq!(field_of(&found[0], "v"), Value::Int32(7));
    // One read of one key: nothing sent to the four partitions.
    assert_eq!((m.span_reads - span_reads, m.spans_batched - spans), (0, 0));
    // An `_id` that is not there reads the same way and finds nothing.
    let find = doc(&[("find", s("four")), ("filter", d(&[("_id", 70_000.into())]))]);
    assert!(batch(&guarded(&mut m, find)).is_empty());
    assert_eq!((m.span_reads - span_reads, m.spans_batched - spans), (0, 0));
}

/// 010 FR-037: the multikey marks of an index are read under the signal of the collection's
/// marks and kept while that signal is the same. A read by the index `v_1` of a collection over
/// four partitions reads its marks in one trip to the partitions, which the next reads under
/// the same signal do not make.
#[test]
fn the_marks_of_an_index_are_kept_while_the_collection_s_signal_is_the_same() {
    let mut m = Mem::default();
    fill(&mut m, "four", 4);
    // The documents the read finds and the trips to the partitions it makes.
    let read = |m: &mut Mem| {
        let before = m.span_reads;
        let find = doc(&[("find", s("four")), ("filter", d(&[("v", 5.into())]))]);
        (batch(&guarded(m, find)).len(), m.span_reads - before)
    };
    // Without a signal every planned read reads the marks.
    let (found, trips) = read(&mut m);
    assert!(found > 0 && trips > 1, "{found} documents in {trips} trips");
    assert_eq!(read(&mut m), (found, trips));
    // Under a signal the first read keeps them and the next ones make one trip less.
    m.marks_signal = Some(vec![(1, 0)]);
    assert_eq!(read(&mut m), (found, trips));
    assert_eq!(read(&mut m), (found, trips - 1));
    assert_eq!(read(&mut m), (found, trips - 1));
    // A range noted an entry that writes a mark: they are read again, once.
    m.marks_signal = Some(vec![(1, 7)]);
    assert_eq!(read(&mut m), (found, trips));
    assert_eq!(read(&mut m), (found, trips - 1));
    // Without a signal they are read each time, and what was kept is not there for the next.
    m.marks_signal = None;
    assert_eq!(read(&mut m), (found, trips));
    m.marks_signal = Some(vec![(1, 7)]);
    assert_eq!(read(&mut m), (found, trips));
    assert_eq!(read(&mut m), (found, trips - 1));
}

/// The accounts of the transfer test and what each holds.
const ACCOUNTS: i32 = 40;
const BALANCE: i32 = 100;
/// What the transfer moves.
const MOVED: i32 = 7;

/// The collection number of `coll`'s documents, as the bytes of its keys hold it.
fn number_of(m: &Mem, coll: &str) -> [u8; 4] {
    let c = m.catalog.collections.iter().find_map(|(ns, c)| (ns.coll == coll).then_some(c));
    let (start, _) = teseladb_wire::commands::query::documents_of(c.expect("the collection"));
    start[5..9].try_into().expect("four bytes")
}

/// Creates `coll` over `parts` partitions with every account holding `balance`.
fn accounts(m: &mut Mem, coll: &str, parts: u8, balance: i32) {
    m.partitions = parts;
    let r = guarded(m, doc(&[("create", s(coll))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m.partitions = 1;
    let docs: Vec<Value> =
        (0..ACCOUNTS).map(|i| d(&[("_id", i.into()), ("bal", balance.into())])).collect();
    let r = guarded(m, doc(&[("insert", s(coll)), ("documents", Value::Array(docs))]));
    assert_eq!(field(&r, "n"), &Value::Int32(ACCOUNTS), "{r:?}");
}

/// Another client's transfer of [`MOVED`] between two accounts of `bank`, committed once the
/// command read the first partition it reads and before it reads the next: from an account of
/// that next partition to one of the partition already read. The documents after it come from
/// `minus` and `plus`, which hold every account with [`MOVED`] less and more.
fn transfer_between_reads(
    bank: Vec<[u8; 4]>,
    (minus, plus): ([u8; 4], [u8; 4]),
) -> common::ScanHook {
    // A key of the documents under number `n`, the start of their span (13 bytes) too.
    let docs = |k: &[u8], n: [u8; 4]| {
        k.len() >= 13 && k[0] == teseladb_keys::space::DATA && k[5..9] == n && k[9..13] == [0; 4]
    };
    let mut first: Option<[u8; 4]> = None;
    let mut done = false;
    // The `_id` of an account's document, its first field, an int32 (`10 _id 00 ....`); none for
    // an index entry.
    let id_of = |v: &[u8]| {
        (v.len() >= 13 && v[4] == 0x10 && &v[5..9] == b"_id\0").then(|| v[9..13].to_vec())
    };
    Box::new(move |start, data| {
        let Some(n) = bank.iter().copied().find(|n| docs(start, *n)) else { return };
        let read = *first.get_or_insert(n);
        if done || read == n {
            return;
        }
        // An account under number `n`, and its document under number `to` after the transfer.
        let one_of = |n: [u8; 4]| {
            data.iter().find_map(|(k, v)| {
                (docs(k, n) && k.len() > 13).then(|| id_of(v)).flatten().map(|id| (k.clone(), id))
            })
        };
        let after = |id: &Vec<u8>, to: [u8; 4]| {
            data.iter()
                .find(|(k, v)| docs(k, to) && id_of(v).as_ref() == Some(id))
                .map(|(_, v)| v.clone())
        };
        let (Some((from, from_id)), Some((to, to_id))) = (one_of(n), one_of(read)) else { return };
        let (Some(less), Some(more)) = (after(&from_id, minus), after(&to_id, plus)) else {
            return;
        };
        data.insert(from, less);
        data.insert(to, more);
        done = true;
    })
}

fn number(v: &Value) -> i64 {
    match v {
        Value::Int32(n) => i64::from(*n),
        Value::Int64(n) => *n,
        Value::Double(x) => *x as i64,
        other => panic!("not a number: {other:?}"),
    }
}

/// 005 FR-044, F004 of the 026 tester (08-12-2026): a read command over a collection spread over
/// partitions reads every partition at one mark, fixed at its first read. Here a transfer
/// between accounts of two partitions commits after the command read one of them and before it
/// reads the other. Read each at its own mark, the `$group` of the balances added up to more or
/// less than they hold, the `find` of every account too, and a `count` of the changed accounts
/// gave one, half a transfer; at the fixed mark each sees the accounts before the transfer.
#[test]
fn a_transfer_committed_between_the_reads_of_two_partitions_is_seen_whole_or_not_at_all() {
    let mut m = Mem::new();
    accounts(&mut m, "bank", 4, BALANCE);
    accounts(&mut m, "minus", 1, BALANCE - MOVED);
    accounts(&mut m, "plus", 1, BALANCE + MOVED);
    let c = m.catalog.collections.iter().find_map(|(ns, c)| (ns.coll == "bank").then_some(c));
    let parts = c.expect("bank").partitions().expect("its partitions");
    let bank: Vec<[u8; 4]> = parts.numbers().map(u32::to_be_bytes).collect();
    assert_eq!(bank.len(), 4);
    let moved = (number_of(&m, "minus"), number_of(&m, "plus"));
    let before = m.data.clone();
    let total = i64::from(ACCOUNTS * BALANCE);
    let group = d(&[("_id", Value::Null), ("s", d(&[("$sum", s("$bal"))]))]);
    let reads = [
        doc(&[
            ("aggregate", s("bank")),
            ("pipeline", Value::Array(vec![d(&[("$group", group)])])),
            ("cursor", d(&[])),
        ]),
        doc(&[("find", s("bank")), ("filter", d(&[])), ("batchSize", 1000.into())]),
        doc(&[("count", s("bank")), ("query", d(&[("bal", d(&[("$ne", BALANCE.into())]))]))]),
    ];
    for cmd in reads {
        // Each read from the accounts before the transfer, which commits during it.
        m.data = before.clone();
        (m.read_mark, m.fixed, m.fixes_marks) = (None, None, true);
        m.on_scan_data = Some(transfer_between_reads(bank.clone(), moved));
        let r = guarded(&mut m, cmd.clone());
        m.on_scan_data = None;
        assert!(m.data != before, "{cmd:?}: no transfer committed during the read");
        // The count, or the sum of the group or of the accounts found.
        let sum_of = |v: &Value| match field_of(v, "s") {
            Value::Null => number(&field_of(v, "bal")),
            s => number(&s),
        };
        let seen = match r.get("n") {
            Some(n) => number(n),
            None => batch(&r).iter().map(sum_of).sum(),
        };
        let whole = match r.get("n") {
            Some(_) => [0, 2],
            None => [total, total],
        };
        assert!(whole.contains(&seen), "{cmd:?} saw half a transfer: {seen} in {r:?}");
    }
}

#[test]
fn a_collection_over_four_partitions_answers_as_one_over_one() {
    let mut m = Mem::new();
    fill(&mut m, "spread", 4);
    fill(&mut m, "plain", 1);
    let spread =
        m.catalog.collections.values().find(|c| c.partitions().is_ok_and(|p| p.count() == 4));
    let parts = spread.expect("a collection over four partitions").partitions().unwrap();
    // Its documents and their entries are under the four numbers, and under each of them.
    let numbers: std::collections::BTreeSet<u32> = m
        .data
        .keys()
        .filter_map(|k| match KeyParts::of(k) {
            Ok(KeyParts::Data { collection, .. }) if parts.contains(collection) => Some(collection),
            _ => None,
        })
        .collect();
    assert_eq!(numbers.len(), 4, "{numbers:?}");
    let (spread, plain) = (answers(&mut m, "spread"), answers(&mut m, "plain"));
    assert_eq!(spread.len(), plain.len());
    for (i, (a, b)) in spread.iter().zip(&plain).enumerate() {
        assert_eq!(a, b, "answer {i}");
    }
    // The option is the catalog's own: `listCollections` does not show it.
    let cmd = doc(&[("listCollections", 1.into()), ("filter", d(&[("name", s("spread"))]))]);
    let listed = format!("{:?}", batch(&guarded(&mut m, cmd)));
    assert!(!listed.contains("partitions"), "{listed}");
}

#[test]
fn a_dropped_collection_over_four_partitions_leaves_no_key_in_any() {
    // The drop deletes the documents and the index entries under every number of the
    // collection, not only its first: the catalog no longer has the collection when its data
    // goes, and a read of its first number alone saw a quarter of it. The history versions next
    // to each document (014) are not counted: the range's GC drops them past its threshold,
    // which this backend does not run.
    let mut m = Mem::new();
    fill(&mut m, "spread", 4);
    let parts = m
        .catalog
        .collections
        .values()
        .find_map(|c| c.partitions().ok().filter(|p| p.count() == 4))
        .expect("a collection over four partitions");
    let left = |m: &Mem| {
        m.data
            .keys()
            .filter(|k| m.types.get(*k) != Some(&teseladb_range::HISTORY_VALUE))
            .filter(|k| match KeyParts::of(k) {
                Ok(KeyParts::Data { collection, .. }) => parts.contains(collection),
                _ => false,
            })
            .count()
    };
    assert_eq!(left(&m), 6000, "3,000 documents and their 3,000 entries of v_1");
    let r = guarded(&mut m, doc(&[("drop", s("spread"))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(left(&m), 0, "keys of the dropped collection left");
}

/// The scans of the dropped collection's documents a drop may make: one pass over 3,000 documents in parts of
/// 1,000, with room to spare.
const PURGE_SCANS: usize = 40;

/// A drop's purge goes over each key of the dropped collection once (006, 007 FR-001): it scanned again from the
/// first key after each part it deleted, and in the Rust driver's runs a node scanned the same three documents of a
/// dropped collection about ten times a second for 189 s, and another drop answered after 4,058 s. Here a document
/// comes back under the purge after each of its scans, as a write the purge's deletes do not remove; the drop still
/// answers after one pass.
#[test]
fn a_drop_goes_over_each_key_of_its_collection_once() {
    let mut m = Mem::new();
    fill(&mut m, "once", 1);
    let c = m
        .catalog
        .collections
        .iter()
        .find_map(|(ns, c)| (ns.coll == "once").then(|| c.clone()))
        .expect("the collection");
    let (start, end) = teseladb_wire::commands::query::documents_of(&c);
    let first: Vec<(Vec<u8>, Vec<u8>)> = m
        .data
        .range(start.clone()..end.clone())
        .take(1)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let scans = std::rc::Rc::new(std::cell::Cell::new(0_usize));
    let counted = scans.clone();
    m.on_scan_data = Some(Box::new(move |from, data| {
        if from < start.as_slice() || from >= end.as_slice() {
            return;
        }
        counted.set(counted.get() + 1);
        assert!(
            counted.get() <= PURGE_SCANS,
            "the purge scanned the dropped collection again and again"
        );
        for (k, v) in &first {
            data.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }));
    let r = guarded(&mut m, doc(&[("drop", s("once"))]));
    assert!(scans.get() <= PURGE_SCANS, "{} scans", scans.get());
    // A document the deletes leave is no document a dropped collection may keep (007 FR-042):
    // the drop says so instead of answering with it left where nothing reaches it.
    assert_eq!(field(&r, "ok"), &Value::Double(0.0), "{r:?}");
    let msg = format!("{:?}", r.get("errmsg"));
    assert!(msg.contains("stayed after"), "{r:?}");
}

#[test]
fn a_retryable_unordered_insert_with_indexes_goes_to_its_partitions_at_once_and_once() {
    // A driver's insert_many is a retryable write, and the load's collections have indexes: such
    // an insert went part after part, each awaited before the next (002 run p36: insert_many p50
    // 11.9 ms against 3.4 for the reference). Its parts now go at once, after one read of the
    // results earlier sends left across ranges; sent again, it answers the same and adds nothing.
    let mut m = Mem::new();
    fill(&mut m, "spread", 4);
    let lsid = Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![9; 16] });
    let docs: Vec<Value> =
        (5000..5008).map(|i: i32| d(&[("_id", i.into()), ("v", (i % 17).into())])).collect();
    let cmd = doc(&[("insert", s("spread")), ("documents", Value::Array(docs))])
        .with("ordered", false)
        .with("lsid", lsid)
        .with("txnNumber", Value::Int64(1));
    let before = m.batches_at_once;
    let r = guarded(&mut m, cmd.clone());
    assert_eq!(field(&r, "n"), &Value::Int32(8), "{r:?}");
    assert!(m.batches_at_once > before, "the parts went one after another");
    let again = guarded(&mut m, cmd);
    assert_eq!(field(&again, "n"), &Value::Int32(8), "{again:?}");
    assert!(again.get("writeErrors").is_none(), "the retry wrote again: {again:?}");
    let count = guarded(&mut m, doc(&[("count", s("spread"))]));
    assert_eq!(field(&count, "n"), &Value::Int32(3008), "{count:?}");
}

#[test]
fn an_index_built_over_four_partitions_writes_them_at_once_and_answers_as_over_one() {
    // The build of an index on a filled collection writes each chunk's entries a part per
    // partition, all at once (D-186), and the index answers as on a collection of one.
    let mut m = Mem::new();
    fill(&mut m, "spread", 4);
    fill(&mut m, "plain", 1);
    let before = m.batches_at_once;
    for coll in ["spread", "plain"] {
        let index = d(&[("key", d(&[("g", 1.into())])), ("name", s("g_1"))]);
        let cmd = doc(&[("createIndexes", s(coll)), ("indexes", Value::Array(vec![index]))]);
        let r = guarded(&mut m, cmd);
        assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    }
    assert!(m.batches_at_once > before, "the build wrote no chunk over its partitions at once");
    let by_g = |m: &mut Mem, coll: &str| {
        let cmd = doc(&[
            ("find", s(coll)),
            ("filter", d(&[("g", 3.into())])),
            ("hint", s("g_1")),
            ("batchSize", 5000.into()),
        ]);
        let mut ids: Vec<String> =
            batch(&guarded(m, cmd)).iter().map(|v| format!("{:?}", field_of(v, "_id"))).collect();
        ids.sort();
        ids
    };
    let (spread, plain) = (by_g(&mut m, "spread"), by_g(&mut m, "plain"));
    assert_eq!(spread.len(), 600);
    assert_eq!(spread, plain);
}

#[test]
fn an_index_built_over_four_partitions_reads_each_document_about_once() {
    // The build reads the collection a step at a time and goes on from the last key of each
    // step. A step asked for its documents in every partition to give a step's in all, and the
    // next one read the rest again: over eight partitions the build read some eight times the
    // collection, a round of 8 to 33 ms for each thousand documents on the one-node load (runs
    // n9 and n10 of 002). Each partition now gives a share of the step, and the step is what
    // comes before the first key where one of them stopped.
    const DOCS: i32 = 12_000;
    let mut m = Mem::new();
    fill_with(&mut m, "spread", 4, DOCS);
    fill_with(&mut m, "plain", 1, DOCS);
    let before = m.rows_scanned;
    let index = d(&[("key", d(&[("g", 1.into())])), ("name", s("g_1"))]);
    let cmd =
        doc(&[("createIndexes", s("spread")), ("indexes", Value::Array(vec![index.clone()]))]);
    let r = guarded(&mut m, cmd);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let read = m.rows_scanned - before;
    // This backend keeps no counts: the build reads the collection once to say how many
    // documents it has, and once more to write their entries. It read it seven times.
    assert!(read <= DOCS as usize * 5 / 2, "the build read {read} rows of {DOCS} documents");
    // No document is left out nor taken twice: the index answers as that of a collection of one.
    let cmd = doc(&[("createIndexes", s("plain")), ("indexes", Value::Array(vec![index]))]);
    assert_eq!(field(&guarded(&mut m, cmd), "ok"), &Value::Double(1.0));
    let by_g = |m: &mut Mem, coll: &str| {
        let cmd = doc(&[
            ("find", s(coll)),
            ("filter", d(&[("g", 3.into())])),
            ("hint", s("g_1")),
            ("batchSize", 20_000.into()),
        ]);
        let mut ids: Vec<String> =
            batch(&guarded(m, cmd)).iter().map(|v| format!("{:?}", field_of(v, "_id"))).collect();
        ids.sort();
        ids
    };
    let (spread, plain) = (by_g(&mut m, "spread"), by_g(&mut m, "plain"));
    assert_eq!(spread.len(), DOCS as usize / 5);
    assert_eq!(spread, plain);
}

#[test]
fn an_index_built_over_four_partitions_keeps_each_entry_with_its_document() {
    // The entries a build writes go to each document's partition, as those of the writes after
    // it (D-186): a document that changes then takes away the entry of what it held. Seen on
    // 28-11-2026: the rules of a build named no partitions, so its entries went under the
    // collection's first number. A build's write then reached another range for three documents
    // in four, and an update left the entry of the old value where no write looked for it.
    let mut m = Mem::new();
    fill(&mut m, "spread", 4);
    let index = d(&[("key", d(&[("g", 1.into())])), ("name", s("g_1"))]);
    let cmd = doc(&[("createIndexes", s("spread")), ("indexes", Value::Array(vec![index]))]);
    let r = guarded(&mut m, cmd);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    // The entries of the index built now, by the collection number of their key
    // (`01 · tenant · number · index`), beside those of the index the collection was made
    // with, which its inserts wrote: each partition holds those of its documents.
    let number = |k: &[u8]| u32::from_be_bytes(k[5..9].try_into().unwrap());
    let index_of = |k: &[u8]| u32::from_be_bytes(k[9..13].try_into().unwrap());
    let ids: std::collections::BTreeSet<u32> = m
        .data
        .keys()
        .filter(|k| k.len() > 13 && k[0] == 1)
        .map(|k| index_of(k))
        .filter(|i| (1..0x8000_0000).contains(i))
        .collect();
    let (made_with, built) = (*ids.first().unwrap(), *ids.last().unwrap());
    assert!(made_with < built, "two indexes: {ids:?}");
    let entries_of = |m: &Mem, index: u32| {
        let mut by_number: BTreeMap<u32, usize> = BTreeMap::new();
        for k in m.data.keys().filter(|k| k.len() > 13 && k[0] == 1 && index_of(k) == index) {
            *by_number.entry(number(k)).or_default() += 1;
        }
        by_number
    };
    let placed = (entries_of(&m, made_with), entries_of(&m, built));
    // Every document of group 3 goes to a group no document had.
    let update = d(&[
        ("q", d(&[("g", 3.into())])),
        ("u", d(&[("$set", d(&[("g", 9.into())]))])),
        ("multi", true.into()),
    ]);
    let r =
        guarded(&mut m, doc(&[("update", s("spread")), ("updates", Value::Array(vec![update]))]));
    assert_eq!(field(&r, "nModified"), &Value::Int32(600), "{r:?}");
    let by_g = |m: &mut Mem, g: i32| {
        let cmd = doc(&[
            ("find", s("spread")),
            ("filter", d(&[("g", g.into())])),
            ("hint", s("g_1")),
            ("batchSize", 5000.into()),
        ]);
        batch(&guarded(m, cmd)).len()
    };
    assert_eq!(by_g(&mut m, 9), 600);
    assert_eq!(by_g(&mut m, 3), 0, "the index still gives documents by the group they left");
    // An entry for each document in its partition, none of a value it no longer holds.
    assert_eq!(placed.0.len(), 4, "the collection's own index over four partitions");
    assert_eq!(placed.1, placed.0, "the entries of the built index by partition");
    assert_eq!(entries_of(&m, built), placed.0, "after the update");
}

#[test]
fn validate_finds_nothing_wrong_in_a_collection_over_four_partitions() {
    // The entries of an index are in each document's partition (D-186): `validate` reads them
    // there and expects them there, for the index the collection was made with and for one
    // built afterwards.
    let mut m = Mem::new();
    fill(&mut m, "spread", 4);
    let index = d(&[("key", d(&[("g", 1.into())])), ("name", s("g_1"))]);
    let cmd = doc(&[("createIndexes", s("spread")), ("indexes", Value::Array(vec![index]))]);
    let r = guarded(&mut m, cmd);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let r = guarded(&mut m, doc(&[("validate", s("spread"))]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(field(&r, "valid"), &Value::from(true), "{r:?}");
    assert_eq!(field(&r, "nrecords"), &Value::Int32(3000), "{r:?}");
}

/// The conversion of a prepared index to `unique` in a collection over four partitions (009 FR-004, the
/// `modifyCollection-errorResponse` test of the drivers): the documents that share a value are in different
/// partitions, and their entries under different collection numbers are still one group. Before, the groups
/// compared the entries with their collection number, found none, and the unique build answered 11000.
#[test]
fn the_conversion_lists_the_duplicates_of_every_partition() {
    let mut m = Mem::new();
    fill_with(&mut m, "spread", 4, 40);
    let by_v = d(&[("keyPattern", d(&[("v", 1.into())])), ("prepareUnique", true.into())]);
    let r = guarded(&mut m, doc(&[("collMod", s("spread")), ("index", by_v)]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let to_unique = d(&[("keyPattern", d(&[("v", 1.into())])), ("unique", true.into())]);
    let r = guarded(&mut m, doc(&[("collMod", s("spread")), ("index", to_unique)]));
    assert_eq!(field(&r, "code"), &Value::Int32(359), "{r:?}");
    // `v` is `_id % 17`: 17 groups of `_id`s, in the order of the values, each in `_id` order.
    let groups: Vec<Value> = (0..17)
        .map(|v: i32| {
            let ids = (0..40).filter(|i| i % 17 == v).map(Value::Int32).collect();
            d(&[("ids", Value::Array(ids))])
        })
        .filter(|g| matches!(field_of(g, "ids"), Value::Array(ids) if ids.len() > 1))
        .collect();
    assert_eq!(field(&r, "violations"), &Value::Array(groups), "{r:?}");
}
