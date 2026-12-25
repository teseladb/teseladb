//! The functions of texts that take several values, arrays or rows, which the vectors do not call. What they have to answer
//! comes from the reference.

use std::rc::Rc;
use std::slice;

use teseladb_rel_core::fmgr::{AggState, FnInfo, FnState};
use teseladb_rel_core::ids::{pg_collation, pg_type::*};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, Session, SqlResult};
use teseladb_rel_testkit::Kit;

fn kit() -> Kit {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    Kit::with_table(table)
}

type Value = Option<Datum>;

fn text(value: &str) -> (Oid, Value) {
    (TEXTOID, Some(value.into()))
}

fn int(value: i32) -> (Oid, Value) {
    (INT4OID, Some(value.into()))
}

fn aggregate() -> FnState {
    let agg = AggState { internal: None, input_types: vec![], direct_args: 0, window: false };
    FnState { agg: Some(agg), ..FnState::default() }
}

const NULL: (Oid, Value) = (TEXTOID, None);

fn info(name: &str, types: Vec<Oid>, variadic: bool) -> FnInfo {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    FnInfo {
        oid: Oid(1),
        name: Rc::from(name),
        source: Rc::from(name),
        language: Oid(12),
        strict: false,
        returns_set: false,
        arg_types: types,
        result_type: TEXTOID,
        variadic,
        function: table.get(name),
    }
}

fn call_as(
    s: &mut Session,
    name: &str,
    args: &[(Oid, Value)],
    variadic: bool,
    state: &mut FnState,
) -> SqlResult<Value> {
    let info = info(name, args.iter().map(|a| a.0).collect(), variadic);
    let args: Vec<Value> = args.iter().map(|a| a.1.clone()).collect();
    let collation = pg_collation::DEFAULT_COLLATION_OID;
    s.invoke(&mut FnCall { args: &args, collation, info: &info, state })
}

fn call(name: &str, args: &[(Oid, Value)]) -> SqlResult<Value> {
    call_as(&mut kit().session, name, args, false, &mut FnState::default())
}

/// The text of a call, or its error.
fn told(name: &str, args: &[(Oid, Value)], variadic: bool) -> String {
    match call_as(&mut kit().session, name, args, variadic, &mut FnState::default()) {
        Ok(Some(value)) => value.as_str().unwrap().to_owned(),
        Ok(None) => "NULL".to_owned(),
        Err(e) => format!("{} {}", e.code.as_str(), e.message),
    }
}

fn array(element: Oid, values: &[Value]) -> (Oid, Value) {
    let of = if element == INT4OID { INT4ARRAYOID } else { TEXTARRAYOID };
    (of, Some(teseladb_rel_types::vector::nullable(element, values.to_vec()).unwrap()))
}

fn numbers() -> (Oid, Value) {
    array(INT4OID, &[Some(1.into()), None, Some(3.into())])
}

#[test]
fn a_text_is_split_and_joined() {
    let texts = |values: &[Option<&str>]| {
        let values: Vec<Value> = values.iter().map(|v| v.map(Datum::from)).collect();
        array(TEXTOID, &values).1
    };
    let split = |args: &[(Oid, Value)]| call("text_to_array_null", args).unwrap();
    assert_eq!(
        split(&[text("a,b,,c"), text(","), text("b")]),
        texts(&[Some("a"), None, Some(""), Some("c")])
    );
    assert_eq!(split(&[text("abc"), NULL, NULL]), texts(&[Some("a"), Some("b"), Some("c")]));
    assert_eq!(split(&[text("a,b"), text(""), NULL]), texts(&[Some("a,b")]));
    assert_eq!(split(&[NULL, text(",")]), None);

    assert_eq!(told("array_to_text_null", &[numbers(), text("-"), text("*")], false), "1-*-3");
    assert_eq!(told("array_to_text", &[numbers(), text("-")], false), "1-3");

    let (mut kit, mut state, mut rows) = (kit(), FnState::default(), Vec::new());
    loop {
        let args = [text("a,,b"), text(","), text("")];
        let row = call_as(&mut kit.session, "text_to_table_null", &args, false, &mut state);
        if state.set.done {
            break;
        }
        rows.push(row.unwrap());
    }
    assert_eq!(rows, [Some("a".into()), None, Some("b".into())]);
}

#[test]
fn values_are_put_together() {
    let long = (INT8OID, Some(2i64.into()));
    let yes = (BOOLOID, Some(true.into()));
    assert_eq!(told("text_concat", &[int(1), text("a"), NULL, yes, long], false), "1at2");
    assert_eq!(told("text_concat", &[numbers()], true), "13");
    assert_eq!(told("text_concat_ws", &[text("-"), int(1), NULL, text("x")], false), "1-x");
    assert_eq!(told("text_concat_ws", &[text(","), numbers()], true), "1,3");
    assert_eq!(told("text_concat_ws", &[NULL, int(1)], false), "NULL");
}

#[test]
fn a_format_takes_its_values() {
    let format = |format: &str, args: &[(Oid, Value)]| {
        told("text_format", &[&[text(format)], args].concat(), false)
    };
    let many = [text("ab"), text("cd"), NULL, text("A b")];
    assert_eq!(format("%-5s|%5s|%L|%I|%%", &many), "ab   |   cd|NULL|\"A b\"|%");
    assert_eq!(format("%*s|%-*s", &[int(4), text("a"), int(3), text("b")]), "   a|b  ");
    assert_eq!(format("%2$s|%1$s|%s", &[int(1), text("x")]), "x|1|x");
    assert_eq!(told("text_format", &[text("%s %s"), numbers()], true), "1 ");
    for (given, error) in [
        ("%s", "22023 too few arguments for format()"),
        ("%", "22023 unterminated format() type specifier"),
        ("%0$s", "22023 format specifies argument 0, but arguments are numbered from 1"),
        ("%99999999999s", "22003 number is out of range"),
        ("%1$*x", "22023 unrecognized format() type specifier \"x\""),
    ] {
        assert_eq!(format(given, &[]), error, "{given}");
    }
    assert_eq!(format("%I", &[NULL]), "22004 null values cannot be formatted as an SQL identifier");
}

#[test]
fn the_rows_of_an_aggregate_are_joined_in_parts() {
    let mut kit = kit();
    let internal = (INTERNALOID, None);
    let mut part = |rows: &[(Value, Value)]| {
        let mut state = aggregate();
        for (value, by) in rows {
            let args = [internal.clone(), (TEXTOID, value.clone()), (TEXTOID, by.clone())];
            call_as(&mut kit.session, "string_agg_transfn", &args, false, &mut state).unwrap();
        }
        state
    };
    let some = |v: &str| Some(Datum::from(v));
    let mut first = part(&[(some("a"), some(",")), (None, some(",")), (some("b"), None)]);
    let mut second = part(&[(some("c"), some(";")), (some("d"), some("+"))]);
    let mut run = |name: &str, args: &[(Oid, Value)], state: &mut FnState| {
        call_as(&mut kit.session, name, args, false, state).unwrap()
    };
    let bytes = run("string_agg_serialize", slice::from_ref(&internal), &mut second);
    let mut read = aggregate();
    run("string_agg_deserialize", &[(BYTEAOID, bytes)], &mut read);
    first.extra = read.agg.unwrap().internal;
    run("string_agg_combine", &[internal.clone(), internal.clone()], &mut first);
    assert_eq!(run("string_agg_finalfn", slice::from_ref(&internal), &mut first), some("ab;c+d"));
    assert_eq!(run("string_agg_finalfn", slice::from_ref(&internal), &mut aggregate()), None);
    let outside = call("string_agg_finalfn", &[internal]).unwrap_err();
    assert_eq!(outside.message, "aggregate function called in non-aggregate context");
}

#[test]
fn a_length_is_the_modifier_of_a_type() {
    let read = |name: &str, given: &[&str]| {
        let values = given.iter().map(|v| Some(Datum::from(*v))).collect();
        let array = teseladb_rel_types::vector::nullable(CSTRINGOID, values).unwrap();
        call(name, &[(CSTRINGARRAYOID, Some(array))])
            .map(|v| v.unwrap().as_i32().unwrap())
            .map_err(|e| e.message)
    };
    assert_eq!(read("bpchartypmodin", &["5"]), Ok(9));
    assert_eq!(read("varchartypmodin", &["10485760"]), Ok(10_485_764));
    assert_eq!(read("numerictypmodin", &["5", "2"]), Ok(327_686));
    assert_eq!(read("numerictypmodin", &["5"]), Ok(327_684));
    assert_eq!(read("numerictypmodin", &["5", "-3"]), Ok(329_729));
    for (name, given, error) in [
        ("bpchartypmodin", &["0"][..], "length for type char must be at least 1"),
        ("varchartypmodin", &["10485761"], "length for type varchar cannot exceed 10485760"),
        ("varchartypmodin", &["1", "2"], "invalid type modifier"),
        ("bpchartypmodin", &["x"], "invalid input syntax for type integer: \"x\""),
        ("varchartypmodin", &["1", "x"], "invalid input syntax for type integer: \"x\""),
        ("numerictypmodin", &["5", "x"], "invalid input syntax for type integer: \"x\""),
        ("numerictypmodin", &["1", "2", "3"], "invalid NUMERIC type modifier"),
        ("numerictypmodin", &["0"], "NUMERIC precision 0 must be between 1 and 1000"),
    ] {
        assert_eq!(read(name, given), Err(error.to_owned()));
    }
}

#[test]
fn a_binary_text_has_to_be_utf8() {
    let zero = [b'a', 0];
    for name in ["textrecv", "unknownrecv", "cstring_recv", "namerecv"] {
        let good = call(name, &[(INTERNALOID, Some(Datum::bytes("ñ")))]).unwrap();
        assert_eq!(good, Some("ñ".into()), "{name}");
        for bad in [&b"\xc3"[..], &zero] {
            let error = call(name, &[(INTERNALOID, Some(Datum::bytes(bad)))]).unwrap_err();
            assert_eq!(error.code.as_str(), "22021", "{name}");
        }
    }
    let raw = call("bytearecv", &[(INTERNALOID, Some(Datum::bytes(zero)))]).unwrap();
    assert_eq!(raw, Some(Datum::bytes(zero)));
}

#[test]
fn a_size_has_the_bytes_of_its_length() {
    let size = |of: Oid, value: Datum| call("pg_column_size", &[(of, Some(value))]).unwrap();
    assert_eq!(size(TEXTOID, "abc".into()), Some(4.into()));
    assert_eq!(size(TEXTOID, "x".repeat(200).into()), Some(204.into()));
    assert_eq!(size(INT2OID, 5i16.into()), Some(2.into()));
    let mut made = FnState { computed: true, ..FnState::default() };
    let abc = call_as(&mut kit().session, "pg_column_size", &[text("abc")], false, &mut made);
    assert_eq!(abc.unwrap(), Some(7.into()));
}
