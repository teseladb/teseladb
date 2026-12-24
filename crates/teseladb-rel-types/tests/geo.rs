//! The binary format of the types of geometry, with the bytes of the reference.

use std::rc::Rc;

use teseladb_rel_core::fmgr::{FnInfo, FnState};
use teseladb_rel_core::ids::pg_type::{CSTRINGOID, INTERNALOID, POINTOID};
use teseladb_rel_core::{Datum, FnCall, FnTable, Oid, SqlResult};
use teseladb_rel_testkit::Kit;

const ONE: &str = "3ff0000000000000";
const TWO: &str = "4000000000000000";
const THREE: &str = "4008000000000000";
const FOUR: &str = "4010000000000000";
const MINUS_ONE: &str = "bff0000000000000";
const ZERO: &str = "0000000000000000";

fn call(name: &str, value: impl Into<Datum>, of: Oid) -> SqlResult<Datum> {
    let mut table = FnTable::default();
    teseladb_rel_types::register(&mut table);
    let info = FnInfo {
        oid: Oid(1),
        name: Rc::from(name),
        source: Rc::from(name),
        language: Oid(12),
        strict: true,
        returns_set: false,
        arg_types: vec![of],
        result_type: POINTOID,
        variadic: false,
        function: table.get(name),
    };
    let (args, state) = ([Some(value.into())], &mut FnState::default());
    let mut call = FnCall { args: &args, collation: Oid(0), info: &info, state };
    Ok(Kit::with_table(table).session.invoke(&mut call)?.unwrap())
}

fn hex(value: &Datum) -> String {
    value.as_bytes().unwrap().iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Datum {
    let digit = |at| u8::from_str_radix(&text[at..at + 2], 16).unwrap();
    Datum::bytes((0..text.len()).step_by(2).map(digit).collect::<Vec<u8>>())
}

#[test]
fn what_is_sent_is_received() {
    let two_points = [ONE, TWO, THREE, FOUR].concat();
    for (name, text, sent) in [
        ("point", "(1,-2.5)", format!("{ONE}c004000000000000")),
        ("box", "(3,4),(1,2)", [THREE, FOUR, ONE, TWO].concat()),
        ("lseg", "[(1,2),(3,4)]", two_points.clone()),
        ("line", "{1,-1,0.5}", format!("{ONE}{MINUS_ONE}3fe0000000000000")),
        ("path", "[(1,2),(3,4)]", format!("0000000002{two_points}")),
        ("path", "((1,2),(3,4))", format!("0100000002{two_points}")),
        ("poly", "((1,2),(3,4),(0,9))", format!("00000003{two_points}{ZERO}4022000000000000")),
        ("circle", "<(1,2),3>", [ONE, TWO, THREE].concat()),
    ] {
        let value = call(&format!("{name}_in"), text, CSTRINGOID).unwrap();
        assert_eq!(hex(&call(&format!("{name}_send"), value.clone(), POINTOID).unwrap()), sent);
        let received = call(&format!("{name}_recv"), from_hex(&sent), INTERNALOID).unwrap();
        assert_eq!(received, value, "{name}");
        let written = call(&format!("{name}_out"), value, POINTOID).unwrap();
        assert_eq!(written.as_str().unwrap(), text);
        let short = from_hex(&sent[..sent.len() - 2]);
        let error = call(&format!("{name}_recv"), short, INTERNALOID).unwrap_err();
        assert_eq!(error.message, "insufficient data left in message", "{name}");
    }
}

#[test]
fn a_box_received_puts_its_corners_in_order() {
    let value = call("box_recv", from_hex(&[ONE, FOUR, THREE, TWO].concat()), INTERNALOID).unwrap();
    assert_eq!(call("box_out", value, POINTOID).unwrap().as_str().unwrap(), "(3,4),(1,2)");
}

#[test]
fn what_no_value_can_be_is_not_received() {
    for (name, sent, error) in [
        (
            "line",
            [ZERO, ZERO, ONE].concat(),
            "invalid line specification: A and B cannot both be zero",
        ),
        ("circle", [ONE, TWO, MINUS_ONE].concat(), "invalid radius in external \"circle\" value"),
        ("path", "0000000000".into(), "invalid number of points in external \"path\" value"),
        ("path", "007fffffff".into(), "invalid number of points in external \"path\" value"),
        ("poly", "ffffffff".into(), "invalid number of points in external \"polygon\" value"),
    ] {
        let failed = call(&format!("{name}_recv"), from_hex(&sent), INTERNALOID).unwrap_err();
        assert_eq!((failed.code.as_str(), failed.message.as_ref()), ("22P03", error));
    }
}
