//! Findings F015 and F016 of the functional tester (025 FR-019, contracts/schema-catalog.md).
//!
//! F015: the `$jsonSchema` of a validator gives the type of each property it declares; `_id` and the fields it does
//! not declare are sampled as in a collection without a validator, unless it sets `additionalProperties: false`,
//! which leaves to the sample only `_id` and the properties it names without a `bsonType`.
//!
//! F016: a view is read through its pipeline over its source, and its schema is sampled from that result.

mod common;

use common::{Mem, doc, field};
use teseladb_bson::{Document, Value, extjson};

fn json(text: &str) -> Document {
    extjson::parse(text).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}

fn sql(text: &str) -> Document {
    doc(&[("sql", Value::from(text))])
}

fn ok(m: &mut Mem, cmd: Document) -> Document {
    let r = m.run("shop", cmd.clone());
    assert_eq!(field(&r, "ok"), &Value::Double(1.0), "{cmd:?}: {r:?}");
    r
}

fn rows(m: &mut Mem, statement: &str) -> Vec<Document> {
    let r = ok(m, sql(statement));
    let Value::Array(rows) = field(&r, "cursor.firstBatch") else { panic!("{r:?}") };
    rows.iter()
        .map(|row| match row {
            Value::Document(d) => d.clone(),
            other => panic!("{other:?}"),
        })
        .collect()
}

const VALIDATOR: &str = r#"{"$jsonSchema":{"bsonType":"object","required":["v","num"],
    "properties":{"v":{"bsonType":"int"},"num":{"bsonType":"int"}}}}"#;

/// Collection `c` with `validator` (none when `None`) and four documents with text `_id`s and a `body`.
fn with_validator(validator: Option<&str>) -> Mem {
    let mut m = Mem::new();
    let mut create = doc(&[("create", Value::from("c"))]);
    if let Some(v) = validator {
        create.insert("validator", json(v));
    }
    ok(&mut m, create);
    ok(
        &mut m,
        json(
            r#"{"insert":"c","documents":[
            {"_id":"d0","v":0,"num":0,"body":"text 0"},{"_id":"d1","v":0,"num":1,"body":"text 1"},
            {"_id":"d2","v":0,"num":2,"body":"text 2"},{"_id":"d3","v":0,"num":3,"body":"text 3"}]}"#,
        ),
    );
    m
}

fn id_num(id: &str, num: i64) -> Document {
    doc(&[("_id", Value::from(id)), ("num", Value::Int64(num))])
}

#[test]
fn an_id_the_validator_does_not_declare_has_the_type_of_its_values() {
    let mut m = with_validator(Some(VALIDATOR));
    let got = rows(&mut m, "SELECT _id, num FROM c ORDER BY num");
    let want: Vec<Document> = (0..4).map(|k| id_num(&format!("d{k}"), k)).collect();
    assert_eq!(got, want);
    assert_eq!(rows(&mut m, "SELECT _id, num FROM c WHERE _id = 'd3'"), vec![id_num("d3", 3)]);
}

#[test]
fn fields_the_validator_does_not_declare_are_sampled() {
    let mut m = with_validator(Some(VALIDATOR));
    let got = rows(&mut m, "SELECT num, body FROM c ORDER BY num LIMIT 2");
    let want: Vec<Document> = (0..2)
        .map(|k| doc(&[("num", Value::Int64(k)), ("body", Value::from(format!("text {k}")))]))
        .collect();
    assert_eq!(got, want);
    // The declared types stay the validator's, and the schema says where it came from.
    let r = ok(&mut m, json(r#"{"sqlGetSchema":"c"}"#));
    assert_eq!(field(&r, "source"), &Value::from("validator"));
    assert_eq!(field(&r, "schema.jsonSchema.properties.num.bsonType"), &Value::from("long"));
    assert_eq!(field(&r, "schema.jsonSchema.properties.body.bsonType"), &Value::from("string"));
    assert_eq!(field(&r, "schema.jsonSchema.properties._id.bsonType"), &Value::from("string"));
}

#[test]
fn a_closed_validator_leaves_only_the_id_and_untyped_names_to_the_sample() {
    let closed = r#"{"$jsonSchema":{"bsonType":"object","additionalProperties":false,
        "properties":{"_id":{},"v":{"bsonType":"int"},"num":{"bsonType":"int"},"body":{}}}}"#;
    let mut m = with_validator(Some(closed));
    assert_eq!(rows(&mut m, "SELECT _id, num FROM c WHERE _id = 'd1'"), vec![id_num("d1", 1)]);
    let r = ok(&mut m, json(r#"{"sqlGetSchema":"c"}"#));
    let Value::Document(props) = field(&r, "schema.jsonSchema.properties") else { panic!("{r:?}") };
    let mut names: Vec<&str> = props.iter().map(|(k, _)| k).collect();
    names.sort_unstable();
    // `body` is named without a type: the sample gives it.
    assert_eq!(names, vec!["_id", "body", "num", "v"], "{r:?}");
    assert_eq!(field(&r, "schema.jsonSchema.properties.body.bsonType"), &Value::from("string"));
}

#[test]
fn without_a_validator_the_same_statements_answer() {
    let mut m = with_validator(None);
    assert_eq!(rows(&mut m, "SELECT _id, num FROM c WHERE _id = 'd3'"), vec![id_num("d3", 3)]);
}

const VIEW_VALIDATOR: &str = r#"{"$jsonSchema":{"bsonType":"object","required":["v"],"properties":{"v":{"bsonType":"int"}}}}"#;

/// Collection `c` (with `validator` when given) of six documents and view `c_v` of the `alpha` and `beta` ones.
fn with_view(validator: Option<&str>) -> Mem {
    let mut m = Mem::new();
    let mut create = doc(&[("create", Value::from("c"))]);
    if let Some(v) = validator {
        create.insert("validator", json(v));
    }
    ok(&mut m, create);
    let cats = ["alpha", "beta", "gamma"];
    let documents: Vec<Value> = (0..6)
        .map(|k| {
            Value::Document(doc(&[
                ("_id", Value::from(format!("d{k}"))),
                ("v", Value::Int32(0)),
                ("cat", Value::from(cats[k % 3])),
                ("num", Value::Int32(i32::try_from(k).unwrap_or_default())),
                ("text", Value::from("x")),
            ]))
        })
        .collect();
    ok(&mut m, doc(&[("insert", Value::from("c")), ("documents", Value::Array(documents))]));
    ok(
        &mut m,
        json(
            r#"{"create":"c_v","viewOn":"c","pipeline":[{"$match":{"cat":{"$in":["alpha","beta"]}}},
            {"$project":{"_id":1,"v":1,"cat":1,"num":1}}]}"#,
        ),
    );
    m
}

fn view_rows() -> Vec<Document> {
    [(0, "alpha"), (1, "beta"), (3, "alpha"), (4, "beta")]
        .into_iter()
        .map(|(k, cat)| {
            doc(&[
                ("_id", Value::from(format!("d{k}"))),
                ("v", Value::Int64(0)),
                ("cat", Value::from(cat)),
                ("num", Value::Int64(k)),
            ])
        })
        .collect()
}

#[test]
fn a_view_is_read_through_its_pipeline() {
    let mut m = with_view(None);
    assert_eq!(rows(&mut m, "SELECT _id, v, cat, num FROM c_v ORDER BY num"), view_rows());
    let first = rows(&mut m, "SELECT * FROM c_v ORDER BY num LIMIT 1");
    assert_eq!(first.len(), 1, "{first:?}");
    // The projection of the view took `text` away: no column of its schema has it.
    assert!(first[0].get("text").is_none(), "{first:?}");
    let r = ok(&mut m, json(r#"{"sqlGetSchema":"c_v"}"#));
    assert_eq!(field(&r, "source"), &Value::from("sampled"));
    assert_eq!(field(&r, "schema.jsonSchema.properties.cat.bsonType"), &Value::from("string"));
}

#[test]
fn a_view_over_a_validated_collection_is_read_through_its_pipeline() {
    let mut m = with_view(Some(VIEW_VALIDATOR));
    assert_eq!(rows(&mut m, "SELECT _id, v, cat, num FROM c_v ORDER BY num"), view_rows());
}
