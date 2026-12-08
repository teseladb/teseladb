//! `collMod` with `cappedSize` and `cappedMax` (015 FR-003): the new limits of a capped collection, checked as the
//! reference router 9.0.4 checks them before it looks at the collection.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value};

const DB: &str = "t";

fn node() -> Mem {
    let mut m = Mem::new();
    let r =
        m.run(DB, doc(&[("create", "c".into()), ("capped", true.into()), ("size", 4096.into())]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let r = m.run(DB, doc(&[("create", "plain".into())]));
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    m
}

fn coll_mod(m: &mut Mem, coll: &str, changes: &[(&str, Value)]) -> Document {
    let cmd =
        changes.iter().fold(doc(&[("collMod", coll.into())]), |d, (k, v)| d.with(*k, v.clone()));
    m.run(DB, cmd)
}

/// The `options` of `c` as `listCollections` gives them.
fn options(m: &mut Mem) -> Document {
    let r = m.run(
        DB,
        doc(&[("listCollections", 1.into()), ("filter", doc(&[("name", "c".into())]).into())]),
    );
    match field(&r, "cursor.firstBatch") {
        Value::Array(a) => match a.first() {
            Some(Value::Document(d)) => match field(d, "options") {
                Value::Document(o) => o.clone(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn refused(r: &Document) -> (Value, Value) {
    (field(r, "code").clone(), field(r, "errmsg").clone())
}

#[test]
fn collmod_changes_the_limits_of_a_capped_collection() {
    let mut m = node();
    let r =
        coll_mod(&mut m, "c", &[("cappedSize", Value::Double(8192.9)), ("cappedMax", 10.into())]);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    let o = options(&mut m);
    assert_eq!(
        (field(&o, "size"), field(&o, "max")),
        (&Value::Int64(8192), &Value::Int64(10)),
        "{o:?}"
    );
    // A most of zero or less is none.
    let r = coll_mod(&mut m, "c", &[("cappedMax", Value::Int64(-5))]);
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{r:?}");
    assert_eq!(field(&options(&mut m), "max"), &Value::Int64(i64::from(i32::MAX)));
}

#[test]
fn collmod_refuses_limits_out_of_their_bounds_and_a_collection_that_is_not_capped() {
    let mut m = node();
    let bad = |m: &mut Mem, k: &str, v: Value| refused(&coll_mod(m, "c", &[(k, v)]));
    assert_eq!(
        bad(&mut m, "cappedSize", Value::Int32(0)),
        (
            Value::Int32(2),
            Value::from("BSON field 'cappedSize' value must be >= 1, actual value '0'")
        )
    );
    assert_eq!(
        bad(&mut m, "cappedSize", Value::Int64((1 << 50) + 1)),
        (
            Value::Int32(2),
            Value::from(
                "BSON field 'cappedSize' value must be <= 1125899906842624, actual value '1125899906842625'"
            )
        )
    );
    assert_eq!(
        bad(&mut m, "cappedMax", Value::Int64(1 << 31)),
        (
            Value::Int32(2),
            Value::from(
                "BSON field 'cappedMax' value must be < 2147483648, actual value '2147483648'"
            )
        )
    );
    let (code, _) = bad(&mut m, "cappedSize", Value::from("x"));
    assert_eq!(code, Value::Int32(14));
    let (code, _) = bad(&mut m, "cappedMax", Value::Boolean(true));
    assert_eq!(code, Value::Int32(14));
    let r = coll_mod(&mut m, "plain", &[("cappedSize", 8192.into())]);
    assert_eq!(refused(&r), (Value::Int32(72), Value::from("Collection must be capped.")));
}
