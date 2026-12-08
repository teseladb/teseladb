//! The failpoint `holdSearchIndexer` holds a node's search segments back (026 T374): a search waits
//! for them and fails past its time, and `off` lets them go. The failpoint is one for the whole
//! process, so these tests have their own binary and run one after the other.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};
use teseladb_wire::failpoint::{CONFIGURE_FAIL_POINT, FailPoint, HOLD_SEARCH_INDEXER};

const DB: &str = "t";

fn search(m: &mut Mem) -> Document {
    let stage = Document::new().with(
        "$search",
        Document::new().with("text", doc(&[("path", "t".into()), ("query", "gato".into())])),
    );
    m.run(
        DB,
        Document::new()
            .with("aggregate", "c")
            .with("pipeline", vec![Value::Document(stage)])
            .with("cursor", Document::new()),
    )
}

fn hold(fp: &mut FailPoint, mode: &str) -> Document {
    let cmd = Document::new().with(CONFIGURE_FAIL_POINT, HOLD_SEARCH_INDEXER).with("mode", mode);
    fp.configure("admin", &cmd).unwrap()
}

#[test]
fn a_held_indexer_makes_a_search_fail_past_its_time_until_it_is_let_go() {
    let mut m = Mem::new();
    let docs = vec![Value::Document(Document::new().with("_id", 1).with("t", "gato negro"))];
    m.run(DB, Document::new().with("insert", "c").with("documents", docs));
    let definition = Document::new().with("mappings", Document::new().with("dynamic", true));
    let index = doc(&[("name", "default".into()), ("definition", definition.into())]);
    let r = m.run(
        DB,
        Document::new().with("createSearchIndexes", "c").with("indexes", vec![Value::from(index)]),
    );
    assert!(r.get("errmsg").is_none(), "{r:?}");
    let mut fp = FailPoint::default();
    // The first `alwaysOn` finds the indexer free; the second, already held.
    assert_eq!(hold(&mut fp, "alwaysOn"), Document::new().with("count", 0).with("ok", 1.0));
    assert_eq!(hold(&mut fp, "alwaysOn"), Document::new().with("count", 1).with("ok", 1.0));
    m.pauses_left = 2;
    let r = search(&mut m);
    assert_eq!(
        (r.get("code"), r.get("errmsg")),
        (Some(&Value::Int32(50)), Some(&Value::from("operation exceeded time limit"))),
        "{r:?}"
    );
    assert_eq!(m.pauses_left, 0, "the search waited out every pause");
    assert_eq!(hold(&mut fp, "off"), Document::new().with("count", 1).with("ok", 1.0));
    let r = search(&mut m);
    let Value::Array(batch) = field(&r, "cursor.firstBatch").clone() else { panic!("{r:?}") };
    assert_eq!(batch.len(), 1, "{r:?}");
    // Without a mode the failpoint is refused, and stays as it was.
    let e = fp.configure("admin", &Document::new().with(CONFIGURE_FAIL_POINT, HOLD_SEARCH_INDEXER));
    let e = e.unwrap_err();
    assert_eq!(
        (e.code.code, e.errmsg.as_str()),
        (20, "When setting a failpoint, you must supply a 'mode'")
    );
    assert_eq!(hold(&mut fp, "off"), Document::new().with("count", 0).with("ok", 1.0));
}
