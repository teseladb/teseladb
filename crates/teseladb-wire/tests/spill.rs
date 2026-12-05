//! Stages that pass their memory write to the node's temporary store (010 T024, FR-010): a
//! `$sort` over more than its limit sorts in runs it merges back with `allowDiskUse`, and fails
//! with 292 without it, as a reference replica set member 9.0.4 with the limit set does.

mod common;

use std::sync::Arc;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};
use teseladb_exec::pipeline::spill::MemorySpill;

fn cmd(text: &str) -> Document {
    extjson::parse(text).expect("a command")
}

fn node(store: &Arc<MemorySpill>) -> Mem {
    let mut m = Mem::new();
    let docs: Vec<String> = (0..60)
        .map(|i| format!(r#"{{"_id":{i},"k":{},"s":"{}"}}"#, (i * 37) % 60, "x".repeat(100)))
        .collect();
    let r = m.run("sp", cmd(&format!(r#"{{"insert":"c","documents":[{}]}}"#, docs.join(","))));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let mut g = m.shared.lock().unwrap();
    g.spill.store = Some(store.clone());
    g.spill.stage_bytes = Some(2_000);
    drop(g);
    m
}

fn ids(r: &Document) -> Vec<i64> {
    let Value::Array(b) = field(r, "cursor.firstBatch") else { panic!("{r:?}") };
    b.iter()
        .map(|d| match d {
            Value::Document(d) => match d.get("k") {
                Some(Value::Int32(n)) => i64::from(*n),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect()
}

#[test]
fn a_sort_past_its_memory_goes_through_the_store() {
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":-1}}],"cursor":{"batchSize":100},"allowDiskUse":true}"#),
    );
    assert_eq!(ids(&r), (0..60).rev().collect::<Vec<i64>>());
    assert!(store.written() >= 3, "{}", store.written());
    assert!(store.is_empty());
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":1}}],"cursor":{},"allowDiskUse":false}"#),
    );
    assert_eq!(field(&r, "code"), &Value::Int32(292), "{r:?}");
    let msg = "Sort exceeded memory limit of 2000 bytes, but did not opt in to external sorting.";
    assert!(matches!(field(&r, "errmsg"), Value::String(s) if s.ends_with(msg)), "{r:?}");
}

#[test]
fn a_small_sort_stays_in_memory() {
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$limit":5},{"$sort":{"k":1}}],"cursor":{},"allowDiskUse":true}"#),
    );
    let ok = doc(&[("ok", Value::Double(1.0))]);
    assert_eq!(field(&r, "ok"), field(&ok, "ok"), "{r:?}");
    assert_eq!(store.written(), 0);
}

#[test]
fn a_group_past_its_memory_goes_through_the_store_in_key_order() {
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$group":{"_id":"$k","p":{"$push":"$s"}}},{"$project":{"k":"$_id"}}],"cursor":{"batchSize":100},"allowDiskUse":true}"#),
    );
    assert_eq!(ids(&r), (0..60).collect::<Vec<i64>>());
    assert!(store.written() >= 3, "{}", store.written());
    assert!(store.is_empty());
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$group":{"_id":"$k","p":{"$push":"$s"}}}],"cursor":{},"allowDiskUse":false}"#),
    );
    assert_eq!(field(&r, "code"), &Value::Int32(292), "{r:?}");
}

/// The stage of an explain's `stages` whose first field is `name`.
fn stage<'a>(r: &'a Document, name: &str) -> &'a Document {
    let Value::Array(list) = field(r, "shards.node1.stages") else { panic!("{r:?}") };
    list.iter()
        .find_map(|s| match s {
            Value::Document(d) if d.iter().next().is_some_and(|(k, _)| k == name) => Some(d),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no {name} in {r:?}"))
}

/// The `GROUP` stage of the engine's plan that the `$cursor` of an explain ran.
fn engine_group(r: &Document) -> &Document {
    let cursor = stage(r, "$cursor");
    let Value::Document(c) = cursor.get("$cursor").expect("its plan") else { panic!("{r:?}") };
    let stages = field(c, "executionStats.executionStages");
    let Value::Document(s) = stages else { panic!("{r:?}") };
    assert_eq!(s.get("stage"), Some(&Value::from("GROUP")), "{s:?}");
    s
}

/// A `$group` the slot-based engine runs inside the `$cursor` shows in its `GROUP` stage what it
/// wrote to disk, with the fields of the documentation of the explain results (`usedDisk` since
/// 5.3, the spills since 8.2): the stages listed after the plan count from what the `$cursor`
/// already spilled, so without them the group's spills showed nowhere.
#[test]
fn explain_shows_the_spills_of_a_group_the_engine_runs() {
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    let explain = |pipeline: &str| {
        cmd(&format!(
            r#"{{"explain":{{"aggregate":"c","pipeline":{pipeline},"cursor":{{}},"allowDiskUse":true}},"verbosity":"executionStats"}}"#
        ))
    };
    let big = r#"[{"$group":{"_id":"$k","m":{"$max":"$s"}}},{"$sort":{"_id":-1}},{"$limit":1}]"#;
    let r = m.run("sp", explain(big));
    let g = engine_group(&r);
    let keys: Vec<&str> = g.iter().map(|(k, _)| k).collect();
    let at = keys.iter().position(|k| *k == "usedDisk").unwrap_or_else(|| panic!("{g:?}"));
    assert_eq!(
        keys[at..at + 5],
        ["usedDisk", "spills", "spilledBytes", "spilledRecords", "spilledDataStorageSize"],
        "{g:?}"
    );
    assert_eq!(g.get("usedDisk"), Some(&Value::Boolean(true)), "{g:?}");
    assert!(matches!(g.get("spills"), Some(Value::Int64(n)) if *n > 0), "{g:?}");
    assert!(matches!(g.get("spilledBytes"), Some(Value::Int64(n)) if *n > 0), "{g:?}");
    // The `$sort` after it spilled nothing of its own.
    assert_eq!(stage(&r, "$sort").get("spills"), Some(&Value::Int64(0)), "{r:?}");
    let small = r#"[{"$group":{"_id":null,"n":{"$sum":1}}},{"$sort":{"_id":-1}}]"#;
    let r = m.run("sp", explain(small));
    let g = engine_group(&r);
    assert_eq!(g.get("usedDisk"), Some(&Value::Boolean(false)), "{g:?}");
    assert_eq!(g.get("spills"), Some(&Value::Int64(0)), "{g:?}");
    assert!(store.is_empty());
}

#[test]
fn explain_counts_what_a_stage_wrote_to_disk() {
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    let explain = |pipeline: &str, disk: bool| {
        cmd(&format!(
            r#"{{"explain":{{"aggregate":"c","pipeline":{pipeline},"cursor":{{}},"allowDiskUse":{disk}}},"verbosity":"executionStats"}}"#
        ))
    };
    let r = m.run("sp", explain(r#"[{"$bucketAuto":{"groupBy":"$k","buckets":3}}]"#, true));
    let s = stage(&r, "$bucketAuto");
    let keys: Vec<&str> = s.iter().map(|(k, _)| k).collect();
    assert_eq!(
        keys,
        [
            "$bucketAuto",
            "nReturned",
            "executionTimeMillisEstimate",
            "usedDisk",
            "spills",
            "spilledDataStorageSize",
            "spilledBytes",
            "spilledRecords"
        ]
    );
    assert_eq!(s.get("usedDisk"), Some(&Value::Boolean(true)), "{s:?}");
    assert_eq!(s.get("spilledRecords"), Some(&Value::Int64(60)), "{s:?}");
    let window = r#"[{"$setWindowFields":{"partitionBy":"$k","sortBy":{"_id":1},"output":{"r":{"$rank":{}}}}}]"#;
    let r = m.run("sp", explain(window, true));
    let s = stage(&r, "$_internalSetWindowFields");
    assert_eq!(s.get("usedDisk"), Some(&Value::Boolean(true)), "{s:?}");
    assert_eq!(
        s.get("maxFunctionMemoryUsageBytes"),
        Some(&Value::Document(Document::new().with("r", Value::Int64(0))))
    );
    let r = m.run("sp", explain(r#"[{"$bucketAuto":{"groupBy":"$k","buckets":3}}]"#, false));
    assert_eq!(field(&r, "code"), &Value::Int32(292), "{r:?}");
    let r = m
        .run("sp", explain(r#"[{"$limit":3},{"$bucketAuto":{"groupBy":"$k","buckets":3}}]"#, true));
    let s = stage(&r, "$bucketAuto");
    assert_eq!(s.get("usedDisk"), Some(&Value::Boolean(false)), "{s:?}");
    assert_eq!(s.get("spills"), Some(&Value::Int64(0)), "{s:?}");
    assert!(store.is_empty());
}

#[test]
fn query_stats_counts_a_query_that_wrote_to_disk() {
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    for p in [
        r#"{"setParameter":1,"internalQueryStatsRateLimit":-1}"#,
        r#"{"setParameter":1,"internalQueryStatsSampleRate":0.0}"#,
    ] {
        let r = m.run("admin", cmd(p));
        assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    }
    m.run("sp", cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":-1}}],"cursor":{"batchSize":100},"allowDiskUse":true}"#));
    m.run("sp", cmd(r#"{"aggregate":"c","pipeline":[{"$limit":2}],"cursor":{}}"#));
    let r = m.run("admin", cmd(r#"{"aggregate":1,"pipeline":[{"$queryStats":{}}],"cursor":{}}"#));
    let Value::Array(entries) = field(&r, "cursor.firstBatch") else { panic!("{r:?}") };
    let used: Vec<(bool, bool)> = entries
        .iter()
        .map(|e| match e {
            Value::Document(d) => (
                format!("{:?}", d.get("key")).contains("$sort"),
                field(d, "metrics.queryPlanner.usedDisk.true") == &Value::Int64(1),
            ),
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(used.contains(&(true, true)), "{used:?}");
    assert!(used.contains(&(false, false)), "{used:?}");
}

fn batch_ks(r: &Document, which: &str) -> Vec<i64> {
    let Value::Array(b) = field(r, &format!("cursor.{which}")) else { panic!("{r:?}") };
    b.iter()
        .map(|d| match d {
            Value::Document(d) => match d.get("k") {
                Some(Value::Int32(n)) => i64::from(*n),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect()
}

fn cursor_id(r: &Document) -> i64 {
    match field(r, "cursor.id") {
        Value::Int64(n) => *n,
        other => panic!("{other:?}"),
    }
}

/// Open cursors keep within the node's part of memory for them (012 FR-013, D-105): a cursor
/// whose results would pass it writes them to the temporary store and its `getMore`s read them
/// back in order; the run goes when the cursor ends.
#[test]
fn a_cursor_past_the_cursors_part_waits_in_the_store() {
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    m.shared.lock().unwrap().spill.cursor_bytes = Some(3_000);
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":1}}],"cursor":{"batchSize":2},"allowDiskUse":true}"#),
    );
    assert_eq!(batch_ks(&r, "firstBatch"), [0, 1]);
    assert_eq!(store.len(), 1, "the other 58 results wait in the store");
    let id = cursor_id(&r);
    let mut got = vec![0, 1];
    loop {
        let more =
            m.run("sp", cmd(&format!(r#"{{"getMore":{id},"collection":"c","batchSize":7}}"#)));
        got.extend(batch_ks(&more, "nextBatch"));
        if cursor_id(&more) == 0 {
            break;
        }
    }
    assert_eq!(got, (0..60).collect::<Vec<i64>>());
    assert!(store.is_empty(), "the run goes with the cursor");
    // Results that fit stay in memory.
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":1}}],"cursor":{"batchSize":55},"allowDiskUse":true}"#),
    );
    assert_ne!(cursor_id(&r), 0);
    assert!(store.is_empty());
    // A killed cursor drops its run too.
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":1}}],"cursor":{"batchSize":1},"allowDiskUse":true}"#),
    );
    assert_eq!(store.len(), 1);
    let kill =
        format!(r#"{{"killCursors":"c","cursors":[{{"$numberLong":"{}"}}]}}"#, cursor_id(&r));
    assert_eq!(field(&m.run("sp", cmd(&kill)), "ok"), &Value::Double(1.0));
    assert!(store.is_empty(), "a killed cursor drops its run");
}

#[test]
fn a_leading_sort_holds_only_the_fields_the_rest_uses() {
    // 60 documents of about 130 bytes pass the 2,000 bytes of the stage; their `k` alone does
    // not, and the reference server's query plan projects `k` under its sort (010 FR-010).
    let store = Arc::new(MemorySpill::default());
    let mut m = node(&store);
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":-1}},{"$group":{"_id":"$k"}},{"$sort":{"_id":-1}},{"$project":{"k":"$_id"}}],"cursor":{"batchSize":100},"allowDiskUse":false}"#),
    );
    assert_eq!(ids(&r), (0..60).rev().collect::<Vec<i64>>(), "{r:?}");
    let r = m.run(
        "sp",
        cmd(r#"{"aggregate":"c","pipeline":[{"$sort":{"k":-1}},{"$group":{"_id":"$s"}}],"cursor":{},"allowDiskUse":false}"#),
    );
    assert_eq!(field(&r, "code"), &Value::Int32(292), "{r:?}");
}
