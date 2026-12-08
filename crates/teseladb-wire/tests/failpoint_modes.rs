//! The node's failpoints read directly (006 FR-041): a failpoint's name and mode refused as the reference router
//! 9.0.4 refuses them, a probability of one or zero, the `getMore` failpoint with a code no table names, and the
//! `TransientTransactionError` label of a statement of a transaction.

use teseladb_bson::{Document, Value};
use teseladb_wire::failpoint::{CONFIGURE_FAIL_POINT, FailPoint, in_transaction};

fn configure(fp: &mut FailPoint, cmd: Document) -> Result<Document, (i32, String)> {
    fp.configure("admin", &cmd).map_err(|e| (e.code.code, e.errmsg))
}

fn fail_find(mode: Document) -> Document {
    Document::new().with(CONFIGURE_FAIL_POINT, "failCommand").with("mode", mode).with(
        "data",
        Document::new().with("failCommands", vec![Value::from("find")]).with("errorCode", 2),
    )
}

#[test]
fn a_failpoint_without_a_name_or_with_one_that_is_no_string_is_refused() {
    let mut fp = FailPoint::default();
    assert_eq!(
        configure(&mut fp, Document::new().with("mode", "off")),
        Err((2, "missing failpoint name".to_owned()))
    );
    let (code, _) = configure(&mut fp, Document::new().with(CONFIGURE_FAIL_POINT, 1)).unwrap_err();
    assert_eq!(code, 14);
}

#[test]
fn a_probability_of_one_always_fires_and_of_zero_never() {
    let mut fp = FailPoint::default();
    configure(&mut fp, fail_find(Document::new().with("activationProbability", 1.0))).unwrap();
    for _ in 0..5 {
        let fault = fp.check("find", None).expect("fires");
        assert_eq!(fault.error.as_ref().and_then(|e| e.get("code")), Some(&Value::Int32(2)));
    }
    configure(&mut fp, fail_find(Document::new().with("activationProbability", 0.0))).unwrap();
    assert!((0..5).all(|_| fp.check("find", None).is_none()));
}

#[test]
fn a_get_more_failure_of_an_unknown_code_is_named_by_its_number_each_time() {
    let mut fp = FailPoint::default();
    let cmd = Document::new()
        .with(CONFIGURE_FAIL_POINT, "failGetMoreAfterCursorCheckout")
        .with("mode", Document::new().with("times", 2))
        .with("data", Document::new().with("errorCode", 4_321_987));
    configure(&mut fp, cmd).unwrap();
    for _ in 0..2 {
        let e = fp.get_more_error(false).expect("fires");
        assert_eq!((e.code.code, e.code.name), (4_321_987, "Location4321987"));
    }
    assert!(fp.get_more_error(false).is_none(), "two times only");
}

#[test]
fn a_statement_of_a_transaction_gets_the_transient_label_once() {
    let in_txn = Document::new().with("find", "c").with("autocommit", false);
    let reply = Document::new()
        .with("ok", 0.0)
        .with("code", 112)
        .with("errorLabels", vec![Value::from("Other")]);
    let labelled = in_transaction(reply, "find", &in_txn);
    let both = vec![Value::from("Other"), Value::from("TransientTransactionError")];
    assert_eq!(labelled.get("errorLabels"), Some(&Value::Array(both.clone())));
    // Labelled already: the label is not repeated.
    let again = in_transaction(labelled, "find", &in_txn);
    assert_eq!(again.get("errorLabels"), Some(&Value::Array(both)));
    // A reply without a code of its own is left as it is.
    let no_code = Document::new().with("ok", 0.0);
    assert_eq!(in_transaction(no_code.clone(), "find", &in_txn), no_code);
}
