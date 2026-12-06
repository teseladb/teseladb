//! 026 T105 (FR-043): `readAt` taken out of the search stages, its values, and where it is refused.

use super::*;

fn pipeline(stages: Vec<Document>) -> Document {
    let stages = Value::Array(stages.into_iter().map(Value::Document).collect());
    Document::new().with("aggregate", "c").with("pipeline", stages).with("cursor", Document::new())
}

fn vector(read_at: Option<&str>) -> Document {
    let spec = Document::new().with("index", "ix").with("path", "t");
    let spec = match read_at {
        Some(r) => spec.with(READ_AT, r),
        None => spec,
    };
    Document::new().with("$vectorSearch", spec)
}

#[test]
fn indexed_is_taken_out_of_each_search_stage_with_its_index() {
    let search = Document::new().with("$search", Document::new().with(READ_AT, "indexed"));
    let meta = Document::new()
        .with("$searchMeta", Document::new().with("index", "m").with(READ_AT, "latest"));
    let lookup = Document::new().with("$lookup", Document::new().with("from", "c"));
    let cmd = pipeline(vec![vector(Some("indexed")), search, meta, lookup.clone()]);
    let got = strip(&cmd).unwrap().expect("stripped");
    assert_eq!(got.indexed, vec!["ix".to_owned(), DEFAULT_INDEX.to_owned()]);
    let want = pipeline(vec![
        vector(None),
        Document::new().with("$search", Document::new()),
        Document::new().with("$searchMeta", Document::new().with("index", "m")),
        lookup,
    ]);
    assert_eq!(got.cmd, want, "the option out, everything else as it was");
}

#[test]
fn a_command_without_the_option_is_left_alone_and_a_bad_value_is_refused() {
    assert_eq!(strip(&pipeline(vec![vector(None)])), Ok(None));
    assert_eq!(strip(&Document::new().with("find", "c")), Ok(None));
    let latest = strip(&pipeline(vec![vector(Some("latest"))])).unwrap().expect("stripped");
    assert!(latest.indexed.is_empty());
    let bad = strip(&pipeline(vec![vector(Some("now"))])).unwrap_err();
    assert_eq!(bad.code, BAD_VALUE);
    let not_text =
        pipeline(vec![Document::new().with("$vectorSearch", Document::new().with(READ_AT, 1))]);
    assert_eq!(strip(&not_text).unwrap_err().code, BAD_VALUE);
}

#[test]
fn indexed_is_refused_in_a_transaction_and_with_linearizable_or_snapshot() {
    let cmd = pipeline(vec![vector(Some("indexed"))]);
    assert_eq!(check(&cmd), Ok(()));
    let txn = cmd
        .clone()
        .with("lsid", Document::new().with("id", Value::Binary { subtype: 4, bytes: vec![1; 16] }))
        .with("txnNumber", Value::Int64(1))
        .with("autocommit", false);
    assert_eq!(check(&txn).unwrap_err().code, OPERATION_NOT_SUPPORTED_IN_TRANSACTION);
    for level in REFUSED_LEVELS {
        let rc = cmd.clone().with("readConcern", Document::new().with("level", level));
        assert_eq!(check(&rc).unwrap_err().code, BAD_VALUE, "{level}");
    }
    for level in ["local", "majority"] {
        let rc = cmd.clone().with("readConcern", Document::new().with("level", level));
        assert_eq!(check(&rc), Ok(()), "{level}");
    }
}
