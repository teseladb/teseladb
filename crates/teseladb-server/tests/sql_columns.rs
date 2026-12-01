//! 025 FR-030 (T066): a statement of the `sql` command reads a collection whose files hold the columns of their blocks
//! (010 FR-033) through those blocks: once a compaction wrote them, its scan takes them whole as arrays and decodes no
//! document of theirs, and the answer is the one the documents give.
#![cfg(target_os = "linux")]

mod common;

use common::{Client, READY, batch, docs, ok, until, wait_sql_ready_with};
use std::fs;
use std::path::PathBuf;
use teseladb_bson::{Document, Value};
use teseladb_io::engine::disk::DiskPlace;

use teseladb_server::node::{Node, NodeConfig, lock_dir};
use teseladb_wire::commands::sql::scan::{column_blocks_total, documents_decoded_total};

const DOCS: i32 = 4000;

fn op(name: &str, arg: impl Into<Value>) -> Value {
    Value::Document(Document::new().with(name, arg.into()))
}

fn int(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Int64(n)) => *n,
        Some(Value::Int32(n)) => i64::from(*n),
        other => panic!("not an integer: {other:?}"),
    }
}

/// A data directory removed when the test ends: the scan reads the blocks the cache lacks from the files.
struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_statement_takes_the_compacted_blocks_as_columns_without_decoding_their_documents() {
    let dir =
        Dir(std::env::temp_dir().join(format!("teseladb-sql-columns-{}", std::process::id())));
    let _ = fs::remove_dir_all(&dir.0);
    let config =
        NodeConfig { cores: Some(1), data_dir: Some(dir.0.clone()), ..common::config(Vec::new()) };
    let lock = lock_dir(&dir.0).expect("locks the directory");
    let node = Node::start(config, DiskPlace::Files(dir.0.clone()), Some(lock)).unwrap();
    assert!(node.wait_ready(READY));
    let mut c = Client::new(&node);
    wait_sql_ready_with(&mut c);
    for at in (0..DOCS).step_by(500) {
        let insert = Document::new().with("insert", "c").with("documents", docs(at..at + 500));
        assert!(ok(&c.run("app", insert)));
    }
    let set = Document::new().with("k", op("$mod", Value::Array(vec!["$_id".into(), 7.into()])));
    let all = Document::new()
        .with("q", Document::new())
        .with("u", Value::Array(vec![Value::Document(Document::new().with("$set", set))]))
        .with("multi", true);
    let update =
        Document::new().with("update", "c").with("updates", Value::Array(vec![all.into()]));
    assert!(ok(&c.run("app", update)));
    let compact = Document::new().with("compact", "c").with("force", true);
    assert!(ok(&c.run("app", compact)));

    let statement = Document::new()
        .with("sql", "SELECT k, SUM(v) AS s, COUNT(*) AS n FROM c GROUP BY k ORDER BY k")
        .with("batchSize", 100);
    let rows = until("a statement on columns", || {
        let (blocks, decoded) = (column_blocks_total(), documents_decoded_total());
        let r = c.run("app", statement.clone());
        assert!(ok(&r), "{r:?}");
        let rows = batch(&r, "firstBatch");
        let (blocks, decoded) =
            (column_blocks_total() - blocks, documents_decoded_total() - decoded);
        // The compacted blocks come as columns: their documents are not decoded.
        (blocks > 0 && decoded < u64::try_from(DOCS).unwrap() / 2).then_some(rows)
    });
    assert_eq!(rows.len(), 7, "{rows:?}");
    for (k, row) in rows.iter().enumerate() {
        let Value::Document(row) = row else { panic!("{row:?}") };
        let ids = (0..DOCS).filter(|i| i % 7 == i32::try_from(k).unwrap());
        let sum: i64 = ids.clone().map(|i| i64::from(i) * 10).sum();
        assert_eq!(int(row.get("k")), i64::try_from(k).unwrap(), "{row:?}");
        assert_eq!(int(row.get("s")), sum, "{row:?}");
        assert_eq!(int(row.get("n")), i64::try_from(ids.count()).unwrap(), "{row:?}");
    }
    // DISTINCT ON is planned with the session's functions in the SQL group too: the largest `v` of each key.
    let distinct_on = Document::new()
        .with("sql", "SELECT DISTINCT ON (k) k, v FROM c ORDER BY k, v DESC")
        .with("batchSize", 100);
    let r = c.run("app", distinct_on);
    assert!(ok(&r), "{r:?}");
    let rows = batch(&r, "firstBatch");
    assert_eq!(rows.len(), 7, "{rows:?}");
    for (k, row) in rows.iter().enumerate() {
        let Value::Document(row) = row else { panic!("{row:?}") };
        let k = i32::try_from(k).unwrap();
        let top = (0..DOCS).filter(|i| i % 7 == k).max().unwrap();
        assert_eq!(int(row.get("v")), i64::from(top) * 10, "{row:?}");
    }
    node.stop();
}
