//! What a session of SQL is asked and answers (036 FR-013): the texts of the parameters, the values of the rows and the
//! errors.

use teseladb_bson::{Document, Value, extjson};
use teseladb_rest::error::{
    BAD_VALUE, COMMAND_NOT_SUPPORTED, CommandError, DUPLICATE_KEY, FAILED_TO_PARSE, INTERNAL_ERROR,
    INTERRUPTED, MAX_TIME_MS_EXPIRED, NAMESPACE_NOT_FOUND, TYPE_MISMATCH, UNAUTHORIZED,
    WRITE_CONFLICT,
};
use teseladb_rest::problem::status;
use teseladb_rest::statement::{Batch, Column, Wrong, values};

fn d(json: &str) -> Document {
    extjson::parse(json).expect("a document")
}

fn given(json: &str) -> Vec<Value> {
    match d(&format!("{{\"v\":{json}}}")).remove("v") {
        Some(Value::Array(values)) => values,
        other => panic!("{other:?}"),
    }
}

#[test]
fn parameters_are_texts() {
    let all = given(
        r#"[1, {"$numberLong": "9007199254740993"}, 1.5, true, null, "a", {"a": [1]},
            ["x", null, "a\"b\\", [1]], {"$date": "2020-01-02T03:04:05Z"}, {"$numberDecimal": "1.50"},
            {"$binary": {"base64": "AP8=", "subType": "00"}}, {"$numberDouble": "-Infinity"},
            {"$numberDouble": "Infinity"}, {"$numberDouble": "NaN"}, {"$oid": "0102030405060708090a0b0c"}]"#,
    );
    let texts = values(&all).expect("texts");
    let texts: Vec<_> = texts.iter().map(|v| v.as_deref()).collect();
    assert_eq!(
        texts,
        [
            Some("1"),
            Some("9007199254740993"),
            Some("1.5"),
            Some("true"),
            None,
            Some("a"),
            Some(r#"{"a":[1]}"#),
            Some(r#"{"x",NULL,"a\"b\\",{"1"}}"#),
            Some("2020-01-02T03:04:05Z"),
            Some("1.50"),
            Some("\\x00ff"),
            Some("-Infinity"),
            Some("Infinity"),
            Some("NaN"),
            Some("0102030405060708090a0b0c"),
        ]
    );
    for wrong in [r#"[{"$minKey": 1}]"#, r#"[1, [{"$maxKey": 1}]]"#] {
        assert_eq!(values(&given(wrong)).expect_err(wrong).code, BAD_VALUE);
    }
}

#[test]
fn rows_have_the_values_of_their_types() {
    let column =
        |kind, name: &str| Column { name: name.to_owned(), kind, type_name: format!("t{kind}") };
    let text = |t: &str| Some(t.as_bytes().to_vec());
    let batch = Batch {
        columns: vec![
            column(23, "a"),
            column(16, "a"),
            column(701, "b"),
            column(1_700, "a"),
            column(20, "a_2"),
        ],
        rows: vec![vec![text("7"), text("t"), text("1.5"), text("1.50"), text("8")], vec![None; 5]],
        cursor: 0,
    };
    assert_eq!(batch.names(), ["a", "a_2", "b", "a_3", "a_2_2"]);
    let first = vec![
        Value::Int32(7),
        Value::Boolean(true),
        Value::Double(1.5),
        Value::from("1.50"),
        Value::Int64(8),
    ];
    assert_eq!(batch.values(), [first, vec![Value::Null; 5]]);
}

#[test]
fn an_error_of_a_session_keeps_what_it_says() {
    let wrong = Wrong {
        state: "42P01",
        message: "relation \"t\" does not exist",
        position: Some(15),
        hint: Some("look again"),
        ..Wrong::default()
    };
    let e = CommandError::from(wrong);
    assert_eq!(e.code, NAMESPACE_NOT_FOUND);
    let extra = r#"{"sqlState": "42P01", "hint": "look again", "position": {"$numberLong": "15"}}"#;
    assert_eq!(e.extra, d(extra));
    for (state, expected) in [
        ("28000", UNAUTHORIZED),
        ("42501", UNAUTHORIZED),
        ("42601", FAILED_TO_PARSE),
        ("42804", TYPE_MISMATCH),
        ("23505", DUPLICATE_KEY),
        ("08P01", BAD_VALUE),
        ("08006", INTERNAL_ERROR),
        ("40001", WRITE_CONFLICT),
        ("0A000", COMMAND_NOT_SUPPORTED),
        ("57014", MAX_TIME_MS_EXPIRED),
        ("57P01", INTERRUPTED),
        ("22012", BAD_VALUE),
        ("XX000", INTERNAL_ERROR),
    ] {
        assert_eq!(
            CommandError::from(Wrong { state, ..Wrong::default() }).code,
            expected,
            "{state}"
        );
    }
}

#[test]
fn a_node_that_takes_no_session_can_be_asked_again() {
    let of = |state| status(&CommandError::from(Wrong { state, ..Wrong::default() }));
    assert_eq!(["57P03", "53300", "53200"].map(of), [503, 503, 400]);
}
